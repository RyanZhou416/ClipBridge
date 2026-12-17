//! Online data backup/restore and encrypted `CBID` identity bundle migration (§4.5.8).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::api::error::CoreError;

pub mod backup;
pub mod crypto;
pub mod identity_bundle;
pub mod ustar;

pub use self::backup::{
	export_data_backup, swap_profile_data, validate_backup_for_restore, ValidatedBackup,
};
pub use self::crypto::{
	decrypt_backup_bytes, derive_passphrase_key, encrypt_backup_bytes, read_cbid_container,
	write_cbid_container, KDF_MEM_KIB, KDF_PARALLELISM, KDF_TIME,
};
pub use self::identity_bundle::{
	export_identity_bundle, validate_identity_bundle, ValidatedIdentityBundle,
};
pub use self::ustar::{read_ustar_strict, write_ustar, TarEntry};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StateDbMeta {
	pub size_bytes: u64,
	pub blake3_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ManifestFileEntry {
	pub path: String,
	pub size_bytes: u64,
	pub blake3_hex: String,
}

pub(crate) struct TempDirGuard {
	path: PathBuf,
	armed: bool,
}

impl TempDirGuard {
	pub(crate) fn new(path: PathBuf) -> Self {
		Self { path, armed: true }
	}

	pub(crate) fn disarm(&mut self) {
		self.armed = false;
	}
}

impl Drop for TempDirGuard {
	fn drop(&mut self) {
		if self.armed {
			let _ = fs::remove_dir_all(&self.path);
		}
	}
}

pub(crate) fn io_err(action: &str, path: &Path, error: io::Error) -> CoreError {
	CoreError::io(format!("{action} {}", path.display()), error)
}
