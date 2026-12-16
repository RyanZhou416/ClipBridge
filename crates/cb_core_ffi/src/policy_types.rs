//! `cb_core` UniFFI namespace 的策略与改密 DTO 映射。
//!
//! 每个类型与 `cb_core::policy` / `cb_core::api` 的同名类型一一对应，本模块只做
//! 映射，不复制任何判定逻辑。策略 DTO 只承载文本与数值，严禁出现原始字节载荷。

use cb_core::api as core_api;
use cb_core::policy as core_policy;

use crate::types::LogLevel;

macro_rules! policy_record {
	($core:ty => $ffi:ty { $($field:ident),+ $(,)? }) => {
		impl From<$core> for $ffi {
			fn from(value: $core) -> Self {
				Self { $($field: value.$field.into(),)+ }
			}
		}
		impl From<$ffi> for $core {
			fn from(value: $ffi) -> Self {
				Self { $($field: value.$field.into(),)+ }
			}
		}
	};
}

/// 本地剪贴板捕获开关与 FileList 扇出上限。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CapturePolicy {
	pub enabled: bool,
	pub max_files_per_list: u32,
}

/// 新摄入的软/硬字节上限。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LimitsPolicy {
	pub soft_text_bytes: u64,
	pub soft_image_bytes: u64,
	pub soft_file_total_bytes: u64,
	pub hard_text_bytes: u64,
	pub hard_image_bytes: u64,
	pub hard_file_total_bytes: u64,
}

/// 历史保留上限（`0` 表示不限制）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HistoryPolicy {
	pub max_items: u32,
	pub max_age_days: u32,
}

/// 远端缓存字节预算。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CachePolicy {
	pub max_bytes: u64,
}

/// 搜索候选窗口。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SearchPolicy {
	pub candidate_window: u32,
}

/// 新到达传输邀约的接受方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TransferAcceptPolicy {
	ManualApprove,
	AutoAcceptTrusted,
}

/// 目标目录同名冲突处理方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum NameConflictPolicy {
	AutoSuffix,
	Reject,
}

/// 定向文件传输策略。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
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

/// 未知对端成为可信对端的方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TrustPolicyMode {
	ManualApprove,
	AutoTrustSameAccount,
}

/// 对端信任策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct TrustPolicy {
	pub policy: TrustPolicyMode,
}

/// OpLog 同步开关。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct SyncPolicy {
	pub enabled: bool,
}

/// 对端首次受信时应用的默认标志。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct PeersPolicy {
	pub default_share_to: bool,
	pub default_accept_from: bool,
}

/// 本地 Endpoint 的 Relay 选择。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum RelayConfig {
	Disabled,
	Custom { urls: Vec<String> },
	Default,
}

/// 网络策略（mDNS 发现与 Relay 配置）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NetworkPolicy {
	pub mdns_enabled: bool,
	pub relay: RelayConfig,
}

/// 完整策略快照；`profile_policy` 是唯一权威来源。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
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

/// 分节替换补丁：给出的节整体替换，未给出的节保持原值。
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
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

/// 修改账号口令的旧/新口令请求。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RotatePasswordRequest {
	pub old_password: String,
	pub new_password: String,
}

/// `rotate_account_password` 的结果。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RotatePasswordOutcome {
	pub account_key_epoch: u64,
	pub rewrapped_spaces: u32,
}

policy_record!(core_policy::CapturePolicy => CapturePolicy {
	enabled,
	max_files_per_list,
});
policy_record!(core_policy::LimitsPolicy => LimitsPolicy {
	soft_text_bytes,
	soft_image_bytes,
	soft_file_total_bytes,
	hard_text_bytes,
	hard_image_bytes,
	hard_file_total_bytes,
});
policy_record!(core_policy::HistoryPolicy => HistoryPolicy {
	max_items,
	max_age_days,
});
policy_record!(core_policy::CachePolicy => CachePolicy { max_bytes });
policy_record!(core_policy::SearchPolicy => SearchPolicy { candidate_window });
policy_record!(core_policy::TransferPolicy => TransferPolicy {
	accept_policy,
	download_dir,
	max_task_files,
	max_task_file_bytes,
	max_task_bytes,
	max_pending_incoming_bytes,
	parallel_files_global,
	completed_retention_days,
	completed_max_records,
	name_conflict_policy,
});
policy_record!(core_policy::TrustPolicy => TrustPolicy { policy });
policy_record!(core_policy::SyncPolicy => SyncPolicy { enabled });
policy_record!(core_policy::PeersPolicy => PeersPolicy {
	default_share_to,
	default_accept_from,
});
policy_record!(core_policy::NetworkPolicy => NetworkPolicy {
	mdns_enabled,
	relay,
});
policy_record!(core_policy::ProfilePolicy => ProfilePolicy {
	capture,
	limits,
	history,
	cache,
	search,
	transfer,
	trust,
	sync,
	peers,
	network,
	log_level,
});
policy_record!(core_api::RotatePasswordRequest => RotatePasswordRequest {
	old_password,
	new_password,
});
policy_record!(core_api::RotatePasswordOutcome => RotatePasswordOutcome {
	account_key_epoch,
	rewrapped_spaces,
});

impl From<core_policy::TransferAcceptPolicy> for TransferAcceptPolicy {
	fn from(value: core_policy::TransferAcceptPolicy) -> Self {
		match value {
			core_policy::TransferAcceptPolicy::ManualApprove => Self::ManualApprove,
			core_policy::TransferAcceptPolicy::AutoAcceptTrusted => Self::AutoAcceptTrusted,
		}
	}
}

impl From<TransferAcceptPolicy> for core_policy::TransferAcceptPolicy {
	fn from(value: TransferAcceptPolicy) -> Self {
		match value {
			TransferAcceptPolicy::ManualApprove => Self::ManualApprove,
			TransferAcceptPolicy::AutoAcceptTrusted => Self::AutoAcceptTrusted,
		}
	}
}

impl From<core_policy::NameConflictPolicy> for NameConflictPolicy {
	fn from(value: core_policy::NameConflictPolicy) -> Self {
		match value {
			core_policy::NameConflictPolicy::AutoSuffix => Self::AutoSuffix,
			core_policy::NameConflictPolicy::Reject => Self::Reject,
		}
	}
}

impl From<NameConflictPolicy> for core_policy::NameConflictPolicy {
	fn from(value: NameConflictPolicy) -> Self {
		match value {
			NameConflictPolicy::AutoSuffix => Self::AutoSuffix,
			NameConflictPolicy::Reject => Self::Reject,
		}
	}
}

impl From<core_policy::TrustPolicyMode> for TrustPolicyMode {
	fn from(value: core_policy::TrustPolicyMode) -> Self {
		match value {
			core_policy::TrustPolicyMode::ManualApprove => Self::ManualApprove,
			core_policy::TrustPolicyMode::AutoTrustSameAccount => Self::AutoTrustSameAccount,
		}
	}
}

impl From<TrustPolicyMode> for core_policy::TrustPolicyMode {
	fn from(value: TrustPolicyMode) -> Self {
		match value {
			TrustPolicyMode::ManualApprove => Self::ManualApprove,
			TrustPolicyMode::AutoTrustSameAccount => Self::AutoTrustSameAccount,
		}
	}
}

impl From<core_policy::RelayConfig> for RelayConfig {
	fn from(value: core_policy::RelayConfig) -> Self {
		match value {
			core_policy::RelayConfig::Disabled => Self::Disabled,
			core_policy::RelayConfig::Custom { urls } => Self::Custom { urls },
			core_policy::RelayConfig::Default => Self::Default,
		}
	}
}

impl From<RelayConfig> for core_policy::RelayConfig {
	fn from(value: RelayConfig) -> Self {
		match value {
			RelayConfig::Disabled => Self::Disabled,
			RelayConfig::Custom { urls } => Self::Custom { urls },
			RelayConfig::Default => Self::Default,
		}
	}
}

impl From<core_policy::PolicyPatch> for PolicyPatch {
	fn from(value: core_policy::PolicyPatch) -> Self {
		Self {
			capture: value.capture.map(Into::into),
			limits: value.limits.map(Into::into),
			history: value.history.map(Into::into),
			cache: value.cache.map(Into::into),
			search: value.search.map(Into::into),
			transfer: value.transfer.map(Into::into),
			trust: value.trust.map(Into::into),
			sync: value.sync.map(Into::into),
			peers: value.peers.map(Into::into),
			network: value.network.map(Into::into),
			log_level: value.log_level.map(Into::into),
		}
	}
}

impl From<PolicyPatch> for core_policy::PolicyPatch {
	fn from(value: PolicyPatch) -> Self {
		Self {
			capture: value.capture.map(Into::into),
			limits: value.limits.map(Into::into),
			history: value.history.map(Into::into),
			cache: value.cache.map(Into::into),
			search: value.search.map(Into::into),
			transfer: value.transfer.map(Into::into),
			trust: value.trust.map(Into::into),
			sync: value.sync.map(Into::into),
			peers: value.peers.map(Into::into),
			network: value.network.map(Into::into),
			log_level: value.log_level.map(Into::into),
		}
	}
}
