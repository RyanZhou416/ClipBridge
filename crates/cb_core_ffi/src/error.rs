//! `cb_core` UniFFI namespace 的强类型错误。
//!
//! [`CoreError`] 与 `cb_core::api::CoreError` 变体 1:1 对应，[`CoreErrorCode`] 与
//! [`CoreError`] 变体 1:1 对应。外壳只允许通过变体或 [`core_error_code`] 做确定性
//! 本地化查表，严禁解析英文错误文本（Core 文档 §4.5.6）。
//!
//! 本文件只做映射，不复制 `cb_core` 的任何判定逻辑。

use cb_core::api::{CoreError as ApiError, CoreErrorCode as ApiErrorCode};

/// 稳定跨语言错误码：与 [`CoreError`] 变体 1:1 映射。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum CoreErrorCode {
	InvalidArgument,
	ProfileNotFound,
	ProfileAlreadyExists,
	ProfileLocked,
	InvalidCredentials,
	WeakPassword,
	RecoveryKeyRequired,
	RecoveryKeyInvalid,
	KeyStoreFailure,
	DeviceKeyMissing,
	DeviceKeyInvalid,
	Unauthenticated,
	PeerNotTrusted,
	PeerNotPending,
	PeerRevoked,
	PeerOffline,
	SasMismatch,
	NetworkUnavailable,
	FetchTimeout,
	FetchFailed,
	Canceled,
	ItemNotFound,
	RepresentationNotFound,
	BlobNotFound,
	BlobIncomplete,
	IngestLeaseInvalid,
	TaskNotFound,
	TaskStateConflict,
	TaskConflict,
	BackupInvalid,
	IdentityBundleInvalid,
	RestoreFailed,
	NotFound,
	NotReady,
	Busy,
	TooLarge,
	PolicyDenied,
	SoftLimitExceeded,
	ShuttingDown,
	CorruptData,
	Io,
	Internal,
	Unsupported,
	InvalidPairTicket,
	VersionIncompatible,
}

/// `cb_core::api::CoreError` 的跨语言投影（45 个变体，字段一一对应）。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum CoreError {
	#[error("invalid argument: {reason}")]
	InvalidArgument { reason: String },
	#[error("profile not found: {profile_id}")]
	ProfileNotFound { profile_id: String },
	#[error("profile already exists: {profile_id}")]
	ProfileAlreadyExists { profile_id: String },
	#[error("profile locked: {profile_id}")]
	ProfileLocked { profile_id: String },
	#[error("invalid credentials")]
	InvalidCredentials,
	#[error("weak password: {reason}")]
	WeakPassword { reason: String },
	#[error("recovery key required")]
	RecoveryKeyRequired,
	#[error("recovery key invalid")]
	RecoveryKeyInvalid,
	#[error("key store failure: {reason}")]
	KeyStoreFailure { reason: String },
	#[error("device key missing for profile {profile_id}")]
	DeviceKeyMissing { profile_id: String },
	#[error("device key invalid: {reason}")]
	DeviceKeyInvalid { reason: String },
	#[error("unauthenticated: {reason}")]
	Unauthenticated { reason: String },
	#[error("peer not trusted: {endpoint_id}")]
	PeerNotTrusted { endpoint_id: String },
	#[error("peer not pending: {endpoint_id}")]
	PeerNotPending { endpoint_id: String },
	#[error("peer revoked: {endpoint_id}")]
	PeerRevoked { endpoint_id: String },
	#[error("peer offline: {endpoint_id}")]
	PeerOffline { endpoint_id: String },
	#[error("SAS mismatch")]
	SasMismatch,
	#[error("network unavailable")]
	NetworkUnavailable,
	#[error("fetch timeout: {operation}")]
	FetchTimeout { operation: String },
	#[error("fetch failed: {reason}")]
	FetchFailed { reason: String },
	#[error("operation canceled")]
	Canceled,
	#[error("item not found: {item_id}")]
	ItemNotFound { item_id: String },
	#[error("representation not found: {item_id}#{rep_index}")]
	RepresentationNotFound { item_id: String, rep_index: u32 },
	#[error("blob not found: {blake3_hex}")]
	BlobNotFound { blake3_hex: String },
	#[error("blob incomplete: {blake3_hex}")]
	BlobIncomplete { blake3_hex: String },
	#[error("ingest lease invalid: {lease_id} ({reason})")]
	IngestLeaseInvalid { lease_id: u64, reason: String },
	#[error("transfer task not found: {task_id}")]
	TaskNotFound { task_id: String },
	#[error("transfer task state conflict on {task_id}: {reason}")]
	TaskStateConflict { task_id: String, reason: String },
	#[error("transfer task conflict on {task_id}: {reason}")]
	TaskConflict { task_id: String, reason: String },
	#[error("backup invalid: {reason}")]
	BackupInvalid { reason: String },
	#[error("identity bundle invalid: {reason}")]
	IdentityBundleInvalid { reason: String },
	#[error("restore failed (restart_required={restart_required}): {reason}")]
	RestoreFailed {
		reason: String,
		restart_required: bool,
	},
	#[error("not found: {reason}")]
	NotFound { reason: String },
	#[error("not ready: {reason}")]
	NotReady { reason: String },
	#[error("core busy: {reason}")]
	Busy { reason: String },
	#[error("too large: actual {actual_bytes} bytes exceeds limit {limit_bytes} bytes")]
	TooLarge { limit_bytes: u64, actual_bytes: u64 },
	#[error("policy denied: {reason}")]
	PolicyDenied { reason: String },
	#[error("soft limit exceeded: actual {actual_bytes} bytes exceeds limit {limit_bytes} bytes")]
	SoftLimitExceeded { limit_bytes: u64, actual_bytes: u64 },
	#[error("core is shutting down")]
	ShuttingDown,
	#[error("corrupt data: {reason}")]
	CorruptData { reason: String },
	#[error("io error: {reason}")]
	Io { reason: String },
	#[error("internal error: {reason}")]
	Internal { reason: String },
	#[error("unsupported: {reason}")]
	Unsupported { reason: String },
	#[error("invalid pair ticket: {reason}")]
	InvalidPairTicket { reason: String },
	#[error("incompatible protocol version: {reason}")]
	VersionIncompatible { reason: String },
}

/// 稳定错误码投影：`CoreError -> CoreErrorCode`（变体 1:1，无字符串解析）。
#[uniffi::export]
pub fn core_error_code(err: CoreError) -> CoreErrorCode {
	match err {
		CoreError::InvalidArgument { .. } => CoreErrorCode::InvalidArgument,
		CoreError::ProfileNotFound { .. } => CoreErrorCode::ProfileNotFound,
		CoreError::ProfileAlreadyExists { .. } => CoreErrorCode::ProfileAlreadyExists,
		CoreError::ProfileLocked { .. } => CoreErrorCode::ProfileLocked,
		CoreError::InvalidCredentials => CoreErrorCode::InvalidCredentials,
		CoreError::WeakPassword { .. } => CoreErrorCode::WeakPassword,
		CoreError::RecoveryKeyRequired => CoreErrorCode::RecoveryKeyRequired,
		CoreError::RecoveryKeyInvalid => CoreErrorCode::RecoveryKeyInvalid,
		CoreError::KeyStoreFailure { .. } => CoreErrorCode::KeyStoreFailure,
		CoreError::DeviceKeyMissing { .. } => CoreErrorCode::DeviceKeyMissing,
		CoreError::DeviceKeyInvalid { .. } => CoreErrorCode::DeviceKeyInvalid,
		CoreError::Unauthenticated { .. } => CoreErrorCode::Unauthenticated,
		CoreError::PeerNotTrusted { .. } => CoreErrorCode::PeerNotTrusted,
		CoreError::PeerNotPending { .. } => CoreErrorCode::PeerNotPending,
		CoreError::PeerRevoked { .. } => CoreErrorCode::PeerRevoked,
		CoreError::PeerOffline { .. } => CoreErrorCode::PeerOffline,
		CoreError::SasMismatch => CoreErrorCode::SasMismatch,
		CoreError::NetworkUnavailable => CoreErrorCode::NetworkUnavailable,
		CoreError::FetchTimeout { .. } => CoreErrorCode::FetchTimeout,
		CoreError::FetchFailed { .. } => CoreErrorCode::FetchFailed,
		CoreError::Canceled => CoreErrorCode::Canceled,
		CoreError::ItemNotFound { .. } => CoreErrorCode::ItemNotFound,
		CoreError::RepresentationNotFound { .. } => CoreErrorCode::RepresentationNotFound,
		CoreError::BlobNotFound { .. } => CoreErrorCode::BlobNotFound,
		CoreError::BlobIncomplete { .. } => CoreErrorCode::BlobIncomplete,
		CoreError::IngestLeaseInvalid { .. } => CoreErrorCode::IngestLeaseInvalid,
		CoreError::TaskNotFound { .. } => CoreErrorCode::TaskNotFound,
		CoreError::TaskStateConflict { .. } => CoreErrorCode::TaskStateConflict,
		CoreError::TaskConflict { .. } => CoreErrorCode::TaskConflict,
		CoreError::BackupInvalid { .. } => CoreErrorCode::BackupInvalid,
		CoreError::IdentityBundleInvalid { .. } => CoreErrorCode::IdentityBundleInvalid,
		CoreError::RestoreFailed { .. } => CoreErrorCode::RestoreFailed,
		CoreError::NotFound { .. } => CoreErrorCode::NotFound,
		CoreError::NotReady { .. } => CoreErrorCode::NotReady,
		CoreError::Busy { .. } => CoreErrorCode::Busy,
		CoreError::TooLarge { .. } => CoreErrorCode::TooLarge,
		CoreError::PolicyDenied { .. } => CoreErrorCode::PolicyDenied,
		CoreError::SoftLimitExceeded { .. } => CoreErrorCode::SoftLimitExceeded,
		CoreError::ShuttingDown => CoreErrorCode::ShuttingDown,
		CoreError::CorruptData { .. } => CoreErrorCode::CorruptData,
		CoreError::Io { .. } => CoreErrorCode::Io,
		CoreError::Internal { .. } => CoreErrorCode::Internal,
		CoreError::Unsupported { .. } => CoreErrorCode::Unsupported,
		CoreError::InvalidPairTicket { .. } => CoreErrorCode::InvalidPairTicket,
		CoreError::VersionIncompatible { .. } => CoreErrorCode::VersionIncompatible,
	}
}

impl From<ApiError> for CoreError {
	fn from(err: ApiError) -> Self {
		match err {
			ApiError::InvalidArgument { reason } => Self::InvalidArgument { reason },
			ApiError::ProfileNotFound { profile_id } => Self::ProfileNotFound { profile_id },
			ApiError::ProfileAlreadyExists { profile_id } => {
				Self::ProfileAlreadyExists { profile_id }
			}
			ApiError::ProfileLocked { profile_id } => Self::ProfileLocked { profile_id },
			ApiError::InvalidCredentials => Self::InvalidCredentials,
			ApiError::WeakPassword { reason } => Self::WeakPassword { reason },
			ApiError::RecoveryKeyRequired => Self::RecoveryKeyRequired,
			ApiError::RecoveryKeyInvalid => Self::RecoveryKeyInvalid,
			ApiError::KeyStoreFailure { reason } => Self::KeyStoreFailure { reason },
			ApiError::DeviceKeyMissing { profile_id } => Self::DeviceKeyMissing { profile_id },
			ApiError::DeviceKeyInvalid { reason } => Self::DeviceKeyInvalid { reason },
			ApiError::Unauthenticated { reason } => Self::Unauthenticated { reason },
			ApiError::PeerNotTrusted { endpoint_id } => Self::PeerNotTrusted { endpoint_id },
			ApiError::PeerNotPending { endpoint_id } => Self::PeerNotPending { endpoint_id },
			ApiError::PeerRevoked { endpoint_id } => Self::PeerRevoked { endpoint_id },
			ApiError::PeerOffline { endpoint_id } => Self::PeerOffline { endpoint_id },
			ApiError::SasMismatch => Self::SasMismatch,
			ApiError::NetworkUnavailable => Self::NetworkUnavailable,
			ApiError::FetchTimeout { operation } => Self::FetchTimeout { operation },
			ApiError::FetchFailed { reason } => Self::FetchFailed { reason },
			ApiError::Canceled => Self::Canceled,
			ApiError::ItemNotFound { item_id } => Self::ItemNotFound { item_id },
			ApiError::RepresentationNotFound { item_id, rep_index } => {
				Self::RepresentationNotFound { item_id, rep_index }
			}
			ApiError::BlobNotFound { blake3_hex } => Self::BlobNotFound { blake3_hex },
			ApiError::BlobIncomplete { blake3_hex } => Self::BlobIncomplete { blake3_hex },
			ApiError::IngestLeaseInvalid { lease_id, reason } => {
				Self::IngestLeaseInvalid { lease_id, reason }
			}
			ApiError::TaskNotFound { task_id } => Self::TaskNotFound { task_id },
			ApiError::TaskStateConflict { task_id, reason } => {
				Self::TaskStateConflict { task_id, reason }
			}
			ApiError::TaskConflict { task_id, reason } => Self::TaskConflict { task_id, reason },
			ApiError::BackupInvalid { reason } => Self::BackupInvalid { reason },
			ApiError::IdentityBundleInvalid { reason } => Self::IdentityBundleInvalid { reason },
			ApiError::RestoreFailed {
				reason,
				restart_required,
			} => Self::RestoreFailed {
				reason,
				restart_required,
			},
			ApiError::NotFound { reason } => Self::NotFound { reason },
			ApiError::NotReady { reason } => Self::NotReady { reason },
			ApiError::Busy { reason } => Self::Busy { reason },
			ApiError::TooLarge {
				limit_bytes,
				actual_bytes,
			} => Self::TooLarge {
				limit_bytes,
				actual_bytes,
			},
			ApiError::PolicyDenied { reason } => Self::PolicyDenied { reason },
			ApiError::SoftLimitExceeded {
				limit_bytes,
				actual_bytes,
			} => Self::SoftLimitExceeded {
				limit_bytes,
				actual_bytes,
			},
			ApiError::ShuttingDown => Self::ShuttingDown,
			ApiError::CorruptData { reason } => Self::CorruptData { reason },
			ApiError::Io { reason } => Self::Io { reason },
			ApiError::Internal { reason } => Self::Internal { reason },
			ApiError::Unsupported { reason } => Self::Unsupported { reason },
			ApiError::InvalidPairTicket { reason } => Self::InvalidPairTicket { reason },
			ApiError::VersionIncompatible { reason } => Self::VersionIncompatible { reason },
		}
	}
}

impl From<CoreError> for ApiError {
	fn from(err: CoreError) -> Self {
		match err {
			CoreError::InvalidArgument { reason } => Self::InvalidArgument { reason },
			CoreError::ProfileNotFound { profile_id } => Self::ProfileNotFound { profile_id },
			CoreError::ProfileAlreadyExists { profile_id } => {
				Self::ProfileAlreadyExists { profile_id }
			}
			CoreError::ProfileLocked { profile_id } => Self::ProfileLocked { profile_id },
			CoreError::InvalidCredentials => Self::InvalidCredentials,
			CoreError::WeakPassword { reason } => Self::WeakPassword { reason },
			CoreError::RecoveryKeyRequired => Self::RecoveryKeyRequired,
			CoreError::RecoveryKeyInvalid => Self::RecoveryKeyInvalid,
			CoreError::KeyStoreFailure { reason } => Self::KeyStoreFailure { reason },
			CoreError::DeviceKeyMissing { profile_id } => Self::DeviceKeyMissing { profile_id },
			CoreError::DeviceKeyInvalid { reason } => Self::DeviceKeyInvalid { reason },
			CoreError::Unauthenticated { reason } => Self::Unauthenticated { reason },
			CoreError::PeerNotTrusted { endpoint_id } => Self::PeerNotTrusted { endpoint_id },
			CoreError::PeerNotPending { endpoint_id } => Self::PeerNotPending { endpoint_id },
			CoreError::PeerRevoked { endpoint_id } => Self::PeerRevoked { endpoint_id },
			CoreError::PeerOffline { endpoint_id } => Self::PeerOffline { endpoint_id },
			CoreError::SasMismatch => Self::SasMismatch,
			CoreError::NetworkUnavailable => Self::NetworkUnavailable,
			CoreError::FetchTimeout { operation } => Self::FetchTimeout { operation },
			CoreError::FetchFailed { reason } => Self::FetchFailed { reason },
			CoreError::Canceled => Self::Canceled,
			CoreError::ItemNotFound { item_id } => Self::ItemNotFound { item_id },
			CoreError::RepresentationNotFound { item_id, rep_index } => {
				Self::RepresentationNotFound { item_id, rep_index }
			}
			CoreError::BlobNotFound { blake3_hex } => Self::BlobNotFound { blake3_hex },
			CoreError::BlobIncomplete { blake3_hex } => Self::BlobIncomplete { blake3_hex },
			CoreError::IngestLeaseInvalid { lease_id, reason } => {
				Self::IngestLeaseInvalid { lease_id, reason }
			}
			CoreError::TaskNotFound { task_id } => Self::TaskNotFound { task_id },
			CoreError::TaskStateConflict { task_id, reason } => {
				Self::TaskStateConflict { task_id, reason }
			}
			CoreError::TaskConflict { task_id, reason } => Self::TaskConflict { task_id, reason },
			CoreError::BackupInvalid { reason } => Self::BackupInvalid { reason },
			CoreError::IdentityBundleInvalid { reason } => Self::IdentityBundleInvalid { reason },
			CoreError::RestoreFailed {
				reason,
				restart_required,
			} => Self::RestoreFailed {
				reason,
				restart_required,
			},
			CoreError::NotFound { reason } => Self::NotFound { reason },
			CoreError::NotReady { reason } => Self::NotReady { reason },
			CoreError::Busy { reason } => Self::Busy { reason },
			CoreError::TooLarge {
				limit_bytes,
				actual_bytes,
			} => Self::TooLarge {
				limit_bytes,
				actual_bytes,
			},
			CoreError::PolicyDenied { reason } => Self::PolicyDenied { reason },
			CoreError::SoftLimitExceeded {
				limit_bytes,
				actual_bytes,
			} => Self::SoftLimitExceeded {
				limit_bytes,
				actual_bytes,
			},
			CoreError::ShuttingDown => Self::ShuttingDown,
			CoreError::CorruptData { reason } => Self::CorruptData { reason },
			CoreError::Io { reason } => Self::Io { reason },
			CoreError::Internal { reason } => Self::Internal { reason },
			CoreError::Unsupported { reason } => Self::Unsupported { reason },
			CoreError::InvalidPairTicket { reason } => Self::InvalidPairTicket { reason },
			CoreError::VersionIncompatible { reason } => Self::VersionIncompatible { reason },
		}
	}
}

impl From<ApiErrorCode> for CoreErrorCode {
	fn from(code: ApiErrorCode) -> Self {
		match code {
			ApiErrorCode::InvalidArgument => Self::InvalidArgument,
			ApiErrorCode::ProfileNotFound => Self::ProfileNotFound,
			ApiErrorCode::ProfileAlreadyExists => Self::ProfileAlreadyExists,
			ApiErrorCode::ProfileLocked => Self::ProfileLocked,
			ApiErrorCode::InvalidCredentials => Self::InvalidCredentials,
			ApiErrorCode::WeakPassword => Self::WeakPassword,
			ApiErrorCode::RecoveryKeyRequired => Self::RecoveryKeyRequired,
			ApiErrorCode::RecoveryKeyInvalid => Self::RecoveryKeyInvalid,
			ApiErrorCode::KeyStoreFailure => Self::KeyStoreFailure,
			ApiErrorCode::DeviceKeyMissing => Self::DeviceKeyMissing,
			ApiErrorCode::DeviceKeyInvalid => Self::DeviceKeyInvalid,
			ApiErrorCode::Unauthenticated => Self::Unauthenticated,
			ApiErrorCode::PeerNotTrusted => Self::PeerNotTrusted,
			ApiErrorCode::PeerNotPending => Self::PeerNotPending,
			ApiErrorCode::PeerRevoked => Self::PeerRevoked,
			ApiErrorCode::PeerOffline => Self::PeerOffline,
			ApiErrorCode::SasMismatch => Self::SasMismatch,
			ApiErrorCode::NetworkUnavailable => Self::NetworkUnavailable,
			ApiErrorCode::FetchTimeout => Self::FetchTimeout,
			ApiErrorCode::FetchFailed => Self::FetchFailed,
			ApiErrorCode::Canceled => Self::Canceled,
			ApiErrorCode::ItemNotFound => Self::ItemNotFound,
			ApiErrorCode::RepresentationNotFound => Self::RepresentationNotFound,
			ApiErrorCode::BlobNotFound => Self::BlobNotFound,
			ApiErrorCode::BlobIncomplete => Self::BlobIncomplete,
			ApiErrorCode::IngestLeaseInvalid => Self::IngestLeaseInvalid,
			ApiErrorCode::TaskNotFound => Self::TaskNotFound,
			ApiErrorCode::TaskStateConflict => Self::TaskStateConflict,
			ApiErrorCode::TaskConflict => Self::TaskConflict,
			ApiErrorCode::BackupInvalid => Self::BackupInvalid,
			ApiErrorCode::IdentityBundleInvalid => Self::IdentityBundleInvalid,
			ApiErrorCode::RestoreFailed => Self::RestoreFailed,
			ApiErrorCode::NotFound => Self::NotFound,
			ApiErrorCode::NotReady => Self::NotReady,
			ApiErrorCode::Busy => Self::Busy,
			ApiErrorCode::TooLarge => Self::TooLarge,
			ApiErrorCode::PolicyDenied => Self::PolicyDenied,
			ApiErrorCode::SoftLimitExceeded => Self::SoftLimitExceeded,
			ApiErrorCode::ShuttingDown => Self::ShuttingDown,
			ApiErrorCode::CorruptData => Self::CorruptData,
			ApiErrorCode::Io => Self::Io,
			ApiErrorCode::Internal => Self::Internal,
			ApiErrorCode::Unsupported => Self::Unsupported,
			ApiErrorCode::InvalidPairTicket => Self::InvalidPairTicket,
			ApiErrorCode::VersionIncompatible => Self::VersionIncompatible,
		}
	}
}

/// `CoreError` → C 数据面状态码投影（供 `data_plane.rs` 复用）。
pub(crate) fn data_plane_status_from_api_error(error: &ApiError) -> i32 {
	use crate::data_plane::*;
	match error.code() {
		ApiErrorCode::InvalidArgument
		| ApiErrorCode::ProfileAlreadyExists
		| ApiErrorCode::InvalidCredentials
		| ApiErrorCode::WeakPassword
		| ApiErrorCode::RecoveryKeyRequired
		| ApiErrorCode::RecoveryKeyInvalid
		| ApiErrorCode::DeviceKeyInvalid
		| ApiErrorCode::DeviceKeyMissing
		| ApiErrorCode::Unauthenticated
		| ApiErrorCode::PeerNotTrusted
		| ApiErrorCode::PeerNotPending
		| ApiErrorCode::PeerRevoked
		| ApiErrorCode::SasMismatch
		| ApiErrorCode::PolicyDenied
		| ApiErrorCode::InvalidPairTicket
		| ApiErrorCode::BackupInvalid
		| ApiErrorCode::IdentityBundleInvalid => CB_DATA_E_INVALID_ARGUMENT,
		ApiErrorCode::NotFound
		| ApiErrorCode::ProfileNotFound
		| ApiErrorCode::ItemNotFound
		| ApiErrorCode::RepresentationNotFound
		| ApiErrorCode::BlobNotFound
		| ApiErrorCode::TaskNotFound => CB_DATA_E_NOT_FOUND,
		ApiErrorCode::ProfileLocked
		| ApiErrorCode::Busy
		| ApiErrorCode::TaskStateConflict
		| ApiErrorCode::TaskConflict => CB_DATA_E_BUSY,
		ApiErrorCode::KeyStoreFailure
		| ApiErrorCode::Io
		| ApiErrorCode::FetchTimeout
		| ApiErrorCode::FetchFailed
		| ApiErrorCode::Canceled => CB_DATA_E_IO,
		ApiErrorCode::IngestLeaseInvalid => CB_DATA_E_INVALID_LEASE,
		ApiErrorCode::NotReady
		| ApiErrorCode::BlobIncomplete
		| ApiErrorCode::PeerOffline
		| ApiErrorCode::NetworkUnavailable => CB_DATA_E_NOT_READY,
		ApiErrorCode::TooLarge | ApiErrorCode::SoftLimitExceeded => CB_DATA_E_TOO_LARGE,
		ApiErrorCode::ShuttingDown => CB_DATA_E_SHUTDOWN,
		ApiErrorCode::CorruptData | ApiErrorCode::Internal | ApiErrorCode::RestoreFailed => {
			CB_DATA_E_INTERNAL
		}
		ApiErrorCode::Unsupported | ApiErrorCode::VersionIncompatible => CB_DATA_E_UNSUPPORTED,
	}
}
