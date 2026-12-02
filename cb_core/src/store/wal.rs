// cb_core/src/store/wal.rs
//
// 机械拆分：本文件内容从 store.rs 按 §4.3.1 **原样搬来**（纯移动，零行为变更）。
// 归属：WAL 维护线程（checkpoint 策略）。

use super::*;

use std::sync::Mutex;

use std::time::Duration;

// ---------------------------------------------------------------------------
// WAL 维护：显式 PASSIVE checkpoint（P5）
//
// 背景：`PRAGMA wal_autocheckpoint=0`（见 `Store::init_pragmas`）把 checkpoint
// 从提交路径上拿掉，但 WAL 必须有人收尾，否则会无限增长。这里用一条**独立
// 连接**（不经过 `Mutex<Store>`，也不会被 `query_only` 限制）由维护线程周期
// 执行 checkpoint：
// - `PASSIVE`（常规）：只复制已提交帧，从不阻塞写者、从不等待读者、从不
//   truncate。它把读取从 WAL 迁回主库文件，但**不会复位 WAL 文件**。
// - `RESTART`（仅在 `-wal` 超过阈值时，且先 PASSIVE 回填）：等待读者结束并
//   复位 WAL 头，让下一次写提交从文件开头复用并截回 `journal_size_limit`。
//   这是唯一能真正限制 `-wal` 文件大小增长的周期手段（实测：只做 PASSIVE 时
//   持续写入会让 `-wal` 涨到几百 MB）。
// - `TRUNCATE`：只在关闭时尽力尝试一次，把 `-wal` 清空（失败/busy 只记录，
//   不影响关闭流程）。
//
// 阈值策略（由 `api.rs` 的维护线程驱动）：常规每 5 s 一次 PASSIVE；一旦
// `-wal` 超过 32 MiB 就改为每 1 s 一次 PASSIVE+RESTART。`journal_size_limit`
// 仍然生效：RESTART 后的下一次提交会把 WAL 文件截回该上限。
// ---------------------------------------------------------------------------

/// WAL 维护连接的握手参数：与写连接一致的 busy_timeout / journal 限制。
const WAL_MAINTENANCE_JOURNAL_SIZE_LIMIT: i64 = 8_388_608;

/// 写连接的安全网阈值：`-wal` 超过这么多页（4000 × 4 KiB ≈ 16 MB）时
/// 由 SQLite 在提交里自行 checkpoint。
///
/// 正常路径由 [`WalMaintainer`] 用独立连接每 5 s 做 PASSIVE checkpoint，
/// 因此这个阈值几乎不会触发；它的存在是为了在维护线程缺失（测试/工具直接
/// 构造 `Store`、线程创建失败）时仍能限制 WAL 大小 —— 否则 WAL 无界增长会让
/// 每个读快照扫描更多帧，读延迟反而变差（实测 p50 从 326 µs 涨到 1.1 ms）。
pub const WAL_AUTOCHECKPOINT_PAGES: i64 = 4_000;

/// PASSIVE checkpoint 遇到读者/写者时的最长等待（SQLite 对 PASSIVE 不会等待
/// 读者，但 busy_timeout 仍覆盖内部锁竞争）。
const WAL_MAINTENANCE_BUSY_TIMEOUT_MS: u64 = 5_000;

/// 关闭时 TRUNCATE 只等这么久：shutdown 不能被仍在收尾的读者拖住。
const WAL_TRUNCATE_BUSY_TIMEOUT_MS: u64 = 500;

/// 阈值 RESTART 等待读者/写者的上限。
///
/// RESTART 在持 WAL 写锁期间等待读者结束；若读者长时间不释放快照，写者会被
/// 挡在写锁后面（并通过 `Mutex<Store>` 波及读者）。用较短的上限：拿不到就
/// 返回 busy 行，由维护线程下一个 1 s 节拍重试，绝不把写路径卡满 5 s。
const WAL_RESTART_BUSY_TIMEOUT_MS: u64 = 250;

/// 一次 checkpoint 的可观测结果（用于维护线程日志）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointOutcome {
	/// `1` = 因其它连接持有读快照/写锁而未能复制完所有帧（PASSIVE 的正常情形，
	/// 不是错误）；`0` = 已完成。
	pub busy: bool,
	/// checkpoint 时 WAL 中的帧数（`-1` 表示未知）。
	pub wal_frames: i64,
	/// 本次实际复制到数据库文件的帧数。
	pub checkpointed_frames: i64,
	/// checkpoint 前后 `-wal` 文件的字节数（stat 失败时为 0）。
	pub wal_bytes_before: u64,
	pub wal_bytes_after: u64,
}

/// 用**独立连接**执行 WAL checkpoint 的维护器。
///
/// 连接是**惰性**打开的：`open_core` / `open_logs` 只记录数据库路径，第一次
/// checkpoint（或 shutdown TRUNCATE）时才真正 `Connection::open` 并设置 PRAGMA。
/// 这样 `Core::try_init` 不付额外两次 SQLite open 的成本（实测约 17 ms，会直接
/// 拖慢启动），失败也只影响维护线程、不影响业务启动。
///
/// 内部用 `Mutex<Option<Connection>>` 串行化维护线程与 shutdown 的调用
/// （`rusqlite::Connection` 只保证 `Send`，不保证 `Sync`）。所有方法都是阻塞的，
/// 调用方负责放进 `spawn_blocking`。
pub struct WalMaintainer {
	db_path: PathBuf,
	conn: Mutex<Option<Connection>>,
}

impl WalMaintainer {
	/// 构造 `core.db` 的维护器（连接惰性打开）。
	pub fn open_core(data_dir: impl AsRef<Path>) -> Self {
		Self::new(data_dir.as_ref().join("core.db"))
	}

	/// 构造 `logs.db` 的维护器（日志库同样关闭了自动 checkpoint，见 api.rs）。
	pub fn open_logs(data_dir: impl AsRef<Path>) -> Self {
		Self::new(data_dir.as_ref().join("logs.db"))
	}

	fn new(db_path: PathBuf) -> Self {
		Self {
			db_path,
			conn: Mutex::new(None),
		}
	}

	/// 维护连接是否已经被打开过（shutdown 用来决定是否值得再付一次 open 成本）。
	pub fn is_open(&self) -> bool {
		self.conn
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
			.is_some()
	}

	/// 返回已打开的维护连接；首次调用时打开并应用 PRAGMA。
	fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> anyhow::Result<T>) -> anyhow::Result<T> {
		let mut slot = self
			.conn
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		if slot.is_none() {
			let conn = Connection::open(&self.db_path)?;
			conn.busy_timeout(Duration::from_millis(WAL_MAINTENANCE_BUSY_TIMEOUT_MS))?;
			conn.execute_batch(
				r"
                PRAGMA journal_mode=WAL;
                PRAGMA wal_autocheckpoint=0;
                PRAGMA synchronous=NORMAL;
                ",
			)?;
			conn.pragma_update(
				None,
				"journal_size_limit",
				WAL_MAINTENANCE_JOURNAL_SIZE_LIMIT,
			)?;
			*slot = Some(conn);
		}
		f(slot.as_ref().expect("maintenance connection initialized"))
	}

	/// 当前 `-wal` 文件字节数（不存在时为 0）。
	pub fn wal_size_bytes(&self) -> u64 {
		wal_size_bytes(&self.db_path)
	}

	/// 执行 `PRAGMA wal_checkpoint(PASSIVE)`：不阻塞写者，也绝不 truncate。
	///
	/// **注意**：SQLite 的 PASSIVE checkpoint 只把帧回填到主库，**不会复位/截断
	/// WAL 文件**；WAL 的复位只发生在 RESTART/TRUNCATE 模式，或写连接下一次
	/// 提交时恰好满足 `readLock==0`（在持续写入时几乎不可达）。因此调用方不能
	/// 只靠 PASSIVE 来限制 `-wal` 文件大小——阈值路径必须再跑一次
	/// [`WalMaintainer::checkpoint_restart`]（见 api.rs 的维护线程）。
	pub fn checkpoint_passive(&self) -> anyhow::Result<CheckpointOutcome> {
		self.checkpoint("PASSIVE", WAL_MAINTENANCE_BUSY_TIMEOUT_MS)
	}

	/// 执行 `PRAGMA wal_checkpoint(RESTART)`：等读者结束并**复位** WAL 头，
	/// 让下一次写入从文件开头复用空间（不截断文件，文件大小保持高水位）。
	///
	/// 代价：RESTART 需要 WAL 写锁，且在回填剩余帧期间持有它；调用方应先用
	/// PASSIVE 把绝大部分帧回填掉，这样 RESTART 只处理“两次调用之间新增的少量
	/// 帧”，对写者的阻塞可忽略。等待读者/写者受 busy_timeout 限制，超时后退回
	/// PASSIVE 语义（返回 busy 行，不报错）。
	pub fn checkpoint_restart(&self) -> anyhow::Result<CheckpointOutcome> {
		self.checkpoint("RESTART", WAL_RESTART_BUSY_TIMEOUT_MS)
	}

	/// 执行 `PRAGMA wal_checkpoint(TRUNCATE)`：只应在关闭/空闲时调用。
	///
	/// 用较短的 busy_timeout：如果仍有读者持有快照，SQLite 会返回 busy 行而不是
	/// 让 shutdown 卡满 5 s；调用方记录结果即可。
	pub fn checkpoint_truncate(&self) -> anyhow::Result<CheckpointOutcome> {
		self.checkpoint("TRUNCATE", WAL_TRUNCATE_BUSY_TIMEOUT_MS)
	}

	fn checkpoint(
		&self,
		mode: &'static str,
		busy_timeout_ms: u64,
	) -> anyhow::Result<CheckpointOutcome> {
		let wal_bytes_before = self.wal_size_bytes();
		let (busy, wal_frames, checkpointed_frames) = self.with_conn(|conn| {
			conn.busy_timeout(Duration::from_millis(busy_timeout_ms))?;
			// PRAGMA 不支持绑定变量；`mode` 是编译期常量（PASSIVE/RESTART/TRUNCATE），
			// 无注入面。`query_row` 返回 rusqlite 错误，这里显式 ? 转成 anyhow。
			let row = conn.query_row(&format!("PRAGMA wal_checkpoint({mode})"), [], |row| {
				Ok((
					row.get::<_, i64>(0)?,
					row.get::<_, i64>(1)?,
					row.get::<_, i64>(2)?,
				))
			})?;
			Ok(row)
		})?;
		Ok(CheckpointOutcome {
			busy: busy != 0,
			wal_frames,
			checkpointed_frames,
			wal_bytes_before,
			wal_bytes_after: self.wal_size_bytes(),
		})
	}
}

/// `-wal` 边车文件大小；stat 失败/文件不存在都返回 0。
fn wal_size_bytes(db_path: &Path) -> u64 {
	let mut wal_path = db_path.as_os_str().to_os_string();
	wal_path.push("-wal");
	fs::metadata(PathBuf::from(wal_path)).map_or(0, |meta| meta.len())
}

// ============================================================================
// pre-init 恢复（F3 `cb_restore_backup`）的只读探测
// ============================================================================
//
// 恢复发生在 `cb_init` **之前**（Core 未运行），不能走 `Store` 句柄：一件是“备份里
// 的库能不能用”，另一件是“目标库是不是还有人占着”。两者都**只读/不动文件**，且必须
// 用 rusqlite 连接（§4.3.2 禁止项 3：连接只许出现在 `store/` 与 `logs/`）。放在本文件
// 是因为它们与 WAL 维护同属“文件级/PRAGMA 级”操作，都不经过写连接。

/// `core.db` 当前的独占可用性（pre-init 恢复的前置条件）。
pub(crate) enum DbAvailability {
	/// 文件不存在，或存在但当前没有任何写者。
	Free,
	/// 文件正被另一个连接占用（`SQLITE_BUSY` / `SQLITE_LOCKED`）：原话附在消息里。
	InUse(String),
}

/// 只读读取一个 SQLite 库的 `PRAGMA user_version`（备份完整性校验）。
///
/// 只读打开：校验阶段**不允许**改动备份目录（不建 `-wal`/`-shm`、不写 `user_version`），
/// 否则“备份不完整就拒绝且不动任何目录”的承诺就不成立。
pub(crate) fn read_user_version(db_path: &Path) -> anyhow::Result<i64> {
	let conn = Connection::open_with_flags(
		db_path,
		rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
	)
	.map_err(|error| {
		anyhow::Error::new(error).context(format!(
			"not an openable sqlite file: {}",
			db_path.display()
		))
	})?;
	conn.pragma_query_value(None, "user_version", |row| row.get(0))
		.map_err(|error| {
			anyhow::Error::new(error)
				.context(format!("cannot read user_version: {}", db_path.display()))
		})
}

/// 探测 `core.db` 是否正被占用：开一个写事务再立刻回滚。
///
/// 为什么用写事务而不是“打开文件”/“看有没有 -wal”：SQLite 的写锁是**跨连接、
/// 跨进程**的，正在运行的 Core 持着写连接时 `BEGIN EXCLUSIVE` 会立刻拿到
/// `SQLITE_BUSY`；而单纯的 `open()` 在 Windows/Linux 上都会成功，判不出占用。
/// `busy_timeout=0` 是关键：探测必须立刻给结论，不能等写连接默认的 5 s 超时
/// （那会把“Core 还在跑”变成一次卡顿而不是一条 `CORE_BUSY`）。
///
/// 探测本身**不写任何行**（`BEGIN` 后立即 `ROLLBACK`），也不删除/改名任何文件：
/// 恢复入口“不强删”的承诺由这里保证。
///
/// **不是 SQLITE_BUSY 的失败一律算“没被用”**：目标库损坏（`SQLITE_NOTADB`）、
/// 权限不足、打开失败……这些情况下不可能有一个健康运行的 Core 正持着它，而恢复
/// 本来就是用来救这种目录的。真正的障碍会在随后的 `rename` 上暴露（Windows 上
/// 被占用的文件连改名都会失败），不需要在这里提前判死。
pub(crate) fn probe_exclusive(db_path: &Path) -> DbAvailability {
	if !db_path.exists() {
		return DbAvailability::Free;
	}
	let conn = match Connection::open_with_flags(
		db_path,
		rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
	) {
		Ok(conn) => conn,
		Err(error) => {
			eprintln!(
				"[restore] cannot open {} for a lock probe ({error}); treating it as free",
				db_path.display()
			);
			return DbAvailability::Free;
		}
	};
	if conn.busy_timeout(std::time::Duration::ZERO).is_err() {
		return DbAvailability::Free;
	}
	match conn.execute_batch("BEGIN EXCLUSIVE; ROLLBACK;") {
		Ok(()) => DbAvailability::Free,
		Err(error) => {
			let busy = matches!(
				error.sqlite_error_code(),
				Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
			);
			if busy {
				DbAvailability::InUse(format!("{error}"))
			} else {
				eprintln!(
					"[restore] lock probe on {} failed with a non-busy error ({error}); \
					 treating it as free",
					db_path.display()
				);
				DbAvailability::Free
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	use crate::store::test_util::*;

	/// P5：自动 checkpoint 阈值被抬到 [`WAL_AUTOCHECKPOINT_PAGES`] 后（正常路径
	/// 由维护线程做 PASSIVE），独立维护连接上的 PASSIVE checkpoint 必须能把写连接
	/// 产生的 WAL 帧复制回主库（不依赖写连接）；同时锁定一个关键事实：
	/// **PASSIVE 只回填、不复位/不截断 `-wal`**。
	#[test]
	fn wal_maintainer_passive_checkpoint_backfills_frames_but_does_not_shrink_wal() {
		let dir = tempfile::tempdir().unwrap();
		let mut store = Store::open(dir.path()).unwrap();

		// 写连接只写 WAL：200 行远低于安全网阈值，不会触发自动 checkpoint。
		let maintainer = WalMaintainer::open_core(dir.path());
		// 先给 WAL 一点内容，确认阈值判断基于真实文件大小。
		for i in 0..200_i64 {
			let mut meta = test_item_meta(&format!("item-wal-{i:03}"), &format!("sha-wal-{i:03}"));
			meta.created_ts_ms = i;
			store.insert_remote_item("acct", &meta, i).unwrap();
		}
		let before = maintainer.wal_size_bytes();
		assert!(
			before > 0,
			"低于安全网阈值的提交必须只写 -wal，不能被自动 checkpoint 清空"
		);

		let outcome = maintainer.checkpoint_passive().unwrap();
		assert!(!outcome.busy, "无读者/写者时应能完成 PASSIVE checkpoint");
		assert!(
			outcome.checkpointed_frames > 0,
			"PASSIVE checkpoint 必须复制 WAL 帧: {outcome:?}"
		);
		assert!(
			outcome.wal_bytes_after >= outcome.wal_bytes_before,
			"PASSIVE 不应截断 -wal（复位/截断只发生在 RESTART/TRUNCATE）: {outcome:?}"
		);
		// 独立连接做 checkpoint 后，主库对写连接立即可见（WAL 已回写）。
		assert_eq!(store.history_total_count_for_account("acct").unwrap(), 200);

		// 再写一条 → 写连接提交，WAL 继续增长但数据完整可读。
		store
			.insert_remote_item(
				"acct",
				&test_item_meta("item-wal-after", "sha-wal-after"),
				200,
			)
			.unwrap();
		assert_eq!(store.history_total_count_for_account("acct").unwrap(), 201);
	}

	/// P5：阈值路径的关键性质——PASSIVE 回填 + RESTART 复位后，**下一次写提交**
	/// 必须把 `-wal` 截回 `journal_size_limit`（8 MiB），从而真正限制 WAL 增长。
	#[test]
	fn wal_maintainer_restart_then_next_commit_truncates_wal_to_journal_limit() {
		let dir = tempfile::tempdir().unwrap();
		let mut store = Store::open(dir.path()).unwrap();
		let maintainer = WalMaintainer::open_core(dir.path());

		// 造出明显大于 journal_size_limit 的 WAL。
		for i in 0..2_000_i64 {
			let mut meta = test_item_meta(&format!("item-wal-{i:04}"), &format!("sha-wal-{i:04}"));
			meta.created_ts_ms = i;
			store.insert_remote_item("acct", &meta, i).unwrap();
		}
		let before = maintainer.wal_size_bytes();
		assert!(
			before > WAL_MAINTENANCE_JOURNAL_SIZE_LIMIT as u64,
			"测试前提：-wal 必须大于 journal_size_limit（实际 {before}）"
		);

		// 先 PASSIVE 回填（不拿写锁），再 RESTART 等读者并复位 WAL 头。
		let passive = maintainer.checkpoint_passive().unwrap();
		assert!(!passive.busy);
		let restart = maintainer.checkpoint_restart().unwrap();
		assert!(!restart.busy, "无并发读者时 RESTART 必须成功: {restart:?}");

		// 下一次提交写 WAL 头（frame 0），并按 journal_size_limit 截断文件。
		store
			.insert_remote_item(
				"acct",
				&test_item_meta("item-after-reset", "sha-after"),
				9_999,
			)
			.unwrap();
		let after = maintainer.wal_size_bytes();
		assert!(
			after <= WAL_MAINTENANCE_JOURNAL_SIZE_LIMIT as u64,
			"RESTART 后的下一次提交必须把 -wal 截回 journal_size_limit，实际 {after}（之前 {before}）"
		);
		assert_eq!(
			store.history_total_count_for_account("acct").unwrap(),
			2_001
		);
	}

	/// P5：维护连接是独立连接（不是 `query_only` 读池），因此能执行 checkpoint；
	/// 同时确认它不会顺手改业务连接上的 `wal_autocheckpoint` 设置：
	/// 维护连接保持 0（只做显式 checkpoint），写连接是安全网阈值。
	#[test]
	fn wal_maintainer_uses_independent_connection_and_keeps_autocheckpoint_off() {
		let dir = tempfile::tempdir().unwrap();
		let store = Store::open(dir.path()).unwrap();
		let maintainer = WalMaintainer::open_core(dir.path());
		// 维护连接自己也关闭自动 checkpoint，避免它在写路径上做隐式收尾。
		// 维护连接是惰性打开的，这里通过 with_conn 触发首次打开并读取 PRAGMA。
		let maint_auto: i64 = maintainer
			.with_conn(
				|conn| Ok(conn.pragma_query_value(None, "wal_autocheckpoint", |r| r.get(0))?),
			)
			.unwrap();
		assert_eq!(maint_auto, 0);
		let store_auto: i64 = store
			.conn
			.pragma_query_value(None, "wal_autocheckpoint", |r| r.get(0))
			.unwrap();
		assert_eq!(store_auto, WAL_AUTOCHECKPOINT_PAGES);
		// 维护连接不应带 query_only（否则 checkpoint 无法回写）。
		let query_only: i64 = maintainer
			.with_conn(|conn| Ok(conn.pragma_query_value(None, "query_only", |r| r.get(0))?))
			.unwrap();
		assert_eq!(query_only, 0);
	}
}

// ---------------------------------------------------------------------------
// D4（§4.3.2 禁止项 3）：备份/维护 SQL 的唯一实现点
//
// 说明：VACUUM INTO（备份快照）与 COUNT(*)（备份清单）是这里唯一的 SQL 出处；
// 为不增加 store/ 的目录条目预算（g9），它们与 WAL/checkpoint 同放在本文件
// （store 维护面）；生产路径经 Store 方法调用，logs.db（§4.3.2 允许的第二个连接
// 所有者）复用连接级函数。
// ---------------------------------------------------------------------------
impl super::Store {
	/// 把当前写连接快照 `VACUUM INTO` 到 `dest`。
	pub(crate) fn vacuum_into(&self, dest: &Path) -> anyhow::Result<()> {
		vacuum_into_connection(&self.conn, dest)
	}

	/// 统计固定表名的行数（表名来自调用方常量，不接受外部输入）。
	pub(crate) fn count_table_rows(&self, table: &str) -> anyhow::Result<i64> {
		count_table_rows_on(&self.conn, table)
	}
}

/// 连接级 `VACUUM INTO`：快照到 `dest`（`logs.db` 等第二个连接所有者复用）。
pub(crate) fn vacuum_into_connection(
	conn: &rusqlite::Connection,
	dest: &std::path::Path,
) -> anyhow::Result<()> {
	let dest = dest.to_string_lossy();
	conn.execute("VACUUM INTO ?1", rusqlite::params![dest.as_ref()])
		.map_err(|error| {
			anyhow::Error::new(error).context(format!("VACUUM INTO failed: {dest}"))
		})?;
	Ok(())
}

/// 连接级 `COUNT(*)`：表名来自调用方常量（同一段 SQL 供 `logs.db` 复用）。
pub(crate) fn count_table_rows_on(conn: &rusqlite::Connection, table: &str) -> anyhow::Result<i64> {
	conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
		row.get(0)
	})
	.map_err(|error| anyhow::Error::new(error).context(format!("COUNT(*) failed for {table}")))
}

#[cfg(test)]
mod vacuum_tests {
	use super::*;

	/// 纯搬迁回归：COUNT 对空表返回 0，VACUUM INTO 生成可再用 SQLite 打开的文件。
	#[test]
	fn vacuum_and_count_are_store_owned() {
		let dir = tempfile::tempdir().unwrap();
		let store = Store::open(dir.path()).unwrap();
		assert_eq!(store.count_table_rows("items").unwrap(), 0);

		let snapshot = dir.path().join("snapshot.db");
		store.vacuum_into(&snapshot).unwrap();
		assert!(snapshot.exists(), "VACUUM INTO 必须生成目标文件");
		let conn = Connection::open(&snapshot).unwrap();
		let n: i64 = conn
			.query_row("SELECT COUNT(*) FROM items", [], |row| row.get(0))
			.unwrap();
		assert_eq!(n, 0);
	}
}
