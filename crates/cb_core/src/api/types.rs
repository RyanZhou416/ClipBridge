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

/// Zero-PII numeric footprint estimate for a single runtime subsystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubsystemEstimate {
	pub name: String,
	pub count: u64,
	pub bytes: u64,
}

/// Lock-free, Zero-PII diagnostics ledger snapshot across core subsystems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreDiagnosticsSnapshot {
	pub core_version: String,
	pub phase: CorePhase,
	pub uptime_ms: u64,
	pub subsystems: Vec<SubsystemEstimate>,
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
pub enum TrustState {
	PendingTrust,
	Trusted,
	Revoked,
}

impl TrustState {
	pub fn as_str(&self) -> &'static str {
		match self {
			Self::PendingTrust => "pending_trust",
			Self::Trusted => "trusted",
			Self::Revoked => "revoked",
		}
	}

	pub fn parse(raw: &str) -> Option<Self> {
		match raw {
			"pending_trust" => Some(Self::PendingTrust),
			"trusted" => Some(Self::Trusted),
			"revoked" => Some(Self::Revoked),
			_ => None,
		}
	}
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PeerAddrs {
	pub relay_url: Option<String>,
	pub direct_addrs: Vec<String>,
	pub observed_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
	pub endpoint_id: String,
	pub device_name: String,
	pub trust_state: TrustState,
	pub share_to: bool,
	pub accept_from: bool,
	pub online: bool,
	pub session_epoch: u64,
	pub last_seen_ms: Option<i64>,
	pub last_addrs: Option<PeerAddrs>,
	pub pending_sas: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerQuery {
	pub include_revoked: bool,
	pub after_cursor: Option<String>,
	pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerPage {
	pub peers: Vec<PeerInfo>,
	pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerPolicyPatch {
	pub share_to: Option<bool>,
	pub accept_from: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairTicket {
	pub uri: String,
	pub endpoint_id: String,
	pub expires_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairImportState {
	Dialing,
	AlreadyTrusted,
	AlreadyPending,
	RePairingRevoked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairImportOutcome {
	pub endpoint_id: String,
	pub expires_ms: i64,
	pub state: PairImportState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncPeerState {
	Idle,
	Exchanging,
	Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceInfo {
	pub space_id: String,
	pub name: String,
	pub space_epoch: u64,
	pub space_key_id_hex: String,
	pub created_ms: i64,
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
