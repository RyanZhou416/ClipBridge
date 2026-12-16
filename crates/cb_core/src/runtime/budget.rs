//! Single source of truth for Core budget constants.

pub const CORE_VERSION: &str = "0.1.0";
pub const MAX_CONTROL_DTO_BYTES: usize = 256 * 1024;
pub const CB_DATA_MAX_INGEST_BYTES: u64 = 64 * 1024 * 1024 * 1024;
pub const CB_DATA_MAX_SLICE_MAP_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const CB_DATA_MAX_PATH_BYTES: u64 = 32_768;
pub const MAX_INGEST_LEASES: u32 = 64;
pub const MAX_READ_LEASES: u32 = 128;
pub const INGEST_LEASE_TTL_MS: i64 = 30_000;
pub const READ_LEASE_TTL_MS: i64 = 300_000;
pub const SHUTDOWN_TOTAL_BUDGET_MS: u64 = 3_000;
pub const LOG_BATCH_MAX_RECORDS: usize = 64;
pub const LOG_BATCH_FLUSH_MS: u64 = 100;
