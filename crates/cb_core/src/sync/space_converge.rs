//! Deterministic SpaceKey convergence and space table queries (§3.1.6 / §4.3.4).

use std::cmp::Ordering;

use rusqlite::{params, OptionalExtension, Transaction};

use crate::api::error::CoreError;
use crate::api::types::SpaceInfo;
use crate::identity::account::AccountRootKey;
use crate::identity::space::{
	unwrap_with_account, wrap_with_account, wrap_with_recovery, SpaceKey, SpaceWrapMeta,
};
use crate::store::db::SpaceRow;
use crate::sync::oplog::{rewrap_oplog_payload, OpAadMeta};
use crate::util::hash::bytes_to_hex;
use crate::util::hlc::Hlc;

/// Deterministic SpaceKey comparison key (§3.1.6). Ordering is "winner first":
/// `a > b` means `a` beats `b` — higher epoch, then earlier `created_ms`, then
/// lexicographically smaller `space_key_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceCompareKey {
	pub space_epoch: u64,
	pub created_ms: u64,
	pub space_key_id: [u8; 16],
}

impl Ord for SpaceCompareKey {
	fn cmp(&self, other: &Self) -> Ordering {
		self.space_epoch
			.cmp(&other.space_epoch)
			.then_with(|| other.created_ms.cmp(&self.created_ms))
			.then_with(|| other.space_key_id.cmp(&self.space_key_id))
	}
}

impl PartialOrd for SpaceCompareKey {
	fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
		Some(self.cmp(other))
	}
}

/// What a peer sends in `SpaceKeyOffer` (only the 73-byte account wrap).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceOfferInput {
	pub space_id: String,
	pub space_key_id: [u8; 16],
	pub space_epoch: u64,
	pub created_ms: u64,
	pub wrapped_by_account: Vec<u8>,
}

/// Result of applying a peer `SpaceKeyOffer` to local state.
#[derive(Debug)]
pub enum SpaceConvergeOutcome {
	Adopted {
		new_space_key: SpaceKey,
		space_info: SpaceInfo,
		rewrapped_ops: u32,
	},
	AlreadyMatching {
		space_info: SpaceInfo,
	},
	LocalNewer {
		local_info: SpaceInfo,
	},
	UnwrapFailed,
	KeyIdMismatch,
}

/// List all spaces for the control plane.
pub fn tx_list_spaces(tx: &Transaction<'_>) -> Result<Vec<SpaceInfo>, CoreError> {
	let mut stmt = tx
		.prepare("SELECT space_id, name, space_epoch, space_key_id, created_ms FROM spaces ORDER BY created_ms ASC, space_id ASC")
		.map_err(|e| db_error("prepare space list", e))?;
	let rows = stmt
		.query_map([], |row| {
			Ok((
				row.get::<_, String>(0)?,
				row.get::<_, String>(1)?,
				row.get::<_, i64>(2)?,
				row.get::<_, Vec<u8>>(3)?,
				row.get::<_, i64>(4)?,
			))
		})
		.map_err(|e| db_error("query spaces", e))?;
	let mut spaces = Vec::new();
	for row in rows {
		let (space_id, name, epoch, key_id, created_ms) =
			row.map_err(|e| db_error("read space row", e))?;
		let epoch = u64::try_from(epoch).map_err(|_| corrupt("spaces.space_epoch is negative"))?;
		spaces.push(space_info(
			&space_id,
			&name,
			epoch,
			fixed::<16>(key_id, "spaces.space_key_id")?,
			created_ms,
		));
	}
	Ok(spaces)
}

/// Read one `spaces` row into the `SpaceKeyOffer` payload.
pub fn tx_load_space_offer(
	tx: &Transaction<'_>,
	space_id: &str,
) -> Result<SpaceOfferInput, CoreError> {
	let row = tx_load_space_row(tx, space_id)?.ok_or_else(|| CoreError::NotFound {
		reason: format!("space {space_id} is not present in state.db"),
	})?;
	Ok(SpaceOfferInput {
		space_id: row.space_id,
		space_key_id: row.space_key_id,
		space_epoch: row.space_epoch,
		created_ms: u64::try_from(row.created_ms)
			.map_err(|_| corrupt("spaces.created_ms is negative"))?,
		wrapped_by_account: row.wrapped_by_account.to_vec(),
	})
}

/// Apply a peer's `SpaceKeyOffer` in the caller's single write transaction.
/// When the offer strictly wins, all local oplog rows are re-encrypted in
/// place (seq/HLC/projections untouched) and the `spaces` row is rewritten.
pub fn tx_converge_space_key(
	tx: &Transaction<'_>,
	offer: &SpaceOfferInput,
	current_space_key: &SpaceKey,
	ark: &AccountRootKey,
	recovery_pub_key: &[u8; 32],
	now_ms: i64,
) -> Result<SpaceConvergeOutcome, CoreError> {
	let local = tx_load_space_row(tx, &offer.space_id)?.ok_or_else(|| CoreError::NotFound {
		reason: format!("space {} is not present in state.db", offer.space_id),
	})?;
	let local_key = SpaceCompareKey {
		space_epoch: local.space_epoch,
		created_ms: u64::try_from(local.created_ms)
			.map_err(|_| corrupt("spaces.created_ms is negative"))?,
		space_key_id: local.space_key_id,
	};
	let offer_key = SpaceCompareKey {
		space_epoch: offer.space_epoch,
		created_ms: offer.created_ms,
		space_key_id: offer.space_key_id,
	};
	let local_info = space_info(
		&local.space_id,
		&local.name,
		local.space_epoch,
		local.space_key_id,
		local.created_ms,
	);
	match offer_key.cmp(&local_key) {
		Ordering::Less => Ok(SpaceConvergeOutcome::LocalNewer { local_info }),
		Ordering::Equal => {
			if current_space_key.key_id() == offer.space_key_id {
				Ok(SpaceConvergeOutcome::AlreadyMatching {
					space_info: local_info,
				})
			} else {
				Ok(SpaceConvergeOutcome::KeyIdMismatch)
			}
		}
		Ordering::Greater => {
			let created_ms =
				i64::try_from(offer.created_ms).map_err(|_| CoreError::InvalidArgument {
					reason: "offer.created_ms overflows i64".to_owned(),
				})?;
			let epoch_i64 =
				i64::try_from(offer.space_epoch).map_err(|_| CoreError::InvalidArgument {
					reason: "offer.space_epoch overflows i64".to_owned(),
				})?;
			let offer_meta = SpaceWrapMeta {
				space_id: &offer.space_id,
				space_epoch: offer.space_epoch,
				created_ms,
				space_key_id: offer.space_key_id,
			};
			let new_key = match unwrap_with_account(ark, &offer.wrapped_by_account, &offer_meta) {
				Ok(key) => key,
				Err(_) => return Ok(SpaceConvergeOutcome::UnwrapFailed),
			};
			let new_key_id = new_key.key_id();
			if new_key_id != offer.space_key_id {
				return Ok(SpaceConvergeOutcome::KeyIdMismatch);
			}
			let rewrapped_ops = tx_rewrap_space_oplog(tx, &local, current_space_key, &new_key)?;
			let new_meta = SpaceWrapMeta {
				space_id: &offer.space_id,
				space_epoch: offer.space_epoch,
				created_ms,
				space_key_id: new_key_id,
			};
			let wrapped_by_account = wrap_with_account(ark, &new_key, &new_meta)?;
			let wrapped_by_recovery = wrap_with_recovery(recovery_pub_key, &new_key, &new_meta)?;
			tx.execute(
				"UPDATE spaces SET space_key_id = ?2, space_epoch = ?3, created_ms = ?4, wrapped_by_account = ?5, wrapped_by_recovery = ?6, updated_ms = ?7 WHERE space_id = ?1",
				params![local.space_id, new_key_id.as_slice(), epoch_i64, created_ms, wrapped_by_account.as_slice(), wrapped_by_recovery.as_slice(), now_ms],
			)
			.map_err(|e| db_error("update converged space", e))?;
			Ok(SpaceConvergeOutcome::Adopted {
				new_space_key: new_key,
				space_info: space_info(
					&local.space_id,
					&local.name,
					offer.space_epoch,
					new_key_id,
					created_ms,
				),
				rewrapped_ops,
			})
		}
	}
}

fn space_info(
	space_id: &str,
	name: &str,
	space_epoch: u64,
	space_key_id: [u8; 16],
	created_ms: i64,
) -> SpaceInfo {
	SpaceInfo {
		space_id: space_id.to_owned(),
		name: name.to_owned(),
		space_epoch,
		space_key_id_hex: bytes_to_hex(&space_key_id),
		created_ms,
	}
}

fn tx_load_space_row(tx: &Transaction<'_>, space_id: &str) -> Result<Option<SpaceRow>, CoreError> {
	let row = tx
		.query_row(
			"SELECT space_id, name, space_epoch, space_key_id, wrapped_by_account, wrapped_by_recovery, created_ms, updated_ms FROM spaces WHERE space_id = ?1",
			params![space_id],
			|row| {
				Ok((
					row.get::<_, String>(0)?,
					row.get::<_, String>(1)?,
					row.get::<_, i64>(2)?,
					row.get::<_, Vec<u8>>(3)?,
					row.get::<_, Vec<u8>>(4)?,
					row.get::<_, Vec<u8>>(5)?,
					row.get::<_, i64>(6)?,
					row.get::<_, i64>(7)?,
				))
			},
		)
		.optional()
		.map_err(|e| db_error("load space", e))?;
	let Some((space_id, name, epoch, key_id, account, recovery, created_ms, updated_ms)) = row
	else {
		return Ok(None);
	};
	Ok(Some(SpaceRow {
		space_id,
		name,
		space_epoch: u64::try_from(epoch).map_err(|_| corrupt("spaces.space_epoch is negative"))?,
		space_key_id: fixed::<16>(key_id, "spaces.space_key_id")?,
		wrapped_by_account: fixed::<73>(account, "spaces.wrapped_by_account")?,
		wrapped_by_recovery: fixed::<105>(recovery, "spaces.wrapped_by_recovery")?,
		created_ms,
		updated_ms,
	}))
}

/// In-place re-encryption of every oplog row in the space, preserving seq/HLC.
fn tx_rewrap_space_oplog(
	tx: &Transaction<'_>,
	local: &SpaceRow,
	old_key: &SpaceKey,
	new_key: &SpaceKey,
) -> Result<u32, CoreError> {
	let rows: Vec<(i64, String, i64, i64, i64, Vec<u8>)> = {
		let mut stmt = tx
			.prepare("SELECT seq, origin_device_id, origin_seq, hlc_ts_ms, hlc_counter, payload_blob FROM oplog WHERE space_id = ?1 ORDER BY seq ASC")
			.map_err(|e| db_error("prepare oplog rewrap", e))?;
		let mapped = stmt
			.query_map(params![local.space_id], |row| {
				Ok((
					row.get::<_, i64>(0)?,
					row.get::<_, String>(1)?,
					row.get::<_, i64>(2)?,
					row.get::<_, i64>(3)?,
					row.get::<_, i64>(4)?,
					row.get::<_, Vec<u8>>(5)?,
				))
			})
			.map_err(|e| db_error("query oplog for rewrap", e))?;
		let mut out = Vec::new();
		for row in mapped {
			out.push(row.map_err(|e| db_error("read oplog row for rewrap", e))?);
		}
		out
	};
	let old_key_id = old_key.key_id();
	let new_key_id = new_key.key_id();
	let mut rewrapped = 0u32;
	for (seq, origin_device_id, origin_seq, hlc_ts_ms, hlc_counter, payload_blob) in rows {
		let origin_seq =
			u64::try_from(origin_seq).map_err(|_| corrupt("oplog.origin_seq is negative"))?;
		let hlc_counter =
			u32::try_from(hlc_counter).map_err(|_| corrupt("oplog.hlc_counter is out of range"))?;
		let hlc = Hlc::new(hlc_ts_ms, hlc_counter);
		let old_meta = OpAadMeta {
			space_id: &local.space_id,
			space_key_id: old_key_id,
			origin_device_id: &origin_device_id,
			origin_seq,
			hlc,
		};
		let new_meta = OpAadMeta {
			space_id: &local.space_id,
			space_key_id: new_key_id,
			origin_device_id: &origin_device_id,
			origin_seq,
			hlc,
		};
		let rewrapped_blob =
			rewrap_oplog_payload(old_key, &old_meta, new_key, &new_meta, &payload_blob)?;
		tx.execute(
			"UPDATE oplog SET payload_blob = ?1 WHERE seq = ?2",
			params![rewrapped_blob, seq],
		)
		.map_err(|e| db_error("update rewrapped oplog row", e))?;
		rewrapped = rewrapped.saturating_add(1);
	}
	Ok(rewrapped)
}

fn fixed<const N: usize>(bytes: Vec<u8>, field: &str) -> Result<[u8; N], CoreError> {
	bytes.try_into().map_err(|_| {
		corrupt(format!(
			"state.db column {field} has an unexpected blob length"
		))
	})
}

fn corrupt(reason: impl Into<String>) -> CoreError {
	CoreError::CorruptData {
		reason: reason.into(),
	}
}

fn db_error(context: &str, error: rusqlite::Error) -> CoreError {
	CoreError::Internal {
		reason: format!("state.db {context}: {error}"),
	}
}
