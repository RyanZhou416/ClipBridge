//! Data backup and encrypted identity bundle DTOs (§4.5.4 / §4.9).

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportBackupRequest {
	pub destination_dir: String,
	pub include_blobs: bool,
	pub passphrase: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupReceipt {
	pub destination_dir: String,
	pub files_written: u32,
	pub bytes_written: u64,
	pub blobs_included: u32,
	pub created_ms: i64,
	pub manifest_blake3_hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreBackupRequest {
	pub source_dir: String,
	pub passphrase: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceReceipt {
	pub profile_id: String,
	pub restart_required: bool,
	pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportIdentityRequest {
	pub destination_file: String,
	pub passphrase: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityBundleReceipt {
	pub destination_file: String,
	pub bytes_written: u64,
	pub blobs_included: u32,
	pub created_ms: i64,
	pub manifest_blake3_hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportIdentityRequest {
	pub source_file: String,
	pub passphrase: String,
}
