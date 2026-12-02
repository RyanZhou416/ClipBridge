// cb_core/src/cas.rs
//
// CAS 能力的**稳定路径出口**：实现住在 `content/`，本文件把 `crate::cas::*` 的
// 类型与常量路径固定下来（顶层模块名 `cas` 是 §4.3.1 的冻结名，实现目录叫
// `content`）。crate 内新代码可直接用 `crate::content::*`，两条路径指向同一批定义。

pub use crate::content::Cas;

pub use crate::content::CommitOutcome;

pub use crate::content::DURABILITY_QUEUE_CAPACITY;

pub use crate::content::DurabilityOutcome;

pub use crate::content::FileSyncer;

pub use crate::content::FSYNC_POLICY_ENV;

pub use crate::content::FsyncDecision;

pub use crate::content::FsyncPolicy;

pub use crate::content::LARGE_FILE_FSYNC_THRESHOLD_BYTES;

pub use crate::content::OsFileSyncer;

pub use crate::content::PendingSync;

pub use crate::content::DISK_FREE_RESERVE_BYTES;

pub use crate::content::ORPHAN_BLOB_MIN_AGE_MS;

pub use crate::content::ORPHAN_SWEEP_DELETE_BATCH;

pub use crate::content::OrphanSweepStats;

pub(crate) use crate::content::disk_space_allows;
