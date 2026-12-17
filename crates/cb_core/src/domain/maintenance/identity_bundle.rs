//! Encrypted `CBID` identity migration bundle export and validation (§4.5.8).
//!
//! Security invariant: `device_key.bin` (32-byte Ed25519 seed) is NEVER written
//! to any regular temporary file on disk during export or import. It exists only
//! inside zeroizing memory buffers and the encrypted `CBID` container stream.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::api::error::CoreError;
use crate::api::maintenance::types::{ExportIdentityRequest, IdentityBundleReceipt};
use crate::domain::maintenance::backup::{
	read_and_hash_file, regular_file_exists, write_file_synced,
};
use crate::domain::maintenance::crypto::{
	read_cbid_container, validate_bundle_passphrase, write_cbid_container,
};
use crate::domain::maintenance::ustar::{read_ustar_strict, write_ustar, TarEntry};
use crate::domain::maintenance::{io_err, ManifestFileEntry, StateDbMeta, TempDirGuard};
use crate::identity::account::AccountRootKey;
use crate::identity::device::{DeviceIdentity, DEVICE_KEY_SEED_LEN};
use crate::identity::space::{unwrap_with_account, SpaceWrapMeta, DEFAULT_SPACE_ID};
use crate::store::db::{StateDb, ACCOUNT_UID_KEY};
use crate::store::is_blob_file_name;
use crate::store::schema::{self, STATE_DB_USER_VERSION};
use crate::util::hash::blake3_hash;
use crate::util::id::new_uuid_v7;
use crate::util::path::{validate_abs_file, validate_rel_name};
use crate::util::time::now_ms;

const IDENTITY_FORMAT: &str = "cb-identity";
const IDENTITY_VERSION: u32 = 1;
const MANIFEST_ENTRY_PATH: &str = "manifest.json";
const DEVICE_KEY_ENTRY_PATH: &str = "device_key.bin";
const STATE_DB_ENTRY_PATH: &str = "profile/state.db";
const PROFILE_PREFIX: &str = "profile/";

/// Verified identity bundle ready for shutdown, data swap, and OS key store
/// replacement. `staging_dir` contains only `state.db`, `blobs/`, and
/// `outboard/` — never plaintext `device_key.bin`.
pub struct ValidatedIdentityBundle {
	pub staging_dir: PathBuf,
	pub device_seed: Zeroizing<[u8; DEVICE_KEY_SEED_LEN]>,
	pub endpoint_id: String,
}

impl ValidatedIdentityBundle {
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

impl fmt::Debug for ValidatedIdentityBundle {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("ValidatedIdentityBundle")
			.field("staging_dir", &self.staging_dir)
			.field("endpoint_id", &self.endpoint_id)
			.field("device_seed", &"[REDACTED]")
			.finish()
	}
}

impl Drop for ValidatedIdentityBundle {
	fn drop(&mut self) {
		let _ = fs::remove_dir_all(&self.staging_dir);
	}
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IdentityManifest {
	format: String,
	version: u32,
	created_ms: i64,
	profile_id: String,
	account_uid: String,
	endpoint_id: String,
	schema_version: u32,
	state_db: StateDbMeta,
	files: Vec<ManifestFileEntry>,
}

/// Export an encrypted `CBID` identity migration bundle containing the current
/// `DeviceIdentity` seed (in memory only), an online snapshot of `state.db`,
/// and all existing referenced `blobs/` and `outboard/` files.
pub fn export_identity_bundle(
	state_db: &StateDb,
	profile_dir: &Path,
	profile_id: &str,
	canonical_account_uid: &str,
	device: &DeviceIdentity,
	req: &ExportIdentityRequest,
) -> Result<IdentityBundleReceipt, CoreError> {
	let dest_file = validate_abs_file(&req.destination_file)
		.map_err(|reason| CoreError::InvalidArgument { reason })?;
	match fs::symlink_metadata(&dest_file) {
		Ok(_) => {
			return Err(CoreError::InvalidArgument {
				reason: "identity bundle destination file already exists".to_owned(),
			});
		}
		Err(e) if e.kind() == ErrorKind::NotFound => {}
		Err(e) => return Err(io_err("inspect identity bundle dest", &dest_file, e)),
	}
	let dest_parent = dest_file
		.parent()
		.ok_or_else(|| CoreError::InvalidArgument {
			reason: "identity bundle destination has no parent directory".to_owned(),
		})?;
	validate_bundle_passphrase(&req.passphrase)?;

	fs::create_dir_all(dest_parent).map_err(|e| io_err("create bundle parent", dest_parent, e))?;
	// Temporary directory holds ONLY the SQLite snapshot; device_key.bin is never written to disk.
	let snap_dir = dest_parent.join(format!(".cb-id-snap-{}", new_uuid_v7()));
	fs::create_dir_all(&snap_dir).map_err(|e| io_err("create snapshot dir", &snap_dir, e))?;
	let snap_guard = TempDirGuard::new(snap_dir.clone());
	let snap_db = snap_dir.join("state.db");
	state_db.backup_to_file(&snap_db)?;

	let referenced_blobs = collect_snapshot_blobs(&snap_db)?;
	let (db_bytes, db_size, db_blake3_hex) = read_and_hash_file(&snap_db)?;
	drop(snap_guard);

	let mut blob_entries = Vec::new();
	let mut manifest_files = Vec::new();
	let mut blobs_included = 0u32;

	for (hash, expected_size) in &referenced_blobs {
		let src_blob = profile_dir.join("blobs").join(&hash[..2]).join(hash);
		if !regular_file_exists(&src_blob)? {
			continue;
		}
		let (plain, size, hex) = read_and_hash_file(&src_blob)?;
		if hex != *hash || size != *expected_size {
			return Err(CoreError::CorruptData {
				reason: format!("blob {hash} failed integrity check during identity export"),
			});
		}
		let tar_path = format!("profile/blobs/{}/{hash}", &hash[..2]);
		manifest_files.push(ManifestFileEntry {
			path: tar_path.clone(),
			size_bytes: size,
			blake3_hex: hex,
		});
		blob_entries.push(TarEntry {
			path: tar_path,
			data: plain,
		});
		blobs_included = blobs_included.saturating_add(1);

		let src_obao = profile_dir
			.join("outboard")
			.join(&hash[..2])
			.join(format!("{hash}.obao"));
		if regular_file_exists(&src_obao)? {
			let (plain, size, hex) = read_and_hash_file(&src_obao)?;
			let obao_path = format!("profile/outboard/{}/{hash}.obao", &hash[..2]);
			manifest_files.push(ManifestFileEntry {
				path: obao_path.clone(),
				size_bytes: size,
				blake3_hex: hex,
			});
			blob_entries.push(TarEntry {
				path: obao_path,
				data: plain,
			});
		}
	}

	let created_ms = now_ms();
	let manifest = IdentityManifest {
		format: IDENTITY_FORMAT.to_owned(),
		version: IDENTITY_VERSION,
		created_ms,
		profile_id: profile_id.to_owned(),
		account_uid: canonical_account_uid.to_owned(),
		endpoint_id: device.endpoint_id().to_owned(),
		schema_version: STATE_DB_USER_VERSION as u32,
		state_db: StateDbMeta {
			size_bytes: db_size,
			blake3_hex: db_blake3_hex,
		},
		files: manifest_files,
	};
	let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| CoreError::Internal {
		reason: format!("serialize identity manifest: {e}"),
	})?;
	let manifest_blake3_hex = blake3_hash(&manifest_bytes).to_hex();

	let mut tar_entries = Vec::with_capacity(3 + blob_entries.len());
	tar_entries.push(TarEntry {
		path: MANIFEST_ENTRY_PATH.to_owned(),
		data: manifest_bytes,
	});
	tar_entries.push(TarEntry {
		path: DEVICE_KEY_ENTRY_PATH.to_owned(),
		data: device.seed_bytes().to_vec(),
	});
	tar_entries.push(TarEntry {
		path: STATE_DB_ENTRY_PATH.to_owned(),
		data: db_bytes,
	});
	tar_entries.extend(blob_entries);

	let tar_result = write_ustar(&tar_entries);
	tar_entries[1].data.zeroize();
	drop(tar_entries);
	let tar_bytes = Zeroizing::new(tar_result?);

	let bytes_written = write_cbid_container(&dest_file, &req.passphrase, &tar_bytes)?;
	drop(tar_bytes);
	Ok(IdentityBundleReceipt {
		destination_file: req.destination_file.clone(),
		bytes_written,
		blobs_included,
		created_ms,
		manifest_blake3_hex,
	})
}

/// Fully decrypt, verify, and stage an encrypted `CBID` identity bundle prior
/// to stopping the active profile or modifying the OS key store.
/// Plaintext `device_key.bin` is kept exclusively in zeroizing memory.
pub fn validate_identity_bundle(
	source_file: &Path,
	passphrase: &str,
	expected_account_uid: &str,
	ark: &AccountRootKey,
	work_parent: &Path,
) -> Result<ValidatedIdentityBundle, CoreError> {
	let tar_bytes = read_cbid_container(source_file, passphrase)?;
	let raw_entries = read_ustar_strict(&tar_bytes)?;
	drop(tar_bytes);

	let mut entry_map: HashMap<String, Vec<u8>> = HashMap::with_capacity(raw_entries.len());
	for entry in raw_entries {
		if entry_map.insert(entry.path, entry.data).is_some() {
			if let Some(mut seed) = entry_map.remove(DEVICE_KEY_ENTRY_PATH) {
				seed.zeroize();
			}
			return Err(identity_invalid(
				"identity bundle contains duplicate entries",
			));
		}
	}

	let device_seed = extract_device_seed(&mut entry_map)?;
	let manifest_bytes = entry_map
		.remove(MANIFEST_ENTRY_PATH)
		.ok_or_else(|| identity_invalid("identity bundle is missing manifest.json"))?;
	let manifest: IdentityManifest = serde_json::from_slice(&manifest_bytes)
		.map_err(|_| identity_invalid("identity bundle manifest.json is invalid JSON"))?;
	if manifest.format != IDENTITY_FORMAT
		|| manifest.version != IDENTITY_VERSION
		|| manifest.schema_version != STATE_DB_USER_VERSION as u32
		|| manifest.account_uid != expected_account_uid
	{
		return Err(identity_invalid(
			"identity bundle metadata does not match profile",
		));
	}

	let derived = DeviceIdentity::from_seed_slice(device_seed.as_slice())
		.map_err(|_| identity_invalid("identity bundle device_key.bin is invalid"))?;
	if derived.endpoint_id() != manifest.endpoint_id {
		return Err(identity_invalid(
			"identity bundle endpoint_id mismatches device_key.bin",
		));
	}

	let db_bytes = entry_map
		.remove(STATE_DB_ENTRY_PATH)
		.ok_or_else(|| identity_invalid("identity bundle is missing profile/state.db"))?;
	if db_bytes.len() as u64 != manifest.state_db.size_bytes
		|| blake3_hash(&db_bytes).to_hex() != manifest.state_db.blake3_hex
	{
		return Err(identity_invalid(
			"identity bundle state.db size or BLAKE3 mismatch",
		));
	}

	fs::create_dir_all(work_parent).map_err(|e| io_err("create staging parent", work_parent, e))?;
	let staging_dir = work_parent.join(format!("identity-staging-{}", new_uuid_v7()));
	fs::create_dir_all(&staging_dir).map_err(|e| io_err("create staging dir", &staging_dir, e))?;
	let mut staging_guard = TempDirGuard::new(staging_dir.clone());

	let staged_db = staging_dir.join("state.db");
	write_file_synced(&staged_db, &db_bytes)?;

	let mut seen = HashSet::with_capacity(manifest.files.len());
	for file_meta in &manifest.files {
		if !seen.insert(file_meta.path.clone()) {
			return Err(identity_invalid(
				"identity bundle manifest has duplicate paths",
			));
		}
		validate_blob_or_outboard_rel_path(&file_meta.path, PROFILE_PREFIX)
			.map_err(|r| identity_invalid(&r))?;
		let data = entry_map
			.remove(&file_meta.path)
			.ok_or_else(|| identity_invalid("identity bundle missing declared file"))?;
		if data.len() as u64 != file_meta.size_bytes
			|| blake3_hash(&data).to_hex() != file_meta.blake3_hex
		{
			return Err(identity_invalid(
				"identity bundle file size or BLAKE3 mismatch",
			));
		}
		let stripped = file_meta
			.path
			.strip_prefix(PROFILE_PREFIX)
			.ok_or_else(|| identity_invalid("identity bundle file missing profile/ prefix"))?;
		let safe_rel = validate_rel_name(stripped).map_err(|r| identity_invalid(&r))?;
		write_file_synced(&staging_dir.join(&safe_rel), &data)?;
	}
	if !entry_map.is_empty() {
		return Err(identity_invalid(
			"identity bundle contains undeclared entries",
		));
	}

	verify_staged_state_db(&staged_db, expected_account_uid, ark, identity_invalid)?;
	staging_guard.disarm();
	Ok(ValidatedIdentityBundle {
		staging_dir,
		device_seed,
		endpoint_id: manifest.endpoint_id,
	})
}

pub(crate) fn verify_staged_state_db(
	staged_db: &Path,
	expected_account_uid: &str,
	ark: &AccountRootKey,
	map_err: fn(&str) -> CoreError,
) -> Result<(), CoreError> {
	let conn = schema::open_readonly_connection(staged_db)
		.map_err(|_| map_err("staged state.db cannot be opened"))?;
	let version: i32 = conn
		.query_row("PRAGMA user_version", [], |row| row.get(0))
		.map_err(|_| map_err("failed to read user_version"))?;
	if version != STATE_DB_USER_VERSION {
		return Err(map_err("staged state.db user_version is incompatible"));
	}
	{
		let mut stmt = conn
			.prepare("PRAGMA quick_check")
			.map_err(|_| map_err("failed to prepare quick_check"))?;
		let checks: Vec<String> = stmt
			.query_map([], |row| row.get::<_, String>(0))
			.map_err(|_| map_err("failed to run quick_check"))?
			.collect::<Result<_, _>>()
			.map_err(|_| map_err("failed to read quick_check"))?;
		if checks.len() != 1 || !checks[0].eq_ignore_ascii_case("ok") {
			return Err(map_err("staged state.db failed PRAGMA quick_check"));
		}
	}
	let raw_uid: Option<String> = conn
		.query_row(
			"SELECT value_json FROM profile_policy WHERE key = ?1",
			[ACCOUNT_UID_KEY],
			|row| row.get(0),
		)
		.optional()
		.map_err(|_| map_err("failed to query account.uid"))?;
	let db_uid: String = raw_uid
		.and_then(|raw| serde_json::from_str(&raw).ok())
		.ok_or_else(|| map_err("staged state.db account.uid is missing or invalid"))?;
	if db_uid != expected_account_uid {
		return Err(map_err("staged state.db account.uid mismatch"));
	}

	let mut stmt = conn
		.prepare(
			"SELECT space_id, space_epoch, space_key_id, wrapped_by_account, created_ms \
			 FROM spaces ORDER BY space_id ASC",
		)
		.map_err(|_| map_err("failed to prepare spaces query"))?;
	let rows = stmt
		.query_map([], |r| {
			Ok((
				r.get::<_, String>(0)?,
				r.get::<_, i64>(1)?,
				r.get::<_, Vec<u8>>(2)?,
				r.get::<_, Vec<u8>>(3)?,
				r.get::<_, i64>(4)?,
			))
		})
		.map_err(|_| map_err("failed to query spaces"))?;
	let mut found_default = false;
	for row in rows {
		let (space_id, epoch_i64, key_id_vec, wrapped, created_ms) =
			row.map_err(|_| map_err("failed to read space row"))?;
		let space_epoch = u64::try_from(epoch_i64).map_err(|_| map_err("negative space_epoch"))?;
		let space_key_id: [u8; 16] = key_id_vec
			.try_into()
			.map_err(|_| map_err("invalid space_key_id length"))?;
		let meta = SpaceWrapMeta {
			space_id: &space_id,
			space_epoch,
			created_ms,
			space_key_id,
		};
		unwrap_with_account(ark, &wrapped, &meta)
			.map_err(|_| map_err("current account key cannot unwrap restored space key"))?;
		if space_id == DEFAULT_SPACE_ID {
			found_default = true;
		}
	}
	if !found_default {
		return Err(map_err("staged state.db is missing the default space"));
	}
	Ok(())
}

pub(crate) fn collect_snapshot_blobs(snap_db: &Path) -> Result<Vec<(String, u64)>, CoreError> {
	let conn = schema::open_readonly_connection(snap_db)?;
	let sql = "SELECT DISTINCT b.blake3_hex, b.size_bytes FROM blobs AS b \
		 WHERE b.state = 'complete' AND (b.ref_count > 0 \
		   OR EXISTS (SELECT 1 FROM item_representations AS ir WHERE ir.blake3_hex = b.blake3_hex)) \
		 ORDER BY b.blake3_hex ASC";
	let mut stmt = conn.prepare(sql).map_err(|e| CoreError::Internal {
		reason: format!("prepare snapshot blobs: {e}"),
	})?;
	let rows = stmt
		.query_map([], |row| {
			Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
		})
		.map_err(|e| CoreError::Internal {
			reason: format!("query snapshot blobs: {e}"),
		})?;
	let mut out = Vec::new();
	for row in rows {
		let (hex, size_i64) = row.map_err(|e| CoreError::Internal {
			reason: format!("read snapshot blob: {e}"),
		})?;
		if !is_blob_file_name(&hex) {
			return Err(CoreError::CorruptData {
				reason: "invalid blob hash in snapshot".to_owned(),
			});
		}
		let size = u64::try_from(size_i64).map_err(|_| CoreError::CorruptData {
			reason: "negative blob size".to_owned(),
		})?;
		out.push((hex, size));
	}
	Ok(out)
}

pub(crate) fn validate_blob_or_outboard_rel_path(
	rel_path: &str,
	prefix: &str,
) -> Result<bool, String> {
	if rel_path.contains('\\') {
		return Err("relative path must use forward slashes".to_owned());
	}
	validate_rel_name(rel_path)?;
	let sub = rel_path
		.strip_prefix(prefix)
		.ok_or_else(|| format!("relative path must start with '{prefix}'"))?;
	if let Some(rest) = sub.strip_prefix("blobs/") {
		let parts: Vec<&str> = rest.split('/').collect();
		if parts.len() != 2 || !is_blob_file_name(parts[1]) || parts[0] != &parts[1][..2] {
			return Err("invalid blob relative path".to_owned());
		}
		return Ok(true);
	}
	if let Some(rest) = sub.strip_prefix("outboard/") {
		let parts: Vec<&str> = rest.split('/').collect();
		let hash = parts
			.get(1)
			.and_then(|name| name.strip_suffix(".obao"))
			.ok_or_else(|| "invalid outboard relative path".to_owned())?;
		if parts.len() != 2 || !is_blob_file_name(hash) || parts[0] != &hash[..2] {
			return Err("invalid outboard shard or hash".to_owned());
		}
		return Ok(false);
	}
	Err("backup file path must be under blobs/ or outboard/".to_owned())
}

fn extract_device_seed(
	entry_map: &mut HashMap<String, Vec<u8>>,
) -> Result<Zeroizing<[u8; DEVICE_KEY_SEED_LEN]>, CoreError> {
	let Some(mut raw_seed) = entry_map.remove(DEVICE_KEY_ENTRY_PATH) else {
		return Err(identity_invalid(
			"identity bundle is missing device_key.bin",
		));
	};
	if raw_seed.len() != DEVICE_KEY_SEED_LEN {
		raw_seed.zeroize();
		return Err(identity_invalid(
			"identity bundle device_key.bin must be 32 bytes",
		));
	}
	let mut seed = Zeroizing::new([0u8; DEVICE_KEY_SEED_LEN]);
	seed.as_mut_slice().copy_from_slice(&raw_seed);
	raw_seed.zeroize();
	Ok(seed)
}

fn identity_invalid(reason: &str) -> CoreError {
	CoreError::IdentityBundleInvalid {
		reason: reason.to_owned(),
	}
}
