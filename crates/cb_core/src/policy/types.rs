use serde::{Deserialize, Serialize};

use crate::api::events::LogLevel;

/// Local clipboard capture switch and FileList fan-out bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturePolicy {
	pub enabled: bool,
	pub max_files_per_list: u32,
}

/// Local soft/hard byte limits applied to new ingests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitsPolicy {
	pub soft_text_bytes: u64,
	pub soft_image_bytes: u64,
	pub soft_file_total_bytes: u64,
	pub hard_text_bytes: u64,
	pub hard_image_bytes: u64,
	pub hard_file_total_bytes: u64,
}

/// History retention bounds (`0` disables the corresponding limit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPolicy {
	pub max_items: u32,
	pub max_age_days: u32,
}

/// Remote-cache byte budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachePolicy {
	pub max_bytes: u64,
}

/// Search candidate window used when the caller does not pass one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPolicy {
	pub candidate_window: u32,
}

/// How a newly arrived transfer offer is accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferAcceptPolicy {
	ManualApprove,
	AutoAcceptTrusted,
}

/// How a name collision in the destination directory is resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NameConflictPolicy {
	AutoSuffix,
	Reject,
}

/// Directed file-transfer policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferPolicy {
	pub accept_policy: TransferAcceptPolicy,
	pub download_dir: String,
	pub max_task_files: u32,
	pub max_task_file_bytes: u64,
	pub max_task_bytes: u64,
	pub max_pending_incoming_bytes: u64,
	pub parallel_files_global: u32,
	pub completed_retention_days: u32,
	pub completed_max_records: u32,
	pub name_conflict_policy: NameConflictPolicy,
}

/// How unknown peers become trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrustPolicyMode {
	ManualApprove,
	AutoTrustSameAccount,
}

/// Peer trust policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustPolicy {
	pub policy: TrustPolicyMode,
}

/// OpLog synchronization switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncPolicy {
	pub enabled: bool,
}

/// Default flags applied to peers when they first become trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeersPolicy {
	pub default_share_to: bool,
	pub default_accept_from: bool,
}

/// Relay selection for the local Endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayConfig {
	Disabled,
	Custom { urls: Vec<String> },
	Default,
}

/// Network policy (mDNS discovery and relay configuration).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkPolicy {
	pub mdns_enabled: bool,
	pub relay: RelayConfig,
}

/// Complete policy snapshot; `profile_policy` is the single source of truth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfilePolicy {
	pub capture: CapturePolicy,
	pub limits: LimitsPolicy,
	pub history: HistoryPolicy,
	pub cache: CachePolicy,
	pub search: SearchPolicy,
	pub transfer: TransferPolicy,
	pub trust: TrustPolicy,
	pub sync: SyncPolicy,
	pub peers: PeersPolicy,
	pub network: NetworkPolicy,
	pub log_level: LogLevel,
}

/// Section-replacement patch: provided sections replace the current one as a
/// whole, omitted sections stay unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicyPatch {
	pub capture: Option<CapturePolicy>,
	pub limits: Option<LimitsPolicy>,
	pub history: Option<HistoryPolicy>,
	pub cache: Option<CachePolicy>,
	pub search: Option<SearchPolicy>,
	pub transfer: Option<TransferPolicy>,
	pub trust: Option<TrustPolicy>,
	pub sync: Option<SyncPolicy>,
	pub peers: Option<PeersPolicy>,
	pub network: Option<NetworkPolicy>,
	pub log_level: Option<LogLevel>,
}
