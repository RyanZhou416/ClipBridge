// cb_core/src/content/mod.rs
//
// CAS 能力层从 `cas.rs` 搬入本目录（§4.3.1）。**能力，不是执行体**：
// 不建专属线程；并发仍靠调用方的 `Semaphore` + 按 sha 键序列化（`commit_tmp_file*`）。
// 子模块：blob（路径/原子写）、fsync（策略/后台队列）、sweep（清扫/空间）、safety（唯一安全入口）。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};

use fsync::DurabilityQueue;

mod blob;
mod fsync;
mod safety;
mod sweep;

pub use fsync::CommitOutcome;

pub use fsync::DURABILITY_QUEUE_CAPACITY;

pub use fsync::DurabilityOutcome;

pub use fsync::FileSyncer;

pub use fsync::FSYNC_POLICY_ENV;

pub use fsync::FsyncDecision;

pub use fsync::FsyncPolicy;

pub use fsync::LARGE_FILE_FSYNC_THRESHOLD_BYTES;

pub use fsync::OsFileSyncer;

pub use fsync::PendingSync;

pub use sweep::DISK_FREE_RESERVE_BYTES;

pub use sweep::ORPHAN_BLOB_MIN_AGE_MS;

pub use sweep::ORPHAN_SWEEP_DELETE_BATCH;

pub use sweep::OrphanSweepStats;

pub(crate) use sweep::disk_space_allows;

#[derive(Clone, Debug)]
pub struct Cas {
	cache_dir: PathBuf,
	blobs_dir: PathBuf,
	tmp_dir: PathBuf,
	/// 接收路径采用的 fsync 策略（`Core::try_init` 解析一次后注入）。
	fsync_policy: FsyncPolicy,
	/// 可注入的同步实现：生产为真实 fsync，测试为计数器。
	syncer: Arc<dyn FileSyncer>,
	/// 后台补同步队列（每 Core 一份，clone 共享）。
	durability: Arc<DurabilityQueue>,
}

impl Cas {
	/// 默认构造：`large-only` 策略 + 真实 fsync。
	///
	/// 生产路径（`Core::try_init`）使用 [`Cas::new_with_policy`]，把从环境变量解析出的
	/// 策略显式注入；测试/会话夹具使用本函数即可保持默认行为。
	pub fn new(cache_dir: impl AsRef<Path>) -> anyhow::Result<Self> {
		Self::new_with_policy(cache_dir, FsyncPolicy::default())
	}

	/// 用指定 fsync 策略构造（`CB_FSYNC_POLICY` 在 `Core::try_init` 只解析一次）。
	pub fn new_with_policy(
		cache_dir: impl AsRef<Path>,
		policy: FsyncPolicy,
	) -> anyhow::Result<Self> {
		Self::new_with_syncer(cache_dir, policy, Arc::new(OsFileSyncer))
	}

	/// 测试入口：注入自定义同步实现，用于断言 sync 步骤被调用。
	pub(crate) fn new_with_syncer(
		cache_dir: impl AsRef<Path>,
		policy: FsyncPolicy,
		syncer: Arc<dyn FileSyncer>,
	) -> anyhow::Result<Self> {
		let cache_dir = cache_dir.as_ref().to_path_buf();
		let blobs_dir = cache_dir.join("blobs").join("sha256");
		let tmp_dir = cache_dir.join("tmp");
		fs::create_dir_all(&blobs_dir)?;
		fs::create_dir_all(&tmp_dir)?;
		println!("[cas] blobs_dir = {}", blobs_dir.display());
		let (tx, rx) = mpsc::channel(DURABILITY_QUEUE_CAPACITY);
		let (stop_tx, _stop_rx) = watch::channel(false);
		Ok(Self {
			cache_dir,
			blobs_dir,
			tmp_dir,
			fsync_policy: policy,
			syncer,
			durability: Arc::new(DurabilityQueue {
				tx,
				rx: Mutex::new(Some(rx)),
				started: AtomicBool::new(false),
				stop_tx,
			}),
		})
	}

	/// 本 Core 的 fsync 策略（接收路径只读这个值）。
	pub fn fsync_policy(&self) -> FsyncPolicy {
		self.fsync_policy
	}

	#[allow(dead_code)]
	pub fn cache_dir(&self) -> &Path {
		&self.cache_dir
	}
}
