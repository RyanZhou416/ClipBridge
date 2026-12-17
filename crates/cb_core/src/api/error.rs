use std::io;

/// Stable cross-language error code, mapped 1:1 from [`CoreError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

#[derive(Debug, Clone, thiserror::Error)]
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
	#[error("busy: {reason}")]
	Busy { reason: String },
	#[error("too large: limit {limit_bytes} bytes, actual {actual_bytes} bytes")]
	TooLarge { limit_bytes: u64, actual_bytes: u64 },
	#[error("policy denied: {reason}")]
	PolicyDenied { reason: String },
	#[error("soft limit exceeded: limit {limit_bytes} bytes, actual {actual_bytes} bytes")]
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
	#[error("incompatible version: {reason}")]
	VersionIncompatible { reason: String },
}

impl CoreError {
	pub fn code(&self) -> CoreErrorCode {
		match self {
			Self::InvalidArgument { .. } => CoreErrorCode::InvalidArgument,
			Self::ProfileNotFound { .. } => CoreErrorCode::ProfileNotFound,
			Self::ProfileAlreadyExists { .. } => CoreErrorCode::ProfileAlreadyExists,
			Self::ProfileLocked { .. } => CoreErrorCode::ProfileLocked,
			Self::InvalidCredentials => CoreErrorCode::InvalidCredentials,
			Self::WeakPassword { .. } => CoreErrorCode::WeakPassword,
			Self::RecoveryKeyRequired => CoreErrorCode::RecoveryKeyRequired,
			Self::RecoveryKeyInvalid => CoreErrorCode::RecoveryKeyInvalid,
			Self::KeyStoreFailure { .. } => CoreErrorCode::KeyStoreFailure,
			Self::DeviceKeyMissing { .. } => CoreErrorCode::DeviceKeyMissing,
			Self::DeviceKeyInvalid { .. } => CoreErrorCode::DeviceKeyInvalid,
			Self::Unauthenticated { .. } => CoreErrorCode::Unauthenticated,
			Self::PeerNotTrusted { .. } => CoreErrorCode::PeerNotTrusted,
			Self::PeerNotPending { .. } => CoreErrorCode::PeerNotPending,
			Self::PeerRevoked { .. } => CoreErrorCode::PeerRevoked,
			Self::PeerOffline { .. } => CoreErrorCode::PeerOffline,
			Self::SasMismatch => CoreErrorCode::SasMismatch,
			Self::NetworkUnavailable => CoreErrorCode::NetworkUnavailable,
			Self::FetchTimeout { .. } => CoreErrorCode::FetchTimeout,
			Self::FetchFailed { .. } => CoreErrorCode::FetchFailed,
			Self::Canceled => CoreErrorCode::Canceled,
			Self::ItemNotFound { .. } => CoreErrorCode::ItemNotFound,
			Self::RepresentationNotFound { .. } => CoreErrorCode::RepresentationNotFound,
			Self::BlobNotFound { .. } => CoreErrorCode::BlobNotFound,
			Self::BlobIncomplete { .. } => CoreErrorCode::BlobIncomplete,
			Self::IngestLeaseInvalid { .. } => CoreErrorCode::IngestLeaseInvalid,
			Self::TaskNotFound { .. } => CoreErrorCode::TaskNotFound,
			Self::TaskStateConflict { .. } => CoreErrorCode::TaskStateConflict,
			Self::TaskConflict { .. } => CoreErrorCode::TaskConflict,
			Self::BackupInvalid { .. } => CoreErrorCode::BackupInvalid,
			Self::IdentityBundleInvalid { .. } => CoreErrorCode::IdentityBundleInvalid,
			Self::RestoreFailed { .. } => CoreErrorCode::RestoreFailed,
			Self::NotFound { .. } => CoreErrorCode::NotFound,
			Self::NotReady { .. } => CoreErrorCode::NotReady,
			Self::Busy { .. } => CoreErrorCode::Busy,
			Self::TooLarge { .. } => CoreErrorCode::TooLarge,
			Self::PolicyDenied { .. } => CoreErrorCode::PolicyDenied,
			Self::SoftLimitExceeded { .. } => CoreErrorCode::SoftLimitExceeded,
			Self::ShuttingDown => CoreErrorCode::ShuttingDown,
			Self::CorruptData { .. } => CoreErrorCode::CorruptData,
			Self::Io { .. } => CoreErrorCode::Io,
			Self::Internal { .. } => CoreErrorCode::Internal,
			Self::Unsupported { .. } => CoreErrorCode::Unsupported,
			Self::InvalidPairTicket { .. } => CoreErrorCode::InvalidPairTicket,
			Self::VersionIncompatible { .. } => CoreErrorCode::VersionIncompatible,
		}
	}

	pub(crate) fn io(context: impl AsRef<str>, error: io::Error) -> Self {
		Self::Io {
			reason: format!("{}: {error}", context.as_ref()),
		}
	}
}
