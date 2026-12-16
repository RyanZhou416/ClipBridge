use std::path::{Path, PathBuf};

use crate::api::events::LogLevel;
use crate::policy::types::{
	CachePolicy, CapturePolicy, HistoryPolicy, LimitsPolicy, NameConflictPolicy, NetworkPolicy,
	PeersPolicy, ProfilePolicy, RelayConfig, SearchPolicy, SyncPolicy, TransferAcceptPolicy,
	TransferPolicy, TrustPolicy, TrustPolicyMode,
};

pub(crate) const KIB: u64 = 1024;
pub(crate) const MIB: u64 = 1024 * KIB;
pub(crate) const GIB: u64 = 1024 * MIB;
pub(crate) const TIB: u64 = 1024 * GIB;

const DEFAULT_CAPTURE_ENABLED: bool = true;
const DEFAULT_MAX_FILES_PER_LIST: u32 = 128;
const DEFAULT_SOFT_TEXT_BYTES: u64 = MIB;
const DEFAULT_SOFT_IMAGE_BYTES: u64 = 30 * MIB;
const DEFAULT_SOFT_FILE_TOTAL_BYTES: u64 = 300 * MIB;
const DEFAULT_HARD_TEXT_BYTES: u64 = 16 * MIB;
const DEFAULT_HARD_IMAGE_BYTES: u64 = 256 * MIB;
const DEFAULT_HARD_FILE_TOTAL_BYTES: u64 = 2 * GIB;
const DEFAULT_HISTORY_MAX_ITEMS: u32 = 50_000;
const DEFAULT_HISTORY_MAX_AGE_DAYS: u32 = 0;
const DEFAULT_CACHE_MAX_BYTES: u64 = GIB;
const DEFAULT_SEARCH_CANDIDATE_WINDOW: u32 = 2000;
const DEFAULT_TRANSFER_ACCEPT_POLICY: TransferAcceptPolicy = TransferAcceptPolicy::ManualApprove;
const DEFAULT_TRANSFER_MAX_TASK_FILES: u32 = 512;
const DEFAULT_TRANSFER_MAX_TASK_FILE_BYTES: u64 = 4 * GIB;
const DEFAULT_TRANSFER_MAX_TASK_BYTES: u64 = 16 * GIB;
const DEFAULT_TRANSFER_MAX_PENDING_INCOMING_BYTES: u64 = 8 * GIB;
const DEFAULT_TRANSFER_PARALLEL_FILES_GLOBAL: u32 = 2;
const DEFAULT_TRANSFER_COMPLETED_RETENTION_DAYS: u32 = 30;
const DEFAULT_TRANSFER_COMPLETED_MAX_RECORDS: u32 = 200;
const DEFAULT_TRANSFER_NAME_CONFLICT_POLICY: NameConflictPolicy = NameConflictPolicy::AutoSuffix;
const DEFAULT_TRUST_POLICY_MODE: TrustPolicyMode = TrustPolicyMode::ManualApprove;
const DEFAULT_SYNC_ENABLED: bool = true;
const DEFAULT_PEERS_DEFAULT_SHARE_TO: bool = true;
const DEFAULT_PEERS_DEFAULT_ACCEPT_FROM: bool = true;
const DEFAULT_NETWORK_MDNS_ENABLED: bool = true;
const DEFAULT_RELAY_CONFIG: RelayConfig = RelayConfig::Default;
const DEFAULT_LOG_LEVEL: LogLevel = LogLevel::Info;

macro_rules! impl_default {
	($type:ty, $value:expr) => {
		impl Default for $type {
			fn default() -> Self {
				$value
			}
		}
	};
}

impl_default!(
	CapturePolicy,
	CapturePolicy {
		enabled: DEFAULT_CAPTURE_ENABLED,
		max_files_per_list: DEFAULT_MAX_FILES_PER_LIST
	}
);
impl_default!(
	LimitsPolicy,
	LimitsPolicy {
		soft_text_bytes: DEFAULT_SOFT_TEXT_BYTES,
		soft_image_bytes: DEFAULT_SOFT_IMAGE_BYTES,
		soft_file_total_bytes: DEFAULT_SOFT_FILE_TOTAL_BYTES,
		hard_text_bytes: DEFAULT_HARD_TEXT_BYTES,
		hard_image_bytes: DEFAULT_HARD_IMAGE_BYTES,
		hard_file_total_bytes: DEFAULT_HARD_FILE_TOTAL_BYTES,
	}
);
impl_default!(
	HistoryPolicy,
	HistoryPolicy {
		max_items: DEFAULT_HISTORY_MAX_ITEMS,
		max_age_days: DEFAULT_HISTORY_MAX_AGE_DAYS
	}
);
impl_default!(
	CachePolicy,
	CachePolicy {
		max_bytes: DEFAULT_CACHE_MAX_BYTES
	}
);
impl_default!(
	SearchPolicy,
	SearchPolicy {
		candidate_window: DEFAULT_SEARCH_CANDIDATE_WINDOW
	}
);
impl_default!(TransferAcceptPolicy, DEFAULT_TRANSFER_ACCEPT_POLICY);
impl_default!(NameConflictPolicy, DEFAULT_TRANSFER_NAME_CONFLICT_POLICY);
impl_default!(TrustPolicyMode, DEFAULT_TRUST_POLICY_MODE);
impl_default!(
	TransferPolicy,
	TransferPolicy {
		accept_policy: DEFAULT_TRANSFER_ACCEPT_POLICY,
		download_dir: platform_download_dir().unwrap_or_default(),
		max_task_files: DEFAULT_TRANSFER_MAX_TASK_FILES,
		max_task_file_bytes: DEFAULT_TRANSFER_MAX_TASK_FILE_BYTES,
		max_task_bytes: DEFAULT_TRANSFER_MAX_TASK_BYTES,
		max_pending_incoming_bytes: DEFAULT_TRANSFER_MAX_PENDING_INCOMING_BYTES,
		parallel_files_global: DEFAULT_TRANSFER_PARALLEL_FILES_GLOBAL,
		completed_retention_days: DEFAULT_TRANSFER_COMPLETED_RETENTION_DAYS,
		completed_max_records: DEFAULT_TRANSFER_COMPLETED_MAX_RECORDS,
		name_conflict_policy: DEFAULT_TRANSFER_NAME_CONFLICT_POLICY,
	}
);
impl_default!(
	TrustPolicy,
	TrustPolicy {
		policy: DEFAULT_TRUST_POLICY_MODE
	}
);
impl_default!(
	SyncPolicy,
	SyncPolicy {
		enabled: DEFAULT_SYNC_ENABLED
	}
);
impl_default!(
	PeersPolicy,
	PeersPolicy {
		default_share_to: DEFAULT_PEERS_DEFAULT_SHARE_TO,
		default_accept_from: DEFAULT_PEERS_DEFAULT_ACCEPT_FROM,
	}
);
impl_default!(RelayConfig, DEFAULT_RELAY_CONFIG);
impl_default!(
	NetworkPolicy,
	NetworkPolicy {
		mdns_enabled: DEFAULT_NETWORK_MDNS_ENABLED,
		relay: DEFAULT_RELAY_CONFIG
	}
);
impl_default!(
	ProfilePolicy,
	ProfilePolicy {
		capture: CapturePolicy::default(),
		limits: LimitsPolicy::default(),
		history: HistoryPolicy::default(),
		cache: CachePolicy::default(),
		search: SearchPolicy::default(),
		transfer: TransferPolicy::default(),
		trust: TrustPolicy::default(),
		sync: SyncPolicy::default(),
		peers: PeersPolicy::default(),
		network: NetworkPolicy::default(),
		log_level: DEFAULT_LOG_LEVEL,
	}
);

/// `<user downloads>/ClipBridge`, or a canonical absolute path outside `data_root`.
pub fn default_download_dir(data_root: &Path) -> String {
	let platform_default =
		platform_download_dir().filter(|dir| !Path::new(dir).starts_with(data_root));
	if let Some(dir) = platform_default {
		return dir;
	}
	if let Some(parent) = data_root.parent() {
		if let Some(dir) = absolute_string(parent.join("ClipBridgeDownloads")) {
			return dir;
		}
	}
	absolute_string(std::env::temp_dir().join("ClipBridgeDownloads")).unwrap_or_default()
}

/// Default policy for a Profile rooted at `data_root`.
pub fn default_policy(data_root: &Path) -> ProfilePolicy {
	let mut policy = ProfilePolicy::default();
	policy.transfer.download_dir = default_download_dir(data_root);
	policy
}

fn platform_download_dir() -> Option<String> {
	let root = platform_downloads_root()?;
	absolute_string(root.join("ClipBridge"))
}

fn absolute_string(path: PathBuf) -> Option<String> {
	if path.is_absolute() {
		Some(path.to_string_lossy().into_owned())
	} else {
		None
	}
}

#[cfg(windows)]
fn platform_downloads_root() -> Option<PathBuf> {
	let profile = std::env::var_os("USERPROFILE")?;
	Some(PathBuf::from(profile).join("Downloads"))
}

#[cfg(not(windows))]
fn platform_downloads_root() -> Option<PathBuf> {
	if let Some(xdg) = std::env::var_os("XDG_DOWNLOAD_DIR") {
		let dir = PathBuf::from(xdg);
		if dir.is_absolute() {
			return Some(dir);
		}
	}
	let home = std::env::var_os("HOME")?;
	Some(PathBuf::from(home).join("Downloads"))
}
