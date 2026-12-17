use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::params;
use tempfile::TempDir;

use cb_core::api::error::CoreError;
use cb_core::api::maintenance::types::{ExportBackupRequest, ExportIdentityRequest};
use cb_core::domain::maintenance::{
	export_data_backup, export_identity_bundle, swap_profile_data, validate_backup_for_restore,
	validate_identity_bundle,
};
use cb_core::identity::account::{canonicalize_account_uid, canonicalize_password, AccountRootKey};
use cb_core::identity::device::DeviceIdentity;
use cb_core::identity::recovery::derive_recovery_keypair;
use cb_core::identity::space::{
	wrap_with_account, wrap_with_recovery, SpaceKey, SpaceWrapMeta, DEFAULT_SPACE_ID,
	DEFAULT_SPACE_NAME,
};
use cb_core::store::db::{AccountMeta, SpaceRow, StateDb};
use cb_core::util::hash::{blake3_hash, bytes_to_hex};
use cb_core::util::id::new_uuid_v7;
use cb_core::util::time::now_ms;

const ACCOUNT_UID: &str = "alice@example.com";
const ACCOUNT_PASS: &str = "correct horse battery staple";
const BACKUP_PASS: &str = "backup-passphrase-2026!";
const BUNDLE_PASS: &str = "Xk9!mQ2#vL7@pR4&";

struct TestProfile {
	_root: TempDir,
	profile_dir: PathBuf,
	profile_id: String,
	account_uid: String,
	ark: AccountRootKey,
	device: DeviceIdentity,
	db: StateDb,
}

impl TestProfile {
	fn create(account_uid_raw: &str, password_raw: &str) -> Self {
		let root = tempfile::tempdir().expect("create temp dir");
		let profile_id = new_uuid_v7();
		let profile_dir = root.path().join(&profile_id);
		fs::create_dir_all(profile_dir.join("blobs")).expect("create blobs dir");
		fs::create_dir_all(profile_dir.join("outboard")).expect("create outboard dir");
		fs::create_dir_all(profile_dir.join("staging")).expect("create staging dir");

		let account_uid = canonicalize_account_uid(account_uid_raw).expect("canonical uid");
		let canonical_pass = canonicalize_password(password_raw).expect("canonical password");
		let ark = AccountRootKey::derive(&account_uid, &canonical_pass).expect("derive ark");
		let recovery = derive_recovery_keypair(&[0x42u8; 20]);
		let device = DeviceIdentity::generate();
		let space_key = SpaceKey::generate();
		let now = now_ms();
		let meta = SpaceWrapMeta {
			space_id: DEFAULT_SPACE_ID,
			space_epoch: 1,
			created_ms: now,
			space_key_id: space_key.key_id(),
		};
		let wrapped_by_account = wrap_with_account(&ark, &space_key, &meta).expect("wrap account");
		let wrapped_by_recovery =
			wrap_with_recovery(recovery.public_key(), &space_key, &meta).expect("wrap recovery");

		let db = StateDb::open(&profile_dir.join("state.db")).expect("open state.db");
		let account_meta = AccountMeta {
			account_uid: account_uid.clone(),
			key_epoch: 1,
			ark_version: 1,
			created_ms: now,
			recovery_pub_key_hex: bytes_to_hex(recovery.public_key()),
		};
		let default_space = SpaceRow {
			space_id: DEFAULT_SPACE_ID.to_owned(),
			name: DEFAULT_SPACE_NAME.to_owned(),
			space_epoch: 1,
			space_key_id: space_key.key_id(),
			wrapped_by_account,
			wrapped_by_recovery,
			created_ms: now,
			updated_ms: now,
		};
		db.bootstrap_profile(&account_meta, &default_space, &[], now)
			.expect("bootstrap profile");

		Self {
			_root: root,
			profile_dir,
			profile_id,
			account_uid,
			ark,
			device,
			db,
		}
	}

	fn insert_blob_item(&self, payload: &[u8], outboard: Option<&[u8]>, preview: &str) -> String {
		let hash = blake3_hash(payload).to_hex();
		let shard_dir = self.profile_dir.join("blobs").join(&hash[..2]);
		fs::create_dir_all(&shard_dir).expect("create blob shard");
		fs::write(shard_dir.join(&hash), payload).expect("write blob file");

		if let Some(obao) = outboard {
			let obao_dir = self.profile_dir.join("outboard").join(&hash[..2]);
			fs::create_dir_all(&obao_dir).expect("create outboard shard");
			fs::write(obao_dir.join(format!("{hash}.obao")), obao).expect("write outboard file");
		}

		let item_id = new_uuid_v7();
		let origin = self.device.endpoint_id().to_owned();
		let hash_owned = hash.clone();
		let size = payload.len() as i64;
		let preview_owned = preview.to_owned();
		let now = now_ms();

		self.db
			.run_write_tx(move |tx| {
				tx.execute(
					"INSERT INTO blobs (blake3_hex, size_bytes, origin, state, durable, ref_count, \
					 pending_gc, last_access_ms, created_ms, verified_groups) \
					 VALUES (?1, ?2, 'local_source', 'complete', 1, 1, 0, ?3, ?3, NULL)",
					params![hash_owned, size, now],
				)
				.map_err(|error| CoreError::Internal {
					reason: error.to_string(),
				})?;
				tx.execute(
					"INSERT INTO clipboard_items (item_id, space_id, kind, origin_device_id, \
					 sort_ts_ms, total_bytes, preview_text, preview_thumb_hash, pinned, is_deleted, \
					 search_text, created_hlc_ts_ms, created_hlc_counter, created_ms, updated_ms) \
					 VALUES (?1, 'default', 'text', ?2, ?3, ?4, ?5, NULL, 0, 0, ?5, ?3, 0, ?3, ?3)",
					params![item_id, origin, now, size, preview_owned],
				)
				.map_err(|error| CoreError::Internal {
					reason: error.to_string(),
				})?;
				tx.execute(
					"INSERT INTO item_representations (item_id, rep_index, mime, rel_name, \
					 blake3_hex, size_bytes) VALUES (?1, 0, 'text/plain', NULL, ?2, ?3)",
					params![item_id, hash_owned, size],
				)
				.map_err(|error| CoreError::Internal {
					reason: error.to_string(),
				})?;
				Ok(())
			})
			.expect("insert item and blob");
		hash
	}

	fn item_count(&self) -> i64 {
		self.db
			.run_read_tx(|tx| {
				tx.query_row("SELECT count(*) FROM clipboard_items", [], |row| row.get(0))
					.map_err(|error| CoreError::Internal {
						reason: error.to_string(),
					})
			})
			.expect("count items")
	}
}

fn contains_filename_recursive(dir: &Path, target: &str) -> bool {
	let Ok(entries) = fs::read_dir(dir) else {
		return false;
	};
	for entry in entries.flatten() {
		if entry.file_name().to_str() == Some(target) {
			return true;
		}
		if entry.path().is_dir() && contains_filename_recursive(&entry.path(), target) {
			return true;
		}
	}
	false
}

#[test]
fn encrypted_and_plaintext_backup_round_trip_with_and_without_blobs() {
	let mut profile = TestProfile::create(ACCOUNT_UID, ACCOUNT_PASS);
	let blob_payload = b"clipbridge-encrypted-backup-payload";
	let obao_payload = b"synthetic-outboard-bytes";
	let blob_hash = profile.insert_blob_item(blob_payload, Some(obao_payload), "first item");

	let backup_root = tempfile::tempdir().expect("backup root");
	let enc_dir = backup_root.path().join("encrypted-backup");
	let enc_receipt = export_data_backup(
		&profile.db,
		&profile.profile_dir,
		&profile.profile_id,
		&profile.account_uid,
		&ExportBackupRequest {
			destination_dir: enc_dir.to_string_lossy().into_owned(),
			include_blobs: true,
			passphrase: Some(BACKUP_PASS.to_owned()),
		},
	)
	.expect("export encrypted backup");
	assert_eq!(enc_receipt.blobs_included, 1);
	assert_eq!(enc_receipt.manifest_blake3_hex.len(), 64);

	let plain_no_blobs_dir = backup_root.path().join("plain-no-blobs");
	let plain_receipt = export_data_backup(
		&profile.db,
		&profile.profile_dir,
		&profile.profile_id,
		&profile.account_uid,
		&ExportBackupRequest {
			destination_dir: plain_no_blobs_dir.to_string_lossy().into_owned(),
			include_blobs: false,
			passphrase: None,
		},
	)
	.expect("export plaintext backup without blobs");
	assert_eq!(plain_receipt.blobs_included, 0);

	// Mutate live profile after backups so restore visibly rolls state back.
	let extra_hash = profile.insert_blob_item(b"extra-post-backup-blob", None, "second item");
	assert_eq!(profile.item_count(), 2);

	// Restore encrypted backup WITH blobs.
	let work_parent = tempfile::tempdir().expect("work parent");
	let validated_enc = validate_backup_for_restore(
		&enc_dir,
		Some(BACKUP_PASS),
		&profile.account_uid,
		&profile.ark,
		work_parent.path(),
	)
	.expect("validate encrypted backup");
	assert_eq!(validated_enc.blobs_included, 1);

	profile.db.shutdown();
	swap_profile_data(
		&profile.profile_dir,
		&validated_enc.staged_db_path(),
		validated_enc.staged_blobs_dir().as_deref(),
		validated_enc.staged_outboard_dir().as_deref(),
	)
	.expect("swap encrypted backup into profile");
	drop(validated_enc);

	profile.db = StateDb::open(&profile.profile_dir.join("state.db")).expect("reopen restored db");
	assert_eq!(profile.item_count(), 1);
	let restored_blob = profile
		.profile_dir
		.join("blobs")
		.join(&blob_hash[..2])
		.join(&blob_hash);
	assert_eq!(
		fs::read(&restored_blob).expect("read restored blob"),
		blob_payload
	);
	let restored_obao = profile
		.profile_dir
		.join("outboard")
		.join(&blob_hash[..2])
		.join(format!("{blob_hash}.obao"));
	assert_eq!(
		fs::read(&restored_obao).expect("read restored outboard"),
		obao_payload
	);
	let extra_blob_path = profile
		.profile_dir
		.join("blobs")
		.join(&extra_hash[..2])
		.join(&extra_hash);
	assert!(!extra_blob_path.exists());

	// Restore plaintext backup WITHOUT blobs: metadata restored, blobs cleared.
	let validated_plain = validate_backup_for_restore(
		&plain_no_blobs_dir,
		None,
		&profile.account_uid,
		&profile.ark,
		work_parent.path(),
	)
	.expect("validate plaintext backup");
	assert_eq!(validated_plain.blobs_included, 0);
	assert!(validated_plain.staged_blobs_dir().is_none());

	profile.db.shutdown();
	swap_profile_data(
		&profile.profile_dir,
		&validated_plain.staged_db_path(),
		validated_plain.staged_blobs_dir().as_deref(),
		validated_plain.staged_outboard_dir().as_deref(),
	)
	.expect("swap plaintext backup into profile");
	drop(validated_plain);

	profile.db = StateDb::open(&profile.profile_dir.join("state.db")).expect("reopen plain db");
	assert_eq!(profile.item_count(), 1);
	assert!(!restored_blob.exists());
}

#[test]
fn backup_validation_rejects_wrong_passphrase_tampering_and_cross_account() {
	let profile = TestProfile::create(ACCOUNT_UID, ACCOUNT_PASS);
	let blob_payload = b"integrity-protected-blob";
	let blob_hash = profile.insert_blob_item(blob_payload, None, "protected item");

	let backup_root = tempfile::tempdir().expect("backup root");
	let backup_dir = backup_root.path().join("enc-backup");
	export_data_backup(
		&profile.db,
		&profile.profile_dir,
		&profile.profile_id,
		&profile.account_uid,
		&ExportBackupRequest {
			destination_dir: backup_dir.to_string_lossy().into_owned(),
			include_blobs: true,
			passphrase: Some(BACKUP_PASS.to_owned()),
		},
	)
	.expect("export backup");

	let work_parent = tempfile::tempdir().expect("work parent");

	// 1. Wrong passphrase -> BackupInvalid.
	let wrong_pass = validate_backup_for_restore(
		&backup_dir,
		Some("wrong-passphrase-999!"),
		&profile.account_uid,
		&profile.ark,
		work_parent.path(),
	);
	assert!(matches!(wrong_pass, Err(CoreError::BackupInvalid { .. })));

	// 2. Cross-account account_uid mismatch -> BackupInvalid.
	let other_uid = canonicalize_account_uid("bob@example.com").expect("bob uid");
	let other_pass = canonicalize_password("another strong passphrase 42!").expect("bob pass");
	let other_ark = AccountRootKey::derive(&other_uid, &other_pass).expect("bob ark");
	let cross_account = validate_backup_for_restore(
		&backup_dir,
		Some(BACKUP_PASS),
		&other_uid,
		&other_ark,
		work_parent.path(),
	);
	assert!(matches!(
		cross_account,
		Err(CoreError::BackupInvalid { .. })
	));

	// 3. Tampered ciphertext byte -> BackupInvalid.
	let db_path = backup_dir.join("state.db");
	let original_db_ct = fs::read(&db_path).expect("read encrypted state.db");
	let mut tampered_ct = original_db_ct.clone();
	let mid = tampered_ct.len() / 2;
	tampered_ct[mid] ^= 0xFF;
	fs::write(&db_path, &tampered_ct).expect("write tampered state.db");
	let tampered_res = validate_backup_for_restore(
		&backup_dir,
		Some(BACKUP_PASS),
		&profile.account_uid,
		&profile.ark,
		work_parent.path(),
	);
	assert!(matches!(tampered_res, Err(CoreError::BackupInvalid { .. })));
	fs::write(&db_path, &original_db_ct).expect("restore state.db ct");

	// 4. Tampered manifest.json -> BackupInvalid.
	let manifest_path = backup_dir.join("manifest.json");
	let original_manifest = fs::read_to_string(&manifest_path).expect("read manifest");
	let tampered_manifest = original_manifest.replace(&blob_hash, &"0".repeat(64));
	fs::write(&manifest_path, tampered_manifest).expect("write tampered manifest");
	let manifest_res = validate_backup_for_restore(
		&backup_dir,
		Some(BACKUP_PASS),
		&profile.account_uid,
		&profile.ark,
		work_parent.path(),
	);
	assert!(matches!(manifest_res, Err(CoreError::BackupInvalid { .. })));

	// Original profile data remains intact after every failed validation.
	assert_eq!(profile.item_count(), 1);
	let live_blob = profile
		.profile_dir
		.join("blobs")
		.join(&blob_hash[..2])
		.join(&blob_hash);
	assert_eq!(fs::read(&live_blob).expect("read live blob"), blob_payload);
}

#[test]
fn identity_bundle_enforces_password_strength_never_stages_device_key_and_rejects_tampering() {
	let profile = TestProfile::create(ACCOUNT_UID, ACCOUNT_PASS);
	let blob_payload = b"identity-bundle-blob-content";
	let blob_hash = profile.insert_blob_item(blob_payload, None, "migrated item");

	let out_dir = tempfile::tempdir().expect("bundle output dir");
	let weak_path = out_dir.path().join("weak.cbid");
	let weak_res = export_identity_bundle(
		&profile.db,
		&profile.profile_dir,
		&profile.profile_id,
		&profile.account_uid,
		&profile.device,
		&ExportIdentityRequest {
			destination_file: weak_path.to_string_lossy().into_owned(),
			passphrase: "short".to_owned(),
		},
	);
	assert!(matches!(weak_res, Err(CoreError::WeakPassword { .. })));
	assert!(!weak_path.exists());

	let bundle_path = out_dir.path().join("migration.cbid");
	let receipt = export_identity_bundle(
		&profile.db,
		&profile.profile_dir,
		&profile.profile_id,
		&profile.account_uid,
		&profile.device,
		&ExportIdentityRequest {
			destination_file: bundle_path.to_string_lossy().into_owned(),
			passphrase: BUNDLE_PASS.to_owned(),
		},
	)
	.expect("export identity bundle");
	assert_eq!(receipt.blobs_included, 1);
	assert!(receipt.bytes_written > 73);
	assert_eq!(receipt.manifest_blake3_hex.len(), 64);

	let work_parent = tempfile::tempdir().expect("work parent");
	let validated = validate_identity_bundle(
		&bundle_path,
		BUNDLE_PASS,
		&profile.account_uid,
		&profile.ark,
		work_parent.path(),
	)
	.expect("validate identity bundle");
	assert_eq!(validated.endpoint_id, profile.device.endpoint_id());
	assert_eq!(
		validated.device_seed.as_slice(),
		profile.device.seed_bytes()
	);
	assert!(validated.staged_db_path().is_file());
	assert!(validated
		.staging_dir
		.join("blobs")
		.join(&blob_hash[..2])
		.join(&blob_hash)
		.is_file());
	assert!(
		!contains_filename_recursive(&validated.staging_dir, "device_key.bin"),
		"device_key.bin must never be written to staging disk"
	);
	drop(validated);

	// 1. Wrong passphrase -> IdentityBundleInvalid.
	let wrong_pass = validate_identity_bundle(
		&bundle_path,
		"WrongBundlePass#999!",
		&profile.account_uid,
		&profile.ark,
		work_parent.path(),
	);
	assert!(matches!(
		wrong_pass,
		Err(CoreError::IdentityBundleInvalid { .. })
	));

	// 2. Tampered CBID frame ciphertext -> IdentityBundleInvalid.
	let original_cbid = fs::read(&bundle_path).expect("read cbid");
	let tampered_path = out_dir.path().join("tampered.cbid");
	let mut tampered = original_cbid.clone();
	let tamper_idx = tampered.len() - 20;
	tampered[tamper_idx] ^= 0x01;
	fs::write(&tampered_path, &tampered).expect("write tampered cbid");
	let tampered_res = validate_identity_bundle(
		&tampered_path,
		BUNDLE_PASS,
		&profile.account_uid,
		&profile.ark,
		work_parent.path(),
	);
	assert!(matches!(
		tampered_res,
		Err(CoreError::IdentityBundleInvalid { .. })
	));

	// 3. Truncated CBID (missing final frame) -> IdentityBundleInvalid.
	let truncated_path = out_dir.path().join("truncated.cbid");
	fs::write(&truncated_path, &original_cbid[..original_cbid.len() - 21])
		.expect("write truncated cbid");
	let truncated_res = validate_identity_bundle(
		&truncated_path,
		BUNDLE_PASS,
		&profile.account_uid,
		&profile.ark,
		work_parent.path(),
	);
	assert!(matches!(
		truncated_res,
		Err(CoreError::IdentityBundleInvalid { .. })
	));

	// 4. Trailing byte after final frame -> IdentityBundleInvalid.
	let trailing_path = out_dir.path().join("trailing.cbid");
	let mut with_trailing = original_cbid;
	with_trailing.push(0x00);
	fs::write(&trailing_path, &with_trailing).expect("write trailing cbid");
	let trailing_res = validate_identity_bundle(
		&trailing_path,
		BUNDLE_PASS,
		&profile.account_uid,
		&profile.ark,
		work_parent.path(),
	);
	assert!(matches!(
		trailing_res,
		Err(CoreError::IdentityBundleInvalid { .. })
	));
}
