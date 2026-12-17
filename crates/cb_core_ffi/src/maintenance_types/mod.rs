//! 数据备份/恢复与加密 `CBID` 身份迁移包 UniFFI 控制面 DTO（Core 文档 §4.5.4 / §4.5.8）。
//!
//! 每个类型与 `cb_core::api` 的同名类型字段一一对应；本模块只做映射，不复制
//! 任何判定逻辑。控制面 DTO 只承载文本与数值，严禁出现原始字节数组或 Base64 正文。

use cb_core::api::{
	BackupReceipt as CoreBackupReceipt, ExportBackupRequest as CoreExportBackupRequest,
	ExportIdentityRequest as CoreExportIdentityRequest,
	IdentityBundleReceipt as CoreIdentityBundleReceipt,
	ImportIdentityRequest as CoreImportIdentityRequest,
	MaintenanceReceipt as CoreMaintenanceReceipt, RestoreBackupRequest as CoreRestoreBackupRequest,
};

macro_rules! mirror_record {
	($core:ty => $ffi:ty { $($field:ident),+ $(,)? }) => {
		impl From<$core> for $ffi {
			fn from(value: $core) -> Self {
				Self { $($field: value.$field,)+ }
			}
		}
		impl From<$ffi> for $core {
			fn from(value: $ffi) -> Self {
				Self { $($field: value.$field,)+ }
			}
		}
	};
}

/// 导出在线数据备份请求。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ExportBackupRequest {
	pub destination_dir: String,
	pub include_blobs: bool,
	pub passphrase: Option<String>,
}

/// 数据备份导出回执。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct BackupReceipt {
	pub destination_dir: String,
	pub files_written: u32,
	pub bytes_written: u64,
	pub blobs_included: u32,
	pub created_ms: i64,
	pub manifest_blake3_hex: String,
}

/// 数据备份恢复请求。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RestoreBackupRequest {
	pub source_dir: String,
	pub passphrase: Option<String>,
}

/// 维护替换（数据恢复 / 身份包导入）回执。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MaintenanceReceipt {
	pub profile_id: String,
	pub restart_required: bool,
	pub message: Option<String>,
}

/// 导出加密 `CBID` 身份迁移包请求。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ExportIdentityRequest {
	pub destination_file: String,
	pub passphrase: String,
}

/// 身份迁移包导出回执。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct IdentityBundleReceipt {
	pub destination_file: String,
	pub bytes_written: u64,
	pub blobs_included: u32,
	pub created_ms: i64,
	pub manifest_blake3_hex: String,
}

/// 导入加密 `CBID` 身份迁移包请求。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ImportIdentityRequest {
	pub source_file: String,
	pub passphrase: String,
}

mirror_record!(CoreExportBackupRequest => ExportBackupRequest {
	destination_dir,
	include_blobs,
	passphrase,
});

mirror_record!(CoreBackupReceipt => BackupReceipt {
	destination_dir,
	files_written,
	bytes_written,
	blobs_included,
	created_ms,
	manifest_blake3_hex,
});

mirror_record!(CoreRestoreBackupRequest => RestoreBackupRequest {
	source_dir,
	passphrase,
});

mirror_record!(CoreMaintenanceReceipt => MaintenanceReceipt {
	profile_id,
	restart_required,
	message,
});

mirror_record!(CoreExportIdentityRequest => ExportIdentityRequest {
	destination_file,
	passphrase,
});

mirror_record!(CoreIdentityBundleReceipt => IdentityBundleReceipt {
	destination_file,
	bytes_written,
	blobs_included,
	created_ms,
	manifest_blake3_hex,
});

mirror_record!(CoreImportIdentityRequest => ImportIdentityRequest {
	source_file,
	passphrase,
});
