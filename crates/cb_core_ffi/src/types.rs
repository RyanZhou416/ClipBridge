//! `cb_core` UniFFI namespace 的控制面 DTO 映射。
//!
//! 每个类型与 `cb_core::api` 的同名类型字段一一对应，本模块只做映射，不复制任何
//! 判定逻辑。控制面 DTO 只承载轻量文本/数值，不得携带大载荷或 Base64 正文；唯一
//! 例外是 `KeyStoreProvider` 回调的 32-byte DeviceKey seed（见 `callback_gate.rs`）。

use cb_core::api as core_api;

use crate::policy_types::ProfilePolicy;

/// 生命周期阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CorePhase {
	Starting,
	Running,
	Degraded,
	Stopping,
	Stopped,
}

/// 构造配置中的认证方式。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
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

/// `CoreClient::new` 的构造配置（输入，不是可突变状态）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CoreConfig {
	pub instance_id: u64,
	pub data_root: String,
	pub profile_id: String,
	pub device_name: String,
	pub account_uid: String,
	pub auth: CoreAuthMode,
}

/// `list_profiles` 返回的 Profile 元数据摘要。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ProfileSummary {
	pub profile_id: String,
	pub account_uid: String,
	pub device_name: String,
	pub created_ms: i64,
	pub last_opened_ms: Option<i64>,
	pub is_active: bool,
}

/// 无锁健康快照（零 SQL、零通道、零互斥）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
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

/// `shutdown` 返回的关闭报告。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ShutdownReport {
	pub elapsed_ms: u64,
	pub phase: CorePhase,
	pub released_leases: u32,
	pub clean: bool,
}

/// 维护/GC 的作用域。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum GcScope {
	Cache,
	History,
	Tombstones,
	Staging,
	All,
}

/// 单个作用域的 GC 报告。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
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
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GcReport {
	pub scopes: Vec<GcScopeReport>,
	pub elapsed_ms: u64,
	pub total_bytes_freed: u64,
}

/// 统一 5 级日志级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum LogLevel {
	Trace,
	Debug,
	Info,
	Warn,
	Error,
}

/// 日志记录来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum LogSource {
	Core,
	HostILogger,
	OsLog,
	Bootstrap,
	LogStore,
}

/// 结构化日志记录（与 `cb_core::api::LogRecord` 同字段）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LogRecord {
	pub ts_ms: i64,
	pub level: LogLevel,
	pub source: LogSource,
	pub module: String,
	pub trace_id: Option<String>,
	pub profile_id: Option<String>,
	pub message: String,
	pub fields_json: Option<String>,
}

/// 强类型事件载荷。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
// PolicyUpdated carries the typed snapshot required by the event contract.
#[allow(clippy::large_enum_variant)]
pub enum CoreEvent {
	PhaseChanged {
		phase: CorePhase,
		reason: Option<String>,
	},
	StreamGap {
		dropped_count: u64,
	},
	PolicyUpdated {
		policy: ProfilePolicy,
	},
	AccountKeyRotated {
		account_key_epoch: u64,
	},
}

/// 事件信封：`seq` 在单实例内单调递增。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CoreEventEnvelope {
	pub seq: u64,
	pub ts_ms: i64,
	pub event: CoreEvent,
}

impl From<core_api::CorePhase> for CorePhase {
	fn from(value: core_api::CorePhase) -> Self {
		match value {
			core_api::CorePhase::Starting => Self::Starting,
			core_api::CorePhase::Running => Self::Running,
			core_api::CorePhase::Degraded => Self::Degraded,
			core_api::CorePhase::Stopping => Self::Stopping,
			core_api::CorePhase::Stopped => Self::Stopped,
		}
	}
}

impl From<CorePhase> for core_api::CorePhase {
	fn from(value: CorePhase) -> Self {
		match value {
			CorePhase::Starting => Self::Starting,
			CorePhase::Running => Self::Running,
			CorePhase::Degraded => Self::Degraded,
			CorePhase::Stopping => Self::Stopping,
			CorePhase::Stopped => Self::Stopped,
		}
	}
}

impl From<core_api::CoreAuthMode> for CoreAuthMode {
	fn from(value: core_api::CoreAuthMode) -> Self {
		match value {
			core_api::CoreAuthMode::CreateProfile {
				account_password,
				recovery_key,
			} => Self::CreateProfile {
				account_password,
				recovery_key,
			},
			core_api::CoreAuthMode::Unlock { account_password } => {
				Self::Unlock { account_password }
			}
			core_api::CoreAuthMode::RecoverWithKey {
				recovery_key,
				new_account_password,
			} => Self::RecoverWithKey {
				recovery_key,
				new_account_password,
			},
		}
	}
}

impl From<CoreAuthMode> for core_api::CoreAuthMode {
	fn from(value: CoreAuthMode) -> Self {
		match value {
			CoreAuthMode::CreateProfile {
				account_password,
				recovery_key,
			} => Self::CreateProfile {
				account_password,
				recovery_key,
			},
			CoreAuthMode::Unlock { account_password } => Self::Unlock { account_password },
			CoreAuthMode::RecoverWithKey {
				recovery_key,
				new_account_password,
			} => Self::RecoverWithKey {
				recovery_key,
				new_account_password,
			},
		}
	}
}

impl From<core_api::CoreConfig> for CoreConfig {
	fn from(value: core_api::CoreConfig) -> Self {
		Self {
			instance_id: value.instance_id,
			data_root: value.data_root,
			profile_id: value.profile_id,
			device_name: value.device_name,
			account_uid: value.account_uid,
			auth: value.auth.into(),
		}
	}
}

impl From<CoreConfig> for core_api::CoreConfig {
	fn from(value: CoreConfig) -> Self {
		Self {
			instance_id: value.instance_id,
			data_root: value.data_root,
			profile_id: value.profile_id,
			device_name: value.device_name,
			account_uid: value.account_uid,
			auth: value.auth.into(),
		}
	}
}

impl From<core_api::ProfileSummary> for ProfileSummary {
	fn from(value: core_api::ProfileSummary) -> Self {
		Self {
			profile_id: value.profile_id,
			account_uid: value.account_uid,
			device_name: value.device_name,
			created_ms: value.created_ms,
			last_opened_ms: value.last_opened_ms,
			is_active: value.is_active,
		}
	}
}

impl From<ProfileSummary> for core_api::ProfileSummary {
	fn from(value: ProfileSummary) -> Self {
		Self {
			profile_id: value.profile_id,
			account_uid: value.account_uid,
			device_name: value.device_name,
			created_ms: value.created_ms,
			last_opened_ms: value.last_opened_ms,
			is_active: value.is_active,
		}
	}
}

impl From<core_api::HealthSnapshot> for HealthSnapshot {
	fn from(value: core_api::HealthSnapshot) -> Self {
		Self {
			core_version: value.core_version,
			phase: value.phase.into(),
			profile_id: value.profile_id,
			instance_id: value.instance_id,
			uptime_ms: value.uptime_ms,
			blob_cache_bytes: value.blob_cache_bytes,
			active_ingest_leases: value.active_ingest_leases,
			active_read_leases: value.active_read_leases,
			connected_peers: value.connected_peers,
			active_transfer_tasks: value.active_transfer_tasks,
		}
	}
}

impl From<HealthSnapshot> for core_api::HealthSnapshot {
	fn from(value: HealthSnapshot) -> Self {
		Self {
			core_version: value.core_version,
			phase: value.phase.into(),
			profile_id: value.profile_id,
			instance_id: value.instance_id,
			uptime_ms: value.uptime_ms,
			blob_cache_bytes: value.blob_cache_bytes,
			active_ingest_leases: value.active_ingest_leases,
			active_read_leases: value.active_read_leases,
			connected_peers: value.connected_peers,
			active_transfer_tasks: value.active_transfer_tasks,
		}
	}
}

impl From<core_api::ShutdownReport> for ShutdownReport {
	fn from(value: core_api::ShutdownReport) -> Self {
		Self {
			elapsed_ms: value.elapsed_ms,
			phase: value.phase.into(),
			released_leases: value.released_leases,
			clean: value.clean,
		}
	}
}

impl From<ShutdownReport> for core_api::ShutdownReport {
	fn from(value: ShutdownReport) -> Self {
		Self {
			elapsed_ms: value.elapsed_ms,
			phase: value.phase.into(),
			released_leases: value.released_leases,
			clean: value.clean,
		}
	}
}

impl From<core_api::GcScope> for GcScope {
	fn from(value: core_api::GcScope) -> Self {
		match value {
			core_api::GcScope::Cache => Self::Cache,
			core_api::GcScope::History => Self::History,
			core_api::GcScope::Tombstones => Self::Tombstones,
			core_api::GcScope::Staging => Self::Staging,
			core_api::GcScope::All => Self::All,
		}
	}
}

impl From<GcScope> for core_api::GcScope {
	fn from(value: GcScope) -> Self {
		match value {
			GcScope::Cache => Self::Cache,
			GcScope::History => Self::History,
			GcScope::Tombstones => Self::Tombstones,
			GcScope::Staging => Self::Staging,
			GcScope::All => Self::All,
		}
	}
}

impl From<core_api::GcScopeReport> for GcScopeReport {
	fn from(value: core_api::GcScopeReport) -> Self {
		Self {
			scope: value.scope.into(),
			elapsed_ms: value.elapsed_ms,
			bytes_freed: value.bytes_freed,
			blobs_evicted: value.blobs_evicted,
			blobs_deleted: value.blobs_deleted,
			items_tombstoned: value.items_tombstoned,
			tombstones_purged: value.tombstones_purged,
			staging_files_removed: value.staging_files_removed,
		}
	}
}

impl From<GcScopeReport> for core_api::GcScopeReport {
	fn from(value: GcScopeReport) -> Self {
		Self {
			scope: value.scope.into(),
			elapsed_ms: value.elapsed_ms,
			bytes_freed: value.bytes_freed,
			blobs_evicted: value.blobs_evicted,
			blobs_deleted: value.blobs_deleted,
			items_tombstoned: value.items_tombstoned,
			tombstones_purged: value.tombstones_purged,
			staging_files_removed: value.staging_files_removed,
		}
	}
}

impl From<core_api::GcReport> for GcReport {
	fn from(value: core_api::GcReport) -> Self {
		Self {
			scopes: value.scopes.into_iter().map(Into::into).collect(),
			elapsed_ms: value.elapsed_ms,
			total_bytes_freed: value.total_bytes_freed,
		}
	}
}

impl From<GcReport> for core_api::GcReport {
	fn from(value: GcReport) -> Self {
		Self {
			scopes: value.scopes.into_iter().map(Into::into).collect(),
			elapsed_ms: value.elapsed_ms,
			total_bytes_freed: value.total_bytes_freed,
		}
	}
}

impl From<core_api::LogLevel> for LogLevel {
	fn from(value: core_api::LogLevel) -> Self {
		match value {
			core_api::LogLevel::Trace => Self::Trace,
			core_api::LogLevel::Debug => Self::Debug,
			core_api::LogLevel::Info => Self::Info,
			core_api::LogLevel::Warn => Self::Warn,
			core_api::LogLevel::Error => Self::Error,
		}
	}
}

impl From<LogLevel> for core_api::LogLevel {
	fn from(value: LogLevel) -> Self {
		match value {
			LogLevel::Trace => Self::Trace,
			LogLevel::Debug => Self::Debug,
			LogLevel::Info => Self::Info,
			LogLevel::Warn => Self::Warn,
			LogLevel::Error => Self::Error,
		}
	}
}

impl From<core_api::LogSource> for LogSource {
	fn from(value: core_api::LogSource) -> Self {
		match value {
			core_api::LogSource::Core => Self::Core,
			core_api::LogSource::HostILogger => Self::HostILogger,
			core_api::LogSource::OsLog => Self::OsLog,
			core_api::LogSource::Bootstrap => Self::Bootstrap,
			core_api::LogSource::LogStore => Self::LogStore,
		}
	}
}

impl From<LogSource> for core_api::LogSource {
	fn from(value: LogSource) -> Self {
		match value {
			LogSource::Core => Self::Core,
			LogSource::HostILogger => Self::HostILogger,
			LogSource::OsLog => Self::OsLog,
			LogSource::Bootstrap => Self::Bootstrap,
			LogSource::LogStore => Self::LogStore,
		}
	}
}

impl From<core_api::LogRecord> for LogRecord {
	fn from(value: core_api::LogRecord) -> Self {
		Self {
			ts_ms: value.ts_ms,
			level: value.level.into(),
			source: value.source.into(),
			module: value.module,
			trace_id: value.trace_id,
			profile_id: value.profile_id,
			message: value.message,
			fields_json: value.fields_json,
		}
	}
}

impl From<LogRecord> for core_api::LogRecord {
	fn from(value: LogRecord) -> Self {
		Self {
			ts_ms: value.ts_ms,
			level: value.level.into(),
			source: value.source.into(),
			module: value.module,
			trace_id: value.trace_id,
			profile_id: value.profile_id,
			message: value.message,
			fields_json: value.fields_json,
		}
	}
}

impl From<core_api::CoreEvent> for CoreEvent {
	fn from(value: core_api::CoreEvent) -> Self {
		match value {
			core_api::CoreEvent::PhaseChanged { phase, reason } => Self::PhaseChanged {
				phase: phase.into(),
				reason,
			},
			core_api::CoreEvent::StreamGap { dropped_count } => Self::StreamGap { dropped_count },
			core_api::CoreEvent::PolicyUpdated { policy } => Self::PolicyUpdated {
				policy: policy.into(),
			},
			core_api::CoreEvent::AccountKeyRotated { account_key_epoch } => {
				Self::AccountKeyRotated { account_key_epoch }
			}
		}
	}
}

impl From<CoreEvent> for core_api::CoreEvent {
	fn from(value: CoreEvent) -> Self {
		match value {
			CoreEvent::PhaseChanged { phase, reason } => Self::PhaseChanged {
				phase: phase.into(),
				reason,
			},
			CoreEvent::StreamGap { dropped_count } => Self::StreamGap { dropped_count },
			CoreEvent::PolicyUpdated { policy } => Self::PolicyUpdated {
				policy: policy.into(),
			},
			CoreEvent::AccountKeyRotated { account_key_epoch } => {
				Self::AccountKeyRotated { account_key_epoch }
			}
		}
	}
}

impl From<core_api::CoreEventEnvelope> for CoreEventEnvelope {
	fn from(value: core_api::CoreEventEnvelope) -> Self {
		Self {
			seq: value.seq,
			ts_ms: value.ts_ms,
			event: value.event.into(),
		}
	}
}

impl From<CoreEventEnvelope> for core_api::CoreEventEnvelope {
	fn from(value: CoreEventEnvelope) -> Self {
		Self {
			seq: value.seq,
			ts_ms: value.ts_ms,
			event: value.event.into(),
		}
	}
}
