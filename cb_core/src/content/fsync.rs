// cb_core/src/content/fsync.rs
//
// 内容从 `cas.rs` **原样搬来**（纯移动，零行为变更）。
// 归属：fsync 策略/决策、可注入同步实现、后台 durability 队列。

use super::*;

/// 环境变量：选择接收路径的 fsync 策略（`always` | `large-only` | `never`）。
///
/// 只在 `Core::try_init` 读取一次，之后由 [`Cas`] 持有；接收路径（`session::actor`）
/// 通过 [`Cas::fsync_policy`] 读取，绝不在每次传输时重新解析环境变量。
pub const FSYNC_POLICY_ENV: &str = "CB_FSYNC_POLICY";

/// 大文件阈值：8 MiB。
///
/// `large-only` 策略下，`total_bytes < 8 MiB` 的传输在 rename 前同步 `sync_all()`；
/// `>= 8 MiB` 的传输走“先 rename 上报完成、再由后台 `sync_data()`”的折衷路径。
///
/// 取值依据（ADR-002 §3.7，本机 NVMe 实测）：
/// - `fsync` 吞吐约 **740 MiB/s**（256 MiB / 0.346 s）；
/// - 局域网接收吞吐约 **100–190 MiB/s**；
/// - 因此对 256 MiB 文件，同步 fsync 约 0.35 s，1–2.5 GiB 级别传输会累积
///   0.3–2.6 s 的尾延迟。8 MiB 以下的 fsync 通常在 10 ms 量级，值得为“报告完成
///   即已落盘”付出；8 MiB 以上则改为后台补同步，避免把尾延迟压在传输完成路径上。
pub const LARGE_FILE_FSYNC_THRESHOLD_BYTES: u64 = 8 * 1024 * 1024;

/// 后台持久化队列的容量（每 Core 一个队列）。
///
/// 队列满时不再等待：该传输的 `content_cache.durable` 已经是 0，30 s 周期 sweep
/// 会兜底扫到它。这样后台同步永远不会反向阻塞接收路径。
pub const DURABILITY_QUEUE_CAPACITY: usize = 64;

/// 接收完成路径的 fsync 策略（`CB_FSYNC_POLICY`）。
///
/// # 决策表（详见 [`FsyncPolicy::decision`]）
///
/// | 策略 | 大小 | rename 前 | 上报完成前 | 崩溃可能丢失的内容 |
/// |------|------|-----------|------------|--------------------|
/// | `always` | 任意 | `sync_all()` | 等 `sync_all` 成功 | 内容数据不会丢；未 fsync 的父目录项仍有极小窗口 |
/// | `large-only`（默认） | `< 8 MiB` | `sync_all()` | 等 `sync_all` 成功 | 同上（小文件，代价毫秒级） |
/// | `large-only`（默认） | `>= 8 MiB` | 无（rename 即上报） | rename 成功即可；`durable=0` | 后台 `sync_data` 完成前断电：最后这次大传输可能丢失/截断 |
/// | `never` | 任意 | 无 | 立即 | 断电可能丢掉最近所有“已报告完成”的内容（页缓存未落盘） |
///
/// 取舍：同步 fsync 会按文件尺寸增加完成尾延迟（本机约 740 MiB/s，见
/// [`LARGE_FILE_FSYNC_THRESHOLD_BYTES`]）；`large-only` 用 8 MiB 切分，把
/// “报告完成即持久”的承诺留给真正便宜的传输，对大文件显式接受一段
/// “已报告完成但尚未 sync”的窗口，并由 `durable` 标记 + 后台 sweep 兜底。
///
/// 注意：rename 之后没有对父目录再做 fsync，因此所有模式都存在“目录项本身
/// 未落盘”的窄窗口（本任务只按 ADR 要求同步文件内容，不扩展目录同步）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FsyncPolicy {
	/// 每次传输都在 commit/rename 前 `sync_all()`。
	Always,
	/// 默认：小文件同步 `sync_all()`，大文件 rename 后后台 `sync_data()`。
	#[default]
	LargeOnly,
	/// 完全不做 fsync（等价于改动前的行为）。
	Never,
}

impl FsyncPolicy {
	pub fn as_str(self) -> &'static str {
		match self {
			Self::Always => "always",
			Self::LargeOnly => "large-only",
			Self::Never => "never",
		}
	}

	/// 解析 `CB_FSYNC_POLICY` 的取值。
	///
	/// `None` / 空串按默认值（`large-only`）处理；大小写与首尾空白会被归一化。
	/// 非法值返回 `Err(原始值)`，由调用方（`Core::try_init`）记录警告后回退默认值。
	pub fn parse(raw: Option<&str>) -> Result<Self, String> {
		match raw.map(str::trim) {
			None | Some("") => Ok(Self::default()),
			Some(value) => match value.to_ascii_lowercase().as_str() {
				"always" => Ok(Self::Always),
				"large-only" => Ok(Self::LargeOnly),
				"never" => Ok(Self::Never),
				_ => Err(value.to_string()),
			},
		}
	}

	/// 按“本次传输总字节数”给出 fsync 决策。
	///
	/// 边界：`large-only` 下 `<` 8 MiB 同步；**恰好等于** 8 MiB 已属于大文件，
	/// 走后台补同步（与 `>=` 的文案一致，避免边界歧义）。
	pub fn decision(self, total_bytes: u64) -> FsyncDecision {
		match self {
			Self::Always => FsyncDecision::SyncBeforeCommit,
			Self::Never => FsyncDecision::NoSync,
			Self::LargeOnly => {
				if total_bytes < LARGE_FILE_FSYNC_THRESHOLD_BYTES {
					FsyncDecision::SyncBeforeCommit
				} else {
					FsyncDecision::CommitThenSyncInBackground
				}
			}
		}
	}
}

/// 一次传输在 commit 前/后要执行的持久化动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsyncDecision {
	/// rename 前对临时文件（或已存在的最终 blob）执行 `sync_all()`，失败则传输失败。
	SyncBeforeCommit,
	/// rename 后立即上报完成，把 `sync_data()` 交给后台任务，并置 `durable=0`。
	CommitThenSyncInBackground,
	/// 不做任何 fsync（`never`）。
	NoSync,
}

/// 实际完成的持久化结果（随最终化结果回传给 actor）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DurabilityOutcome {
	/// 已在 rename 前同步落盘（小文件 / `always`）。
	Synced,
	/// 已 rename 到最终路径，但 `sync_data` 仍待后台完成（大文件 / `large-only`）。
	Pending,
	/// 按 `never` 策略没有做 fsync。
	NotSynced,
}

/// `commit_tmp_file_with_policy` 的结果。
#[derive(Clone, Debug)]
pub struct CommitOutcome {
	/// 最终 blob 路径（rename 之后）。
	pub blob_path: PathBuf,
	/// 本次 commit 的持久化状态。
	pub durability: DurabilityOutcome,
}

/// 可注入的文件同步实现。
///
/// 生产路径用 [`OsFileSyncer`]；测试用它注入计数器，从而在没有真实 socket /
/// 慢磁盘的情况下断言“小文件写路径确实调用了 sync 步骤”。
pub trait FileSyncer: Send + Sync + std::fmt::Debug {
	fn sync_all(&self, path: &Path) -> std::io::Result<()>;
	fn sync_data(&self, path: &Path) -> std::io::Result<()>;
}

/// 真实文件系统同步（`fsync` / `FlushFileBuffers`）。
#[derive(Debug, Default)]
pub struct OsFileSyncer;

impl FileSyncer for OsFileSyncer {
	fn sync_all(&self, path: &Path) -> std::io::Result<()> {
		// Windows 的 FlushFileBuffers 需要带写权限的句柄，因此不能只读打开；
		// Unix 上写权限打开后 fsync 行为相同。
		let file = fs::OpenOptions::new().write(true).open(path)?;
		file.sync_all()
	}

	fn sync_data(&self, path: &Path) -> std::io::Result<()> {
		let file = fs::OpenOptions::new().write(true).open(path)?;
		file.sync_data()
	}
}

/// 后台补同步队列里的一条待办。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSync {
	/// 需要 `sync_data()` 的最终 blob（文件名 = 传输 hash）。
	pub blob_sha256: String,
	/// 同步成功后要翻回 `durable=1` 的 `content_cache` 主键（item content hash）。
	pub cache_sha256: String,
}

/// 每 Core 一份的 durable 队列与 worker 句柄。
///
/// `Cas` 会被 clone 给所有会话，`Arc` 保证队列/“只启动一次”的标记全局唯一。
pub(crate) struct DurabilityQueue {
	pub(super) tx: mpsc::Sender<PendingSync>,
	pub(super) rx: Mutex<Option<mpsc::Receiver<PendingSync>>>,
	pub(super) started: AtomicBool,
	pub(super) stop_tx: watch::Sender<bool>,
}

impl std::fmt::Debug for DurabilityQueue {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("DurabilityQueue")
			.field("queue_capacity", &DURABILITY_QUEUE_CAPACITY)
			.field("started", &self.started.load(Ordering::Acquire))
			.field("tx", &self.tx)
			.field("rx", &self.rx)
			.field("stop_tx", &self.stop_tx)
			.finish()
	}
}

impl Cas {
	/// `fsync`（数据 + 元数据）。`commit_tmp_file_with_policy` 的同步分支使用。
	pub(crate) fn sync_all_file(&self, path: &Path) -> std::io::Result<()> {
		self.syncer.sync_all(path)
	}

	/// `fdatasync`（仅数据）。后台补同步使用。
	pub(crate) fn sync_data_file(&self, path: &Path) -> std::io::Result<()> {
		self.syncer.sync_data(path)
	}

	/// 把一条大文件传输放进后台补同步队列。
	///
	/// 返回 `false` 表示队列已满或 worker 已退出——此时行上的 `durable=0` 还在，
	/// 30 s sweep 会兜底，接收路径不等待、不失败。
	pub fn enqueue_background_sync(&self, blob_sha256: String, cache_sha256: String) -> bool {
		self.durability
			.tx
			.try_send(PendingSync {
				blob_sha256,
				cache_sha256,
			})
			.is_ok()
	}

	/// 抢占唯一一次 worker 启动权并取走 receiver / stop 监听。
	///
	/// 返回 `None` 表示本 Core 的 worker 已经启动过（`Cas` clone 共享同一个
	/// `AtomicBool`），调用方直接返回即可。
	pub(crate) fn claim_durability_worker(
		&self,
	) -> Option<(mpsc::Receiver<PendingSync>, watch::Receiver<bool>)> {
		if self.durability.started.swap(true, Ordering::AcqRel) {
			return None;
		}
		let rx = self.durability.rx.lock().unwrap().take()?;
		Some((rx, self.durability.stop_tx.subscribe()))
	}

	/// Core 停机时唤醒后台线程退出（不 join：与 NetManager 一样是尽力而为）。
	pub fn stop_durability_worker(&self) {
		let _ = self.durability.stop_tx.send(true);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// 计数的同步实现：证明“小文件 commit 路径确实调用了 sync 步骤”，
	/// 不需要真实 socket，也不需要慢磁盘。
	#[derive(Debug, Default)]
	struct CountingSyncer {
		sync_all: std::sync::atomic::AtomicUsize,
		sync_data: std::sync::atomic::AtomicUsize,
	}

	impl FileSyncer for CountingSyncer {
		fn sync_all(&self, _path: &Path) -> std::io::Result<()> {
			self.sync_all.fetch_add(1, Ordering::Relaxed);
			Ok(())
		}
		fn sync_data(&self, _path: &Path) -> std::io::Result<()> {
			self.sync_data.fetch_add(1, Ordering::Relaxed);
			Ok(())
		}
	}

	#[test]
	fn fsync_policy_parsing_defaults_and_modes() {
		assert_eq!(
			FsyncPolicy::parse(None).unwrap(),
			FsyncPolicy::LargeOnly,
			"未设置时默认 large-only"
		);
		assert_eq!(
			FsyncPolicy::parse(Some("")).unwrap(),
			FsyncPolicy::LargeOnly
		);
		assert_eq!(
			FsyncPolicy::parse(Some(" ALWAYS ")).unwrap(),
			FsyncPolicy::Always
		);
		assert_eq!(
			FsyncPolicy::parse(Some("large-only")).unwrap(),
			FsyncPolicy::LargeOnly
		);
		assert_eq!(
			FsyncPolicy::parse(Some("never")).unwrap(),
			FsyncPolicy::Never
		);

		// 非法值必须报错，由 Core::try_init 记录警告后回退默认（不是 panic）。
		for bad in ["sometimes", "large", "0", "true", "-"] {
			assert!(
				FsyncPolicy::parse(Some(bad)).is_err(),
				"非法策略必须被拒绝: {bad:?}"
			);
		}
		// 首尾空白属于允许的归一化，不是非法值。
		assert_eq!(
			FsyncPolicy::parse(Some("  always  ")).unwrap(),
			FsyncPolicy::Always
		);
		assert_eq!(FsyncPolicy::default(), FsyncPolicy::LargeOnly);
	}

	#[test]
	fn fsync_decision_respects_8mib_boundary() {
		const MIB: u64 = 1024 * 1024;
		let threshold = LARGE_FILE_FSYNC_THRESHOLD_BYTES;
		assert_eq!(threshold, 8 * MIB);

		// always：任意大小都在 commit 前同步。
		for size in [
			0,
			1,
			threshold - 1,
			threshold,
			threshold + 1,
			4 * 1024 * MIB,
		] {
			assert_eq!(
				FsyncPolicy::Always.decision(size),
				FsyncDecision::SyncBeforeCommit
			);
		}

		// never：任意大小都不同步。
		for size in [0, 1, threshold - 1, threshold, threshold + 1] {
			assert_eq!(FsyncPolicy::Never.decision(size), FsyncDecision::NoSync);
		}

		// large-only：严格小于 8 MiB 同步；恰好 8 MiB 及更大走后台补同步。
		assert_eq!(
			FsyncPolicy::LargeOnly.decision(threshold - 1),
			FsyncDecision::SyncBeforeCommit,
			"just below 8 MiB 必须同步"
		);
		assert_eq!(
			FsyncPolicy::LargeOnly.decision(threshold),
			FsyncDecision::CommitThenSyncInBackground,
			"恰好 8 MiB 归入大文件"
		);
		assert_eq!(
			FsyncPolicy::LargeOnly.decision(threshold + 1),
			FsyncDecision::CommitThenSyncInBackground,
			"just above 8 MiB 走后台补同步"
		);
		assert_eq!(
			FsyncPolicy::LargeOnly.decision(0),
			FsyncDecision::SyncBeforeCommit
		);
	}

	fn counting_cas(dir: &Path, policy: FsyncPolicy) -> (Cas, Arc<CountingSyncer>) {
		let syncer = Arc::new(CountingSyncer::default());
		let cas = Cas::new_with_syncer(dir, policy, syncer.clone()).unwrap();
		(cas, syncer)
	}

	/// 小文件（large-only / always）的 commit 写路径必须在 rename 前调用一次
	/// `sync_all`，并且不进入后台 pending。
	#[test]
	fn small_file_commit_calls_sync_all_before_rename() {
		let dir = tempfile::tempdir().unwrap();
		let (cas, counter) = counting_cas(dir.path(), FsyncPolicy::LargeOnly);
		let sha = "d".repeat(64);
		let tmp = cas.get_tmp_path("transfer-small").unwrap();
		fs::write(&tmp, b"small payload").unwrap();

		let outcome = cas
			.commit_tmp_file_with_policy(&tmp, &sha, cas.fsync_policy().decision(12))
			.unwrap();

		assert_eq!(outcome.durability, DurabilityOutcome::Synced);
		assert!(outcome.blob_path.exists());
		assert!(!tmp.exists(), "tmp 必须在 rename 后消失");
		assert_eq!(
			counter.sync_all.load(Ordering::Relaxed),
			1,
			"小文件 commit 必须调用一次 sync_all"
		);
		assert_eq!(counter.sync_data.load(Ordering::Relaxed), 0);
	}

	/// 大文件（large-only ≥ 8 MiB）的 commit 路径：rename 前不 sync，
	/// 结果标记为 Pending，由调用方置 durable=0 并投递后台队列。
	#[test]
	fn large_file_commit_skips_sync_and_marks_pending() {
		let dir = tempfile::tempdir().unwrap();
		let (cas, counter) = counting_cas(dir.path(), FsyncPolicy::LargeOnly);
		let sha = "e".repeat(64);
		let tmp = cas.get_tmp_path("transfer-large").unwrap();
		fs::write(&tmp, b"large payload").unwrap();

		let outcome = cas
			.commit_tmp_file_with_policy(
				&tmp,
				&sha,
				cas.fsync_policy()
					.decision(LARGE_FILE_FSYNC_THRESHOLD_BYTES),
			)
			.unwrap();

		assert_eq!(outcome.durability, DurabilityOutcome::Pending);
		assert!(outcome.blob_path.exists());
		assert_eq!(
			counter.sync_all.load(Ordering::Relaxed),
			0,
			"大文件 rename 前不得同步 fsync"
		);
		assert_eq!(counter.sync_data.load(Ordering::Relaxed), 0);
	}

	/// always 策略对小文件同样先 sync；never 策略一次 fsync 都不做。
	#[test]
	fn always_and_never_policies_drive_commit_behavior() {
		let dir = tempfile::tempdir().unwrap();

		{
			let (cas, counter) = counting_cas(&dir.path().join("always"), FsyncPolicy::Always);
			let sha = "f".repeat(64);
			let tmp = cas.get_tmp_path("t-always").unwrap();
			fs::write(&tmp, b"x").unwrap();
			let outcome = cas
				.commit_tmp_file_with_policy(&tmp, &sha, FsyncDecision::SyncBeforeCommit)
				.unwrap();
			assert_eq!(outcome.durability, DurabilityOutcome::Synced);
			assert_eq!(counter.sync_all.load(Ordering::Relaxed), 1);
		}

		{
			let (cas, counter) = counting_cas(&dir.path().join("never"), FsyncPolicy::Never);
			let sha = "0".repeat(64);
			let tmp = cas.get_tmp_path("t-never").unwrap();
			fs::write(&tmp, b"x").unwrap();
			let decision = cas.fsync_policy().decision(8 * 1024 * 1024);
			assert_eq!(decision, FsyncDecision::NoSync);
			let outcome = cas
				.commit_tmp_file_with_policy(&tmp, &sha, decision)
				.unwrap();
			assert_eq!(outcome.durability, DurabilityOutcome::NotSynced);
			assert_eq!(counter.sync_all.load(Ordering::Relaxed), 0);
			assert_eq!(counter.sync_data.load(Ordering::Relaxed), 0);
		}
	}

	/// sync_all 失败时 commit 必须失败（绝不能上报“已完成”），tmp 由调用方清理。
	#[test]
	fn sync_failure_aborts_commit() {
		#[derive(Debug)]
		struct FailingSyncer;
		impl FileSyncer for FailingSyncer {
			fn sync_all(&self, _path: &Path) -> std::io::Result<()> {
				Err(std::io::Error::other("simulated fsync failure"))
			}
			fn sync_data(&self, _path: &Path) -> std::io::Result<()> {
				Err(std::io::Error::other("simulated fdatasync failure"))
			}
		}
		let dir = tempfile::tempdir().unwrap();
		let cas = Cas::new_with_syncer(dir.path(), FsyncPolicy::LargeOnly, Arc::new(FailingSyncer))
			.unwrap();
		let sha = "1".repeat(64);
		let tmp = cas.get_tmp_path("t-fail").unwrap();
		fs::write(&tmp, b"payload").unwrap();

		let err = cas
			.commit_tmp_file_with_policy(&tmp, &sha, FsyncDecision::SyncBeforeCommit)
			.unwrap_err();
		assert!(err.to_string().contains("fsync before commit failed"));
		assert!(!cas.blob_exists(&sha), "sync 失败时不得把 blob 转正");
		assert!(!tmp.exists(), "sync 失败时必须清掉 tmp，避免泄漏");
	}

	/// 后台队列：容量之外返回 false（接收路径不回滚、不阻塞，交给 sweep）。
	#[test]
	fn durability_queue_is_bounded_and_reports_full() {
		let dir = tempfile::tempdir().unwrap();
		let cas = Cas::new(dir.path()).unwrap();
		let mut accepted = 0;
		for _ in 0..DURABILITY_QUEUE_CAPACITY {
			if cas.enqueue_background_sync("a".repeat(64), "b".repeat(64)) {
				accepted += 1;
			}
		}
		assert_eq!(accepted, DURABILITY_QUEUE_CAPACITY);
		assert!(
			!cas.enqueue_background_sync("a".repeat(64), "b".repeat(64)),
			"队列满时必须返回 false，让调用方依赖 sweep"
		);
	}
}
