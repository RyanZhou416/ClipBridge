//! Online data backup export, pre-shutdown validation, and atomic profile data swap (§4.5.8).

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::api::error::CoreError;
use crate::api::maintenance::types::{BackupReceipt, ExportBackupRequest};
use crate::domain::maintenance::crypto::{
	decrypt_backup_bytes, derive_passphrase_key, encrypt_backup_bytes, KDF_MEM_KIB,
	KDF_PARALLELISM, KDF_TIME,
};
use crate::domain::maintenance::identity_bundle::{
	collect_snapshot_blobs, validate_blob_or_outboard_rel_path, verify_staged_state_db,
};
use crate::domain::maintenance::{io_err, ManifestFileEntry, StateDbMeta, TempDirGuard};
use crate::identity::account::AccountRootKey;
use crate::store::db::StateDb;
use crate::store::schema::STATE_DB_USER_VERSION;
use crate::util::hash::{blake3_hash, bytes_to_hex, hex_to_fixed, Blake3Hasher};
use crate::util::id::new_uuid_v7;
use crate::util::path::{validate_abs_dir, validate_rel_name};
use crate::util::rng;
use crate::util::time::now_ms;

const BACKUP_FORMAT: &str = "cb-backup";
const BACKUP_VERSION: u32 = 1;
const KDF_ALG_LABEL: &str = "argon2id-v0x13";
const STREAM_BUF_BYTES: usize = 64 * 1024;

/// Verified and decrypted backup staged in an isolated directory ready for
/// [`swap_profile_data`]. Automatically removes the staging directory on drop.
#[derive(Debug)]
pub struct ValidatedBackup {
	pub staging_dir: PathBuf,
	pub blobs_included: u32,
}

impl ValidatedBackup {
	pub fn staged_db_path(&self) -> PathBuf {
		self.staging_dir.join("state.db")
	}

	pub fn staged_blobs_dir(&self) -> Option<PathBuf> {
		let dir = self.staging_dir.join("blobs");
		dir.is_dir().then_some(dir)
	}

	pub fn staged_outboard_dir(&self) -> Option<PathBuf> {
		let dir = self.staging_dir.join("outboard");
		dir.is_dir().then_some(dir)
	}
}

impl Drop for ValidatedBackup {
	fn drop(&mut self) {
		let _ = fs::remove_dir_all(&self.staging_dir);
	}
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupKdfMeta {
	alg: String,
	m_kib: u32,
	t: u32,
	p: u32,
	salt_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupManifest {
	format: String,
	version: u32,
	created_ms: i64,
	profile_id: String,
	account_uid: String,
	schema_version: u32,
	include_blobs: bool,
	encrypted: bool,
	#[serde(skip_serializing_if = "Option::is_none")]
	kdf: Option<BackupKdfMeta>,
	state_db: StateDbMeta,
	files: Vec<ManifestFileEntry>,
}

/// Export an online consistent backup of `state.db` and optionally referenced
/// blobs/outboard into an empty or non-existent `req.destination_dir`.
pub fn export_data_backup(
	state_db: &StateDb,
	profile_dir: &Path,
	profile_id: &str,
	canonical_account_uid: &str,
	req: &ExportBackupRequest,
) -> Result<BackupReceipt, CoreError> {
	let dest_dir = validate_abs_dir(&req.destination_dir)
		.map_err(|reason| CoreError::InvalidArgument { reason })?;
	let dest_parent = dest_dir
		.parent()
		.ok_or_else(|| CoreError::InvalidArgument {
			reason: "backup destination directory has no parent".to_owned(),
		})?;
	let dest_existed_empty = check_empty_or_absent_dir(&dest_dir)?;
	let (enc_key, kdf_meta) = derive_optional_backup_key(req.passphrase.as_deref())?;
	let key_ref = enc_key.as_deref();

	fs::create_dir_all(dest_parent).map_err(|e| io_err("create backup parent", dest_parent, e))?;
	let work_dir = dest_parent.join(format!(".cb-backup-tmp-{}", new_uuid_v7()));
	fs::create_dir_all(&work_dir).map_err(|e| io_err("create temp backup dir", &work_dir, e))?;
	let mut work_guard = TempDirGuard::new(work_dir.clone());

	let snap_db = work_dir.join(".snap-state.db");
	state_db.backup_to_file(&snap_db)?;
	let referenced = if req.include_blobs {
		collect_snapshot_blobs(&snap_db)?
	} else {
		Vec::new()
	};
	let (db_plain, db_size, db_blake3_hex) = read_and_hash_file(&snap_db)?;
	let _ = fs::remove_file(&snap_db);

	let (mut files_written, mut bytes_written, mut blobs_included) = (0u32, 0u64, 0u32);
	write_payload(
		&work_dir,
		"state.db",
		key_ref,
		db_plain,
		&mut files_written,
		&mut bytes_written,
	)?;

	let mut manifest_files = Vec::new();
	for (hash, expected_size) in &referenced {
		let src_blob = profile_dir.join("blobs").join(&hash[..2]).join(hash);
		if !regular_file_exists(&src_blob)? {
			continue;
		}
		let (plain, size, hex) = read_and_hash_file(&src_blob)?;
		if hex != *hash || size != *expected_size {
			return Err(CoreError::CorruptData {
				reason: format!("blob {hash} failed integrity check during backup"),
			});
		}
		let rel = format!("blobs/{}/{hash}", &hash[..2]);
		write_payload(
			&work_dir,
			&rel,
			key_ref,
			plain,
			&mut files_written,
			&mut bytes_written,
		)?;
		blobs_included = blobs_included.saturating_add(1);
		manifest_files.push(ManifestFileEntry {
			path: rel,
			size_bytes: size,
			blake3_hex: hex,
		});

		let src_obao = profile_dir
			.join("outboard")
			.join(&hash[..2])
			.join(format!("{hash}.obao"));
		if regular_file_exists(&src_obao)? {
			let (plain, size, hex) = read_and_hash_file(&src_obao)?;
			let rel = format!("outboard/{}/{hash}.obao", &hash[..2]);
			write_payload(
				&work_dir,
				&rel,
				key_ref,
				plain,
				&mut files_written,
				&mut bytes_written,
			)?;
			manifest_files.push(ManifestFileEntry {
				path: rel,
				size_bytes: size,
				blake3_hex: hex,
			});
		}
	}

	let created_ms = now_ms();
	let manifest = BackupManifest {
		format: BACKUP_FORMAT.to_owned(),
		version: BACKUP_VERSION,
		created_ms,
		profile_id: profile_id.to_owned(),
		account_uid: canonical_account_uid.to_owned(),
		schema_version: STATE_DB_USER_VERSION as u32,
		include_blobs: req.include_blobs,
		encrypted: enc_key.is_some(),
		kdf: kdf_meta,
		state_db: StateDbMeta {
			size_bytes: db_size,
			blake3_hex: db_blake3_hex,
		},
		files: manifest_files,
	};
	let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| CoreError::Internal {
		reason: format!("serialize backup manifest: {e}"),
	})?;
	let manifest_blake3_hex = blake3_hash(&manifest_bytes).to_hex();
	write_file_synced(&work_dir.join("manifest.json"), &manifest_bytes)?;
	files_written = files_written.saturating_add(1);
	bytes_written = bytes_written.saturating_add(manifest_bytes.len() as u64);

	publish_backup_dir(&work_dir, &dest_dir, dest_existed_empty)?;
	work_guard.disarm();
	Ok(BackupReceipt {
		destination_dir: req.destination_dir.clone(),
		files_written,
		bytes_written,
		blobs_included,
		created_ms,
		manifest_blake3_hex,
	})
}

/// Fully validate and stage a backup directory before stopping the active profile.
/// Any failure returns [`CoreError::BackupInvalid`] without touching live data.
pub fn validate_backup_for_restore(
	source_dir: &Path,
	passphrase: Option<&str>,
	expected_account_uid: &str,
	ark: &AccountRootKey,
	work_parent: &Path,
) -> Result<ValidatedBackup, CoreError> {
	let src_meta = fs::symlink_metadata(source_dir)
		.map_err(|_| backup_invalid("backup directory does not exist"))?;
	if src_meta.file_type().is_symlink() || !src_meta.is_dir() {
		return Err(backup_invalid("backup source must be a real directory"));
	}

	let manifest_raw = read_regular_file_checked(&source_dir.join("manifest.json"))?;
	let manifest: BackupManifest = serde_json::from_slice(&manifest_raw)
		.map_err(|_| backup_invalid("backup manifest.json is invalid JSON"))?;
	if manifest.format != BACKUP_FORMAT
		|| manifest.version != BACKUP_VERSION
		|| manifest.schema_version != STATE_DB_USER_VERSION as u32
		|| manifest.account_uid != expected_account_uid
		|| (!manifest.include_blobs && !manifest.files.is_empty())
	{
		return Err(backup_invalid(
			"backup manifest metadata does not match profile",
		));
	}

	let dec_key = resolve_restore_key(&manifest, passphrase)?;
	let key_ref = dec_key.as_deref();

	fs::create_dir_all(work_parent).map_err(|e| io_err("create staging parent", work_parent, e))?;
	let staging_dir = work_parent.join(format!("restore-staging-{}", new_uuid_v7()));
	fs::create_dir_all(&staging_dir).map_err(|e| io_err("create staging dir", &staging_dir, e))?;
	let mut staging_guard = TempDirGuard::new(staging_dir.clone());

	let db_raw = read_regular_file_checked(&source_dir.join("state.db"))?;
	let db_plain = decrypt_opt(key_ref, "state.db", db_raw)?;
	if db_plain.len() as u64 != manifest.state_db.size_bytes
		|| blake3_hash(&db_plain).to_hex() != manifest.state_db.blake3_hex
	{
		return Err(backup_invalid("backup state.db size or BLAKE3 mismatch"));
	}
	let staged_db = staging_dir.join("state.db");
	write_file_synced(&staged_db, &db_plain)?;

	let mut seen = HashSet::with_capacity(manifest.files.len());
	let mut blobs_included = 0u32;
	for entry in &manifest.files {
		if !seen.insert(entry.path.clone()) {
			return Err(backup_invalid("backup manifest has duplicate file paths"));
		}
		let is_blob =
			validate_blob_or_outboard_rel_path(&entry.path, "").map_err(|r| backup_invalid(&r))?;
		let safe_rel = validate_rel_name(&entry.path).map_err(|r| backup_invalid(&r))?;
		let raw = read_regular_file_checked(&source_dir.join(&safe_rel))?;
		let plain = decrypt_opt(key_ref, &entry.path, raw)?;
		if plain.len() as u64 != entry.size_bytes
			|| blake3_hash(&plain).to_hex() != entry.blake3_hex
		{
			return Err(backup_invalid("backup file size or BLAKE3 mismatch"));
		}
		write_file_synced(&staging_dir.join(&safe_rel), &plain)?;
		if is_blob {
			blobs_included = blobs_included.saturating_add(1);
		}
	}

	verify_staged_state_db(&staged_db, expected_account_uid, ark, backup_invalid)?;
	staging_guard.disarm();
	Ok(ValidatedBackup {
		staging_dir,
		blobs_included,
	})
}

/// Replace `state.db`, `blobs/`, and `outboard/` in `profile_dir` after
/// `state_db.shutdown()` while `.profile.lock` is held. Rolls back `.restore-old-*`
/// on any mid-swap error.
pub fn swap_profile_data(
	profile_dir: &Path,
	staged_db: &Path,
	staged_blobs: Option<&Path>,
	staged_outboard: Option<&Path>,
) -> Result<(), CoreError> {
	if !staged_db.is_file() {
		return Err(restore_failed("staged state.db does not exist"));
	}
	let old_dir = profile_dir.join(format!(".restore-old-{}", new_uuid_v7()));
	fs::create_dir_all(&old_dir)
		.map_err(|e| restore_failed(&format!("create rollback dir: {e}")))?;

	let mut moved_old: Vec<(&str, PathBuf)> = Vec::new();
	let mut installed: Vec<PathBuf> = Vec::new();
	let outcome = (|| -> Result<(), String> {
		for name in [
			"state.db",
			"state.db-wal",
			"state.db-shm",
			"blobs",
			"outboard",
		] {
			let src = profile_dir.join(name);
			if fs::symlink_metadata(&src).is_ok() {
				let dst = old_dir.join(name);
				fs::rename(&src, &dst).map_err(|e| format!("move {name} aside: {e}"))?;
				moved_old.push((name, dst));
			}
		}
		let live_db = profile_dir.join("state.db");
		install_staged_file(staged_db, &live_db, profile_dir)?;
		installed.push(live_db);

		for (src_opt, name) in [(staged_blobs, "blobs"), (staged_outboard, "outboard")] {
			let dst = profile_dir.join(name);
			install_staged_dir(src_opt, &dst, profile_dir)?;
			installed.push(dst);
		}
		Ok(())
	})();

	if let Err(reason) = outcome {
		for path in installed.into_iter().rev() {
			let _ = if path.is_dir() {
				fs::remove_dir_all(&path)
			} else {
				fs::remove_file(&path)
			};
		}
		for (name, saved) in moved_old.into_iter().rev() {
			let _ = fs::rename(&saved, profile_dir.join(name));
		}
		let _ = fs::remove_dir(&old_dir);
		return Err(restore_failed(&reason));
	}
	let _ = fs::remove_dir_all(&old_dir);
	Ok(())
}

pub(crate) fn read_and_hash_file(path: &Path) -> Result<(Vec<u8>, u64, String), CoreError> {
	let meta = fs::symlink_metadata(path).map_err(|e| io_err("stat", path, e))?;
	if meta.file_type().is_symlink() || !meta.is_file() {
		return Err(CoreError::InvalidArgument {
			reason: format!("expected regular file at {}", path.display()),
		});
	}
	let mut file = File::open(path).map_err(|e| io_err("open", path, e))?;
	let mut data = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
	let mut hasher = Blake3Hasher::new();
	let mut buf = [0u8; STREAM_BUF_BYTES];
	let mut size = 0u64;
	loop {
		let read = file.read(&mut buf).map_err(|e| io_err("read", path, e))?;
		if read == 0 {
			break;
		}
		hasher.update(&buf[..read]);
		data.extend_from_slice(&buf[..read]);
		size = size.saturating_add(read as u64);
	}
	Ok((data, size, hasher.finalize().to_hex()))
}

pub(crate) fn write_file_synced(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
	if let Some(parent) = path.parent() {
		fs::create_dir_all(parent).map_err(|e| io_err("create dir", parent, e))?;
	}
	let mut file = OpenOptions::new()
		.write(true)
		.create_new(true)
		.open(path)
		.map_err(|e| io_err("create", path, e))?;
	file.write_all(bytes)
		.map_err(|e| io_err("write", path, e))?;
	file.sync_all().map_err(|e| io_err("sync", path, e))
}

pub(crate) fn regular_file_exists(path: &Path) -> Result<bool, CoreError> {
	match fs::symlink_metadata(path) {
		Ok(meta) if !meta.file_type().is_symlink() && meta.is_file() => Ok(true),
		Ok(_) => Err(CoreError::CorruptData {
			reason: format!("expected regular file at {}", path.display()),
		}),
		Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
		Err(e) => Err(io_err("stat", path, e)),
	}
}

fn write_payload(
	work_dir: &Path,
	rel_path: &str,
	key: Option<&[u8; 32]>,
	plain: Vec<u8>,
	files: &mut u32,
	bytes: &mut u64,
) -> Result<(), CoreError> {
	let out = match key {
		Some(k) => encrypt_backup_bytes(k, rel_path, &plain)?,
		None => plain,
	};
	write_file_synced(&work_dir.join(rel_path), &out)?;
	*files = files.saturating_add(1);
	*bytes = bytes.saturating_add(out.len() as u64);
	Ok(())
}

fn decrypt_opt(key: Option<&[u8; 32]>, rel: &str, raw: Vec<u8>) -> Result<Vec<u8>, CoreError> {
	match key {
		Some(k) => decrypt_backup_bytes(k, rel, &raw),
		None => Ok(raw),
	}
}

type OptionalBackupKey = (Option<Zeroizing<[u8; 32]>>, Option<BackupKdfMeta>);

fn derive_optional_backup_key(passphrase: Option<&str>) -> Result<OptionalBackupKey, CoreError> {
	let Some(raw) = passphrase else {
		return Ok((None, None));
	};
	let mut salt = [0u8; 32];
	rng::fill_bytes(&mut salt);
	let key = derive_passphrase_key(raw, &salt, false)?;
	let kdf = BackupKdfMeta {
		alg: KDF_ALG_LABEL.to_owned(),
		m_kib: KDF_MEM_KIB,
		t: KDF_TIME,
		p: KDF_PARALLELISM,
		salt_hex: bytes_to_hex(&salt),
	};
	Ok((Some(key), Some(kdf)))
}

fn resolve_restore_key(
	manifest: &BackupManifest,
	passphrase: Option<&str>,
) -> Result<Option<Zeroizing<[u8; 32]>>, CoreError> {
	if !manifest.encrypted {
		return if manifest.kdf.is_some() {
			Err(backup_invalid(
				"plaintext backup must not contain kdf metadata",
			))
		} else {
			Ok(None)
		};
	}
	let raw =
		passphrase.ok_or_else(|| backup_invalid("passphrase required for encrypted backup"))?;
	let kdf = manifest
		.kdf
		.as_ref()
		.ok_or_else(|| backup_invalid("missing kdf metadata"))?;
	if kdf.alg != KDF_ALG_LABEL
		|| kdf.m_kib != KDF_MEM_KIB
		|| kdf.t != KDF_TIME
		|| kdf.p != KDF_PARALLELISM
	{
		return Err(backup_invalid("unsupported backup kdf parameters"));
	}
	let salt = hex_to_fixed::<32>(&kdf.salt_hex)
		.map_err(|_| backup_invalid("backup kdf salt_hex is invalid"))?;
	let key = derive_passphrase_key(raw, &salt, false)
		.map_err(|_| backup_invalid("backup passphrase is invalid"))?;
	Ok(Some(key))
}

fn check_empty_or_absent_dir(dest_dir: &Path) -> Result<bool, CoreError> {
	match fs::symlink_metadata(dest_dir) {
		Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {
			if fs::read_dir(dest_dir)
				.map_err(|e| io_err("inspect backup dest", dest_dir, e))?
				.next()
				.is_some()
			{
				return Err(CoreError::InvalidArgument {
					reason: "backup destination directory must be empty".to_owned(),
				});
			}
			Ok(true)
		}
		Ok(_) => Err(CoreError::InvalidArgument {
			reason: "backup destination must be a directory".to_owned(),
		}),
		Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
		Err(e) => Err(io_err("inspect backup dest", dest_dir, e)),
	}
}

fn publish_backup_dir(work: &Path, dest: &Path, existed_empty: bool) -> Result<(), CoreError> {
	if existed_empty {
		fs::remove_dir(dest).map_err(|e| io_err("remove empty dest", dest, e))?;
	}
	if let Err(e) = fs::rename(work, dest) {
		if existed_empty {
			let _ = fs::create_dir(dest);
		}
		return Err(io_err("publish backup dir", dest, e));
	}
	Ok(())
}

fn read_regular_file_checked(path: &Path) -> Result<Vec<u8>, CoreError> {
	let meta = fs::symlink_metadata(path).map_err(|_| backup_invalid("backup file missing"))?;
	if meta.file_type().is_symlink() || !meta.is_file() {
		return Err(backup_invalid("backup entry must be a regular file"));
	}
	fs::read(path).map_err(|_| backup_invalid("failed to read backup file"))
}

fn install_staged_file(src: &Path, dst: &Path, profile_dir: &Path) -> Result<(), String> {
	if fs::rename(src, dst).is_ok() {
		return Ok(());
	}
	let temp = profile_dir.join(format!(".swap-file-{}.tmp", new_uuid_v7()));
	copy_file_synced(src, &temp)
		.and_then(|()| fs::rename(&temp, dst))
		.map_err(|e| {
			let _ = fs::remove_file(&temp);
			format!("install staged state.db: {e}")
		})
}

fn install_staged_dir(
	src_opt: Option<&Path>,
	dst: &Path,
	profile_dir: &Path,
) -> Result<(), String> {
	let Some(src) = src_opt.filter(|p| p.is_dir()) else {
		return fs::create_dir_all(dst).map_err(|e| format!("create {}: {e}", dst.display()));
	};
	if fs::rename(src, dst).is_ok() {
		return Ok(());
	}
	let temp = profile_dir.join(format!(".swap-dir-{}", new_uuid_v7()));
	copy_dir_recursive(src, &temp)
		.and_then(|()| fs::rename(&temp, dst))
		.map_err(|e| {
			let _ = fs::remove_dir_all(&temp);
			format!("install staged dir {}: {e}", dst.display())
		})
}

fn copy_file_synced(src: &Path, dst: &Path) -> io::Result<()> {
	let mut input = File::open(src)?;
	let mut output = OpenOptions::new().write(true).create_new(true).open(dst)?;
	io::copy(&mut input, &mut output)?;
	output.sync_all()
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
	fs::create_dir_all(dst)?;
	for entry in fs::read_dir(src)? {
		let entry = entry?;
		let ft = entry.file_type()?;
		let target = dst.join(entry.file_name());
		if ft.is_dir() {
			copy_dir_recursive(&entry.path(), &target)?;
		} else if ft.is_file() {
			copy_file_synced(&entry.path(), &target)?;
		}
	}
	Ok(())
}

fn backup_invalid(reason: &str) -> CoreError {
	CoreError::BackupInvalid {
		reason: reason.to_owned(),
	}
}

fn restore_failed(reason: &str) -> CoreError {
	CoreError::RestoreFailed {
		reason: reason.to_owned(),
		restart_required: true,
	}
}
