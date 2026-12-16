use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorePhase {
	Starting,
	Running,
	Degraded,
	Stopping,
	Stopped,
}

impl CorePhase {
	/// Stable lowercase label used in diagnostics.
	pub fn as_str(&self) -> &'static str {
		match self {
			Self::Starting => "starting",
			Self::Running => "running",
			Self::Degraded => "degraded",
			Self::Stopping => "stopping",
			Self::Stopped => "stopped",
		}
	}
}

#[derive(Debug, Clone)]
pub enum CoreAuthMode {
	CreateProfile {
		account_password: String,
		recovery_key: String,
	},
	Unlock {
		account_password: String,
	},
	RecoverWithKey {
		recovery_key: String,
		new_account_password: String,
	},
}

#[derive(Debug, Clone)]
pub struct CoreConfig {
	pub instance_id: u64,
	pub data_root: String,
	pub profile_id: String,
	pub device_name: String,
	pub account_uid: String,
	pub auth: CoreAuthMode,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProfileSummary {
	pub profile_id: String,
	pub account_uid: String,
	pub device_name: String,
	pub created_ms: i64,
	pub last_opened_ms: Option<i64>,
	pub is_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthSnapshot {
	pub core_version: String,
	pub phase: CorePhase,
	pub profile_id: String,
	pub instance_id: u64,
	pub uptime_ms: u64,
	pub blob_cache_bytes: u64,
	pub active_ingest_leases: u32,
	pub active_read_leases: u32,
	pub connected_peers: u32,
	pub active_transfer_tasks: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShutdownReport {
	pub elapsed_ms: u64,
	pub phase: CorePhase,
	pub released_leases: u32,
	pub clean: bool,
}

/// 修改账号口令时必须重新输入的旧口令与新口令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotatePasswordRequest {
	pub old_password: String,
	pub new_password: String,
}

/// `rotate_account_password` 的结果：新的 `account_key_epoch` 与重包行数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotatePasswordOutcome {
	pub account_key_epoch: u64,
	pub rewrapped_spaces: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlobReceipt {
	pub lease_id: u64,
	pub blake3: [u8; 32],
	pub size_bytes: u64,
	pub durable: bool,
}

#[derive(Debug, Clone)]
pub struct BlobLeaseInfo {
	pub lease_id: u64,
	pub path: PathBuf,
	pub size_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlobOpenKind {
	Default,
	Preview,
}

/// 维护/GC 的作用域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GcScope {
	Cache,
	History,
	Tombstones,
	Staging,
	All,
}

/// 单个作用域的 GC 报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcScopeReport {
	pub scope: GcScope,
	pub elapsed_ms: u64,
	pub bytes_freed: u64,
	pub blobs_evicted: u32,
	pub blobs_deleted: u32,
	pub items_tombstoned: u32,
	pub tombstones_purged: u32,
	pub staging_files_removed: u32,
}

/// `trigger_gc` 的汇总报告：`scopes` 按执行顺序逐作用域列出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcReport {
	pub scopes: Vec<GcScopeReport>,
	pub elapsed_ms: u64,
	pub total_bytes_freed: u64,
}
