//! Online data backup/restore and encrypted `CBID` identity bundle migration on [`Core`].

pub mod types;

pub use self::types::*;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zeroize::Zeroizing;

use crate::api::core::Core;
use crate::api::error::CoreError;
use crate::domain::maintenance as dm;
use crate::identity::device::{DeviceIdentity, DEVICE_KEY_SEED_LEN};
use crate::runtime::tasks;
use crate::util::id::new_uuid_v7;
use crate::util::path;

impl Core {
	/// Export an online consistent snapshot of `state.db` and optional blobs.
	pub async fn export_data_backup(
		&self,
		req: ExportBackupRequest,
	) -> Result<BackupReceipt, CoreError> {
		self.ensure_running()?;
		let (state_db, profile_dir, profile_id, uid) = self.maintenance_ctx();
		tasks::run_blocking(move || {
			dm::export_data_backup(&state_db, &profile_dir, &profile_id, &uid, &req)
		})
		.await
	}

	/// Validate a backup before shutdown, swap `state.db`/`blobs`/`outboard`
	/// while holding `.profile.lock`, and stop Core.
	pub async fn restore_data_backup(
		&self,
		req: RestoreBackupRequest,
	) -> Result<MaintenanceReceipt, CoreError> {
		self.ensure_running()?;
		let source_dir = path::validate_abs_dir(&req.source_dir)
			.map_err(|reason| CoreError::InvalidArgument { reason })?;
		let (uid, work_parent, secrets, pass) = (
			self.canonical_account_uid.clone(),
			self.profile_dir.join("staging"),
			Arc::clone(&self.secrets),
			req.passphrase,
		);
		let validated = tasks::run_blocking(move || {
			let guard = secrets.lock();
			let s = guard.as_ref().ok_or(CoreError::ShuttingDown)?;
			dm::validate_backup_for_restore(
				&source_dir,
				pass.as_deref(),
				&uid,
				&s.ark,
				&work_parent,
			)
		})
		.await?;

		self.ensure_running()?;
		self.stop_for_maintenance_swap();

		let profile_dir = self.profile_dir.clone();
		let swap_res = tasks::run_blocking(move || {
			dm::swap_profile_data(
				&profile_dir,
				&validated.staged_db_path(),
				validated.staged_blobs_dir().as_deref(),
				validated.staged_outboard_dir().as_deref(),
			)
		})
		.await;

		self.finish_maintenance_shutdown();
		swap_res?;
		Ok(self.restart_receipt("backup restored; restart Core"))
	}

	/// Export an encrypted `CBID` identity migration bundle without writing
	/// plaintext `device_key.bin` to disk.
	pub async fn export_identity_bundle(
		&self,
		req: ExportIdentityRequest,
	) -> Result<IdentityBundleReceipt, CoreError> {
		self.ensure_running()?;
		let seed = self.clone_device_seed()?;
		let (state_db, profile_dir, profile_id, uid) = self.maintenance_ctx();
		tasks::run_blocking(move || {
			let device = DeviceIdentity::from_seed_slice(seed.as_slice())?;
			dm::export_identity_bundle(&state_db, &profile_dir, &profile_id, &uid, &device, &req)
		})
		.await
	}

	/// Validate an encrypted `CBID` identity bundle before shutdown, swap profile
	/// data and replace OS key store `DeviceKey` with rollback, then stop Core.
	pub async fn import_identity_bundle(
		&self,
		req: ImportIdentityRequest,
	) -> Result<MaintenanceReceipt, CoreError> {
		self.ensure_running()?;
		let source_file = path::validate_abs_file(&req.source_file)
			.map_err(|reason| CoreError::InvalidArgument { reason })?;
		let (uid, work_parent, secrets, pass) = (
			self.canonical_account_uid.clone(),
			self.profile_dir.join("staging"),
			Arc::clone(&self.secrets),
			req.passphrase,
		);
		let validated = tasks::run_blocking(move || {
			let guard = secrets.lock();
			let s = guard.as_ref().ok_or(CoreError::ShuttingDown)?;
			dm::validate_identity_bundle(&source_file, &pass, &uid, &s.ark, &work_parent)
		})
		.await?;

		self.ensure_running()?;
		let old_seed = self.clone_device_seed()?;
		self.stop_for_maintenance_swap();

		let (profile_dir, profile_id, key_store) = (
			self.profile_dir.clone(),
			self.profile_id.clone(),
			Arc::clone(&self.key_store),
		);
		let swap_res = tasks::run_blocking(move || {
			let rollback_dir = snapshot_for_rollback(&profile_dir)?;
			if let Err(err) = dm::swap_profile_data(
				&profile_dir,
				&validated.staged_db_path(),
				validated.staged_blobs_dir().as_deref(),
				validated.staged_outboard_dir().as_deref(),
			) {
				let _ = fs::remove_dir_all(&rollback_dir);
				return Err(err);
			}
			if let Err(err) =
				key_store.store_device_key(&profile_id, validated.device_seed.as_slice())
			{
				rollback_profile_data(&profile_dir, &rollback_dir);
				let _ = key_store.store_device_key(&profile_id, old_seed.as_slice());
				let _ = fs::remove_dir_all(&rollback_dir);
				return Err(match err {
					CoreError::KeyStoreFailure { reason } => CoreError::KeyStoreFailure { reason },
					other => CoreError::KeyStoreFailure {
						reason: other.to_string(),
					},
				});
			}
			let _ = fs::remove_dir_all(&rollback_dir);
			Ok(())
		})
		.await;

		self.finish_maintenance_shutdown();
		swap_res?;
		Ok(self.restart_receipt("identity bundle imported; restart Core"))
	}

	fn maintenance_ctx(&self) -> (Arc<crate::store::db::StateDb>, PathBuf, String, String) {
		(
			Arc::clone(&self.state_db),
			self.profile_dir.clone(),
			self.profile_id.clone(),
			self.canonical_account_uid.clone(),
		)
	}

	fn clone_device_seed(&self) -> Result<Zeroizing<[u8; DEVICE_KEY_SEED_LEN]>, CoreError> {
		let guard = self.secrets.lock();
		let s = guard.as_ref().ok_or(CoreError::ShuttingDown)?;
		Ok(Zeroizing::new(*s.device.seed_bytes()))
	}

	fn restart_receipt(&self, message: &str) -> MaintenanceReceipt {
		MaintenanceReceipt {
			profile_id: self.profile_id.clone(),
			restart_required: true,
			message: Some(message.to_owned()),
		}
	}
}

fn snapshot_for_rollback(profile_dir: &Path) -> Result<PathBuf, CoreError> {
	let rollback_dir = profile_dir.join(format!(".identity-rollback-{}", new_uuid_v7()));
	let fail = |msg: String| CoreError::RestoreFailed {
		reason: msg,
		restart_required: true,
	};
	fs::create_dir_all(&rollback_dir).map_err(|e| fail(format!("create rollback dir: {e}")))?;
	let copy_res = (|| -> io::Result<()> {
		let live_db = profile_dir.join("state.db");
		if live_db.is_file() {
			link_or_copy_file(&live_db, &rollback_dir.join("state.db"))?;
		}
		for name in ["blobs", "outboard"] {
			let src = profile_dir.join(name);
			if src.is_dir() {
				link_or_copy_dir(&src, &rollback_dir.join(name))?;
			}
		}
		Ok(())
	})();
	if let Err(err) = copy_res {
		let _ = fs::remove_dir_all(&rollback_dir);
		return Err(fail(format!("snapshot profile for rollback: {err}")));
	}
	Ok(rollback_dir)
}

fn rollback_profile_data(profile_dir: &Path, rollback_dir: &Path) {
	let db = rollback_dir.join("state.db");
	if !db.is_file() {
		return;
	}
	let (blobs, outboard) = (rollback_dir.join("blobs"), rollback_dir.join("outboard"));
	let _ = dm::swap_profile_data(
		profile_dir,
		&db,
		blobs.is_dir().then_some(blobs.as_path()),
		outboard.is_dir().then_some(outboard.as_path()),
	);
}

fn link_or_copy_file(src: &Path, dst: &Path) -> io::Result<()> {
	fs::hard_link(src, dst).or_else(|_| fs::copy(src, dst).map(|_| ()))
}

fn link_or_copy_dir(src: &Path, dst: &Path) -> io::Result<()> {
	fs::create_dir_all(dst)?;
	for entry in fs::read_dir(src)? {
		let entry = entry?;
		let ft = entry.file_type()?;
		let target = dst.join(entry.file_name());
		if ft.is_dir() {
			link_or_copy_dir(&entry.path(), &target)?;
		} else if ft.is_file() {
			link_or_copy_file(&entry.path(), &target)?;
		}
	}
	Ok(())
}
