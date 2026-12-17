use std::collections::BTreeMap;
use std::sync::Arc;

use zeroize::Zeroizing;

use crate::api::error::CoreError;
use crate::api::events::KeyStorePort;
use crate::api::types::{CoreAuthMode, CoreConfig, RotatePasswordOutcome};
use crate::identity::account::{
	canonicalize_password, validate_new_password, AccountRootKey, ARK_VERSION,
};
use crate::identity::device::DeviceIdentity;
use crate::identity::recovery::{
	derive_recovery_keypair, parse_recovery_key, parse_recovery_pub_key_hex, recovery_pub_key_hex,
	RECOVERY_KEY_BYTES,
};
use crate::identity::space::{
	unwrap_with_account, unwrap_with_recovery, wrap_with_account, wrap_with_recovery, SpaceKey,
	SpaceWrapMeta, DEFAULT_SPACE_ID, DEFAULT_SPACE_NAME,
};
use crate::policy::{self, ProfilePolicy};
use crate::store::db::{AccountMeta, SpaceRow, StateDb};
use crate::store::profiles::{self, PreparedProfile};
use crate::util::time::now_ms;

/// Runtime key bag: `DeviceKey`, `AccountRootKey` and per-space `SpaceKey`s.
/// Every member zeroizes on drop, and `shutdown` drops the whole bag.
#[allow(
	dead_code,
	reason = "runtime key bag is zeroized on shutdown and read by later layers"
)]
pub(super) struct CoreSecrets {
	pub(super) device: DeviceIdentity,
	pub(super) ark: AccountRootKey,
	pub(super) spaces: BTreeMap<String, SpaceKey>,
	pub(super) recovery_pub_key: [u8; 32],
	pub(super) account_key_epoch: u64,
}

impl CoreSecrets {
	/// Clone the 32-byte default `SpaceKey` for one write transaction; the copy
	/// zeroizes on drop and never leaves the Core boundary.
	pub(super) fn default_space_key(&self) -> Result<SpaceKey, CoreError> {
		let key = self
			.spaces
			.get(DEFAULT_SPACE_ID)
			.ok_or_else(|| CoreError::CorruptData {
				reason: "default space key is missing from the runtime key bag".to_owned(),
			})?;
		Ok(SpaceKey::from_bytes(*key.as_bytes()))
	}

	/// Replace one in-memory `SpaceKey` after a `SpaceKeyOffer` converged.
	pub(super) fn replace_space_key(&mut self, space_id: &str, key: SpaceKey) {
		self.spaces.insert(space_id.to_owned(), key);
	}

	/// Clone one named `SpaceKey` for a read or write transaction.
	pub(super) fn space_key(&self, space_id: &str) -> Result<SpaceKey, CoreError> {
		let key = self
			.spaces
			.get(space_id)
			.ok_or_else(|| CoreError::CorruptData {
				reason: format!("space {space_id} key is missing from the runtime key bag"),
			})?;
		Ok(SpaceKey::from_bytes(*key.as_bytes()))
	}
}

/// Pre-validated `CoreAuthMode`, computed before any disk I/O.
pub(super) enum PreparedAuth {
	CreateProfile {
		password: Zeroizing<String>,
		recovery: Zeroizing<[u8; RECOVERY_KEY_BYTES]>,
	},
	Unlock {
		password: Zeroizing<String>,
	},
	RecoverWithKey {
		recovery: Zeroizing<[u8; RECOVERY_KEY_BYTES]>,
		new_password: Zeroizing<String>,
	},
}

/// Validate `CoreAuthMode` and canonicalize its secret inputs before any disk
/// I/O, mapping structural password failures per the unlock/create contract.
pub(super) fn prepare_auth(
	auth: &CoreAuthMode,
	canonical_uid: &str,
) -> Result<PreparedAuth, CoreError> {
	match auth {
		CoreAuthMode::CreateProfile {
			account_password,
			recovery_key,
		} => {
			let password = canonicalize_password(account_password).map_err(as_weak)?;
			validate_new_password(password.as_str(), canonical_uid)?;
			Ok(PreparedAuth::CreateProfile {
				password,
				recovery: parse_recovery_key(recovery_key)?,
			})
		}
		CoreAuthMode::Unlock { account_password } => {
			let password = canonicalize_password(account_password)
				.map_err(|_| CoreError::InvalidCredentials)?;
			Ok(PreparedAuth::Unlock { password })
		}
		CoreAuthMode::RecoverWithKey {
			recovery_key,
			new_account_password,
		} => {
			let new_password = canonicalize_password(new_account_password).map_err(as_weak)?;
			validate_new_password(new_password.as_str(), canonical_uid)?;
			Ok(PreparedAuth::RecoverWithKey {
				recovery: parse_recovery_key(recovery_key)?,
				new_password,
			})
		}
	}
}

fn as_weak(error: CoreError) -> CoreError {
	match error {
		CoreError::InvalidArgument { reason } => CoreError::WeakPassword { reason },
		other => other,
	}
}

/// Open `state.db`, load or create the identity, and finalize the Profile.
pub(super) fn open_profile(
	prepared: &PreparedProfile,
	config: &CoreConfig,
	key_store: &dyn KeyStorePort,
	canonical_uid: &str,
	auth: &PreparedAuth,
) -> Result<(Arc<StateDb>, ProfilePolicy, CoreSecrets), CoreError> {
	let state_db = Arc::new(StateDb::open(&prepared.profile_dir.join("state.db"))?);
	let (secrets, policy) = match auth {
		PreparedAuth::CreateProfile { password, recovery } => create_identity(
			prepared,
			config,
			key_store,
			canonical_uid,
			password.as_str(),
			recovery,
			&state_db,
		)?,
		PreparedAuth::Unlock { password } => unlock_identity(
			prepared,
			config,
			key_store,
			canonical_uid,
			password.as_str(),
			&state_db,
		)?,
		PreparedAuth::RecoverWithKey {
			recovery,
			new_password,
		} => recover_identity(
			prepared,
			config,
			key_store,
			canonical_uid,
			recovery,
			new_password.as_str(),
			&state_db,
		)?,
	};
	let opened_ms = match auth {
		PreparedAuth::CreateProfile { .. } => prepared.created_ms,
		PreparedAuth::Unlock { .. } | PreparedAuth::RecoverWithKey { .. } => now_ms(),
	};
	profiles::finalize_profile_open(prepared, config, canonical_uid, opened_ms)?;
	Ok((state_db, policy, secrets))
}

fn create_identity(
	prepared: &PreparedProfile,
	config: &CoreConfig,
	key_store: &dyn KeyStorePort,
	canonical_uid: &str,
	password: &str,
	recovery: &[u8; RECOVERY_KEY_BYTES],
	state_db: &StateDb,
) -> Result<(CoreSecrets, ProfilePolicy), CoreError> {
	let device = match key_store.load_device_key(&config.profile_id)? {
		Some(bytes) => {
			let seed = Zeroizing::new(bytes);
			DeviceIdentity::from_seed_slice(&seed)?
		}
		None => {
			let generated = DeviceIdentity::generate();
			key_store.store_device_key(&config.profile_id, generated.seed_bytes())?;
			generated
		}
	};
	let ark = AccountRootKey::derive(canonical_uid, password)?;
	let recovery_keypair = derive_recovery_keypair(recovery);
	let recovery_pub_key = *recovery_keypair.public_key();
	let space_key = SpaceKey::generate();
	let meta = SpaceWrapMeta {
		space_id: DEFAULT_SPACE_ID,
		space_epoch: 0,
		created_ms: prepared.created_ms,
		space_key_id: space_key.key_id(),
	};
	let account_meta = AccountMeta {
		account_uid: canonical_uid.to_owned(),
		key_epoch: 0,
		ark_version: ARK_VERSION,
		created_ms: prepared.created_ms,
		recovery_pub_key_hex: recovery_pub_key_hex(recovery_keypair.public_key()),
	};
	let space_row = SpaceRow {
		space_id: DEFAULT_SPACE_ID.to_owned(),
		name: DEFAULT_SPACE_NAME.to_owned(),
		space_epoch: meta.space_epoch,
		space_key_id: meta.space_key_id,
		wrapped_by_account: wrap_with_account(&ark, &space_key, &meta)?,
		wrapped_by_recovery: wrap_with_recovery(recovery_keypair.public_key(), &space_key, &meta)?,
		created_ms: prepared.created_ms,
		updated_ms: prepared.created_ms,
	};
	let policy = policy::default_policy(&prepared.data_root);
	state_db.bootstrap_profile(
		&account_meta,
		&space_row,
		&policy::policy_to_kvs(&policy)?,
		prepared.created_ms,
	)?;
	let mut spaces = BTreeMap::new();
	spaces.insert(DEFAULT_SPACE_ID.to_owned(), space_key);
	Ok((
		CoreSecrets {
			device,
			ark,
			spaces,
			recovery_pub_key,
			account_key_epoch: 0,
		},
		policy,
	))
}

fn unlock_identity(
	prepared: &PreparedProfile,
	config: &CoreConfig,
	key_store: &dyn KeyStorePort,
	canonical_uid: &str,
	password: &str,
	state_db: &StateDb,
) -> Result<(CoreSecrets, ProfilePolicy), CoreError> {
	let device = load_device_identity(key_store, &config.profile_id)?;
	let meta = state_db.load_account_meta()?;
	if meta.account_uid != canonical_uid {
		return Err(CoreError::InvalidCredentials);
	}
	let recovery_pub_key = parse_recovery_pub_key_hex(&meta.recovery_pub_key_hex)?;
	let account_key_epoch = meta.key_epoch;
	let ark = AccountRootKey::derive(canonical_uid, password)?;
	let rows = load_space_rows(state_db)?;
	let mut spaces = BTreeMap::new();
	for row in &rows {
		let space_key = unwrap_with_account(&ark, &row.wrapped_by_account, &wrap_meta(row))?;
		spaces.insert(row.space_id.clone(), space_key);
	}
	let policy = policy::policy_from_kvs(&state_db.load_policy_kvs()?, &prepared.data_root)?;
	Ok((
		CoreSecrets {
			device,
			ark,
			spaces,
			recovery_pub_key,
			account_key_epoch,
		},
		policy,
	))
}

fn recover_identity(
	prepared: &PreparedProfile,
	config: &CoreConfig,
	key_store: &dyn KeyStorePort,
	canonical_uid: &str,
	recovery: &[u8; RECOVERY_KEY_BYTES],
	new_password: &str,
	state_db: &StateDb,
) -> Result<(CoreSecrets, ProfilePolicy), CoreError> {
	let device = load_device_identity(key_store, &config.profile_id)?;
	let meta = state_db.load_account_meta()?;
	if meta.account_uid != canonical_uid {
		return Err(CoreError::InvalidCredentials);
	}
	let keypair = derive_recovery_keypair(recovery);
	if recovery_pub_key_hex(keypair.public_key()) != meta.recovery_pub_key_hex {
		return Err(CoreError::RecoveryKeyInvalid);
	}
	let rows = load_space_rows(state_db)?;
	let mut keys = Vec::with_capacity(rows.len());
	for row in &rows {
		let space_key = unwrap_with_recovery(
			keypair.secret(),
			keypair.public_key(),
			&row.wrapped_by_recovery,
			&wrap_meta(row),
		)
		.map_err(|error| match error {
			CoreError::InvalidCredentials => CoreError::RecoveryKeyInvalid,
			other => other,
		})?;
		keys.push(space_key);
	}
	let ark = AccountRootKey::derive(canonical_uid, new_password)?;
	let mut updates = Vec::with_capacity(rows.len());
	for (row, space_key) in rows.iter().zip(keys.iter()) {
		let wrapped = wrap_with_account(&ark, space_key, &wrap_meta(row))?;
		updates.push((row.space_id.clone(), wrapped));
	}
	let new_epoch = meta.key_epoch.saturating_add(1);
	state_db.rewrap_spaces_account(new_epoch, ARK_VERSION, &updates, now_ms())?;
	let policy = policy::policy_from_kvs(&state_db.load_policy_kvs()?, &prepared.data_root)?;
	let spaces = rows
		.into_iter()
		.zip(keys)
		.map(|(row, space_key)| (row.space_id, space_key))
		.collect();
	Ok((
		CoreSecrets {
			device,
			ark,
			spaces,
			recovery_pub_key: *keypair.public_key(),
			account_key_epoch: new_epoch,
		},
		policy,
	))
}

/// Re-wrap every `SpaceKey` with `new_password` inside one state.db transaction.
pub(super) fn rotate_blocking(
	state_db: &StateDb,
	canonical_uid: &str,
	old_password: &str,
	new_password: &str,
) -> Result<(RotatePasswordOutcome, AccountRootKey), CoreError> {
	let meta = state_db.load_account_meta()?;
	if meta.account_uid != canonical_uid {
		return Err(CoreError::InvalidCredentials);
	}
	let old = canonicalize_password(old_password).map_err(|_| CoreError::InvalidCredentials)?;
	let ark_old = AccountRootKey::derive(canonical_uid, old.as_str())?;
	let rows = load_space_rows(state_db)?;
	let mut keys = Vec::with_capacity(rows.len());
	for row in &rows {
		let space_key = unwrap_with_account(&ark_old, &row.wrapped_by_account, &wrap_meta(row))
			.map_err(|_| CoreError::InvalidCredentials)?;
		keys.push(space_key);
	}
	let new = canonicalize_password(new_password).map_err(as_weak)?;
	validate_new_password(new.as_str(), canonical_uid)?;
	let ark_new = AccountRootKey::derive(canonical_uid, new.as_str())?;
	let mut updates = Vec::with_capacity(rows.len());
	for (row, space_key) in rows.iter().zip(keys.iter()) {
		let wrapped = wrap_with_account(&ark_new, space_key, &wrap_meta(row))?;
		updates.push((row.space_id.clone(), wrapped));
	}
	let new_epoch = meta.key_epoch.saturating_add(1);
	let rewrapped_spaces =
		state_db.rewrap_spaces_account(new_epoch, ARK_VERSION, &updates, now_ms())?;
	let outcome = RotatePasswordOutcome {
		account_key_epoch: new_epoch,
		rewrapped_spaces,
	};
	Ok((outcome, ark_new))
}

fn load_device_identity(
	key_store: &dyn KeyStorePort,
	profile_id: &str,
) -> Result<DeviceIdentity, CoreError> {
	let bytes =
		key_store
			.load_device_key(profile_id)?
			.ok_or_else(|| CoreError::DeviceKeyMissing {
				profile_id: profile_id.to_owned(),
			})?;
	let seed = Zeroizing::new(bytes);
	DeviceIdentity::from_seed_slice(&seed)
}

fn load_space_rows(state_db: &StateDb) -> Result<Vec<SpaceRow>, CoreError> {
	let rows = state_db.load_spaces()?;
	if rows.is_empty() {
		return Err(CoreError::CorruptData {
			reason: "state.db has no spaces rows".to_owned(),
		});
	}
	Ok(rows)
}

fn wrap_meta(row: &SpaceRow) -> SpaceWrapMeta<'_> {
	SpaceWrapMeta {
		space_id: &row.space_id,
		space_epoch: row.space_epoch,
		created_ms: row.created_ms,
		space_key_id: row.space_key_id,
	}
}
