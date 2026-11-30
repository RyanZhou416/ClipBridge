// cb_core/src/cas.rs
//
// t25（G2）：CAS 实现已按 §4.3.1 搬进 `content/`；本文件是**兼容壳**，
// `crate::cas::*` 路径继续可用（lib.rs 无需改动，见其过渡说明）。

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
