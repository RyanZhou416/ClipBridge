//! Deterministic remote OpLog merge (§4.8.5).
//!
//! Every function runs inside the caller's `BEGIN IMMEDIATE` transaction and
//! never performs file or network I/O. Unknown entity types are preserved
//! verbatim; known types are AAD-checked, decoded and applied with Tombstone
//! Wins plus LWW pin semantics.

use rusqlite::{params, OptionalExtension, Transaction};

use super::clipboard::validate_upsert_body;
use crate::api::error::CoreError;
use crate::identity::space::SpaceKey;
use crate::store::{
	advance_watermark, apply_pending_pins, insert_oplog, release_item_representations, store_error,
	update_pin_fields,
};
use crate::sync::codec::{
	decode_op_body, ItemUpsertBody, OpBody, OpBodyEnvelope, ENTITY_ITEM_DELETE, ENTITY_ITEM_PIN,
	ENTITY_ITEM_UPSERT,
};
use crate::sync::merge::{check_origin_seq, lww_wins, SeqDecision};
use crate::sync::oplog::{decrypt_oplog_payload, OpAadMeta};
use crate::util::hlc::Hlc;

const ITEM_EXISTS_SQL: &str = "SELECT 1 FROM clipboard_items WHERE item_id = ?1";
const ITEM_PIN_SQL: &str = "SELECT is_deleted, pin_hlc_ts_ms, pin_hlc_counter, \
	 pin_origin_device_id FROM clipboard_items WHERE item_id = ?1 AND space_id = ?2";
const ITEM_DELETE_SQL: &str = "SELECT is_deleted, delete_hlc_ts_ms, delete_hlc_counter, \
	 delete_origin_device_id FROM clipboard_items WHERE item_id = ?1 AND space_id = ?2";
const MARK_DELETED_SQL: &str = "UPDATE clipboard_items SET is_deleted = 1, preview_text = NULL, \
	 preview_thumb_hash = NULL, search_text = NULL, pinned = 0, total_bytes = 0, \
	 delete_hlc_ts_ms = ?1, delete_hlc_counter = ?2, delete_origin_device_id = ?3, \
	 updated_ms = ?4 WHERE item_id = ?5";
const INSERT_SHELL_SQL: &str = "INSERT INTO clipboard_items (item_id, space_id, kind, \
	 origin_device_id, sort_ts_ms, total_bytes, preview_text, preview_thumb_hash, pinned, \
	 is_deleted, delete_hlc_ts_ms, delete_hlc_counter, delete_origin_device_id, search_text, \
	 created_hlc_ts_ms, created_hlc_counter, created_ms, updated_ms) \
	 VALUES (?1, ?2, 'text', ?3, ?4, 0, NULL, NULL, 0, 1, ?5, ?6, ?3, NULL, ?5, ?6, ?7, ?7)";
const INSERT_REMOTE_ITEM_SQL: &str = "INSERT INTO clipboard_items (item_id, space_id, kind, \
	 origin_device_id, sort_ts_ms, total_bytes, preview_text, search_text, created_hlc_ts_ms, \
	 created_hlc_counter, created_ms, updated_ms) \
	 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)";
const ENSURE_REMOTE_BLOB_SQL: &str = "INSERT INTO blobs (blake3_hex, size_bytes, origin, state, \
	 durable, ref_count, pending_gc, last_access_ms, created_ms, verified_groups) \
	 VALUES (?1, ?2, 'remote_cache', 'missing', 0, 0, 0, ?3, ?3, NULL) \
	 ON CONFLICT(blake3_hex) DO NOTHING";
const INSERT_REMOTE_REP_SQL: &str = "INSERT INTO item_representations (item_id, rep_index, mime, \
	 rel_name, blake3_hex, size_bytes) VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
const REFERENCE_BLOB_SQL: &str = "UPDATE blobs SET ref_count = ref_count + 1, pending_gc = 0, \
	 last_access_ms = ?1 WHERE blake3_hex = ?2";
const UPDATE_DELETE_HLC_SQL: &str = "UPDATE clipboard_items SET delete_hlc_ts_ms = ?1, \
	 delete_hlc_counter = ?2, delete_origin_device_id = ?3, updated_ms = ?4 WHERE item_id = ?5";

/// One incoming encrypted OpLog entry for deterministic apply.
pub struct RemoteOp<'a> {
	pub space_id: &'a str,
	pub space_key: &'a SpaceKey,
	pub origin_device_id: &'a str,
	pub origin_seq: u64,
	pub entity_type: &'a str,
	pub entity_id: &'a str,
	pub hlc: Hlc,
	pub payload_blob: &'a [u8],
	pub now_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteApplyOutcome {
	pub applied: bool,
	pub duplicate: bool,
}

/// Apply one remote encrypted op: validate continuity, decode/AAD check,
/// Tombstone Wins, LWW pin and pending-pin replay, then advance the remote
/// watermark. Unknown entity types are preserved untouched.
pub fn tx_apply_remote_op(
	tx: &Transaction<'_>,
	op: &RemoteOp<'_>,
) -> Result<RemoteApplyOutcome, CoreError> {
	let local_head = remote_origin_head(tx, op.space_id, op.origin_device_id)?;
	match check_origin_seq(local_head, op.origin_seq) {
		SeqDecision::Gap { expected, got } => {
			return Err(CoreError::InvalidArgument {
				reason: format!(
					"origin_seq gap for {}: expected {expected}, got {got}",
					op.origin_device_id
				),
			});
		}
		SeqDecision::Duplicate => {
			verify_duplicate_payload(tx, op)?;
			return Ok(RemoteApplyOutcome {
				applied: false,
				duplicate: true,
			});
		}
		SeqDecision::ApplyNext => {}
	}
	let body = decode_remote_body(op)?;
	insert_oplog(
		tx,
		op.space_id,
		op.origin_device_id,
		op.origin_seq,
		op.entity_type,
		op.entity_id,
		op.hlc,
		op.now_ms,
		op.payload_blob,
	)?;
	if let Some(envelope) = body {
		apply_remote_body(tx, op, envelope)?;
	}
	advance_watermark(
		tx,
		op.space_id,
		op.origin_device_id,
		op.origin_seq,
		op.hlc,
		op.now_ms,
	)?;
	Ok(RemoteApplyOutcome {
		applied: true,
		duplicate: false,
	})
}

/// Decrypt/decoded envelope for a known entity type; `Ok(None)` for an unknown
/// type that must be preserved verbatim.
fn decode_remote_body(op: &RemoteOp<'_>) -> Result<Option<OpBodyEnvelope>, CoreError> {
	let known = op.entity_type == ENTITY_ITEM_UPSERT
		|| op.entity_type == ENTITY_ITEM_PIN
		|| op.entity_type == ENTITY_ITEM_DELETE;
	if !known {
		return Ok(None);
	}
	let meta = OpAadMeta {
		space_id: op.space_id,
		space_key_id: op.space_key.key_id(),
		origin_device_id: op.origin_device_id,
		origin_seq: op.origin_seq,
		hlc: op.hlc,
	};
	let plaintext = decrypt_oplog_payload(op.space_key, &meta, op.payload_blob)?;
	let envelope = decode_op_body(&plaintext)?;
	if envelope.entity_type != op.entity_type || envelope.entity_id != op.entity_id {
		return Err(CoreError::CorruptData {
			reason: "oplog row metadata does not match the decrypted OpBody".to_owned(),
		});
	}
	let variant_ok = (op.entity_type == ENTITY_ITEM_UPSERT
		&& matches!(&envelope.body, OpBody::ItemUpsert(_)))
		|| (op.entity_type == ENTITY_ITEM_PIN && matches!(&envelope.body, OpBody::ItemPin { .. }))
		|| (op.entity_type == ENTITY_ITEM_DELETE && matches!(&envelope.body, OpBody::ItemDelete));
	if !variant_ok {
		return Err(CoreError::CorruptData {
			reason: "oplog entity_type does not match the decoded OpBody variant".to_owned(),
		});
	}
	Ok(Some(envelope))
}

fn apply_remote_body(
	tx: &Transaction<'_>,
	op: &RemoteOp<'_>,
	envelope: OpBodyEnvelope,
) -> Result<(), CoreError> {
	match envelope.body {
		OpBody::ItemUpsert(body) => apply_remote_upsert(tx, op, body),
		OpBody::ItemPin { pinned } => apply_remote_pin(tx, op, pinned),
		OpBody::ItemDelete => apply_remote_delete(tx, op),
		OpBody::Unknown { .. } => Ok(()),
	}
}

/// Create the projection for a first-seen upsert. An existing item (live or
/// tombstone) is left untouched: Tombstone Wins and first-creator-wins both
/// ignore the newcomer while its ciphertext is still retained.
fn apply_remote_upsert(
	tx: &Transaction<'_>,
	op: &RemoteOp<'_>,
	body: ItemUpsertBody,
) -> Result<(), CoreError> {
	validate_upsert_body(&body)?;
	let existing: Option<i64> = tx
		.query_row(ITEM_EXISTS_SQL, params![op.entity_id], |row| row.get(0))
		.optional()
		.map_err(|error| store_error("check remote upsert target", error))?;
	if existing.is_some() {
		return Ok(());
	}
	for representation in &body.representations {
		tx.execute(
			ENSURE_REMOTE_BLOB_SQL,
			params![
				representation.blake3_hex,
				representation.size_bytes as i64,
				op.now_ms,
			],
		)
		.map_err(|error| store_error("ensure remote blob row", error))?;
	}
	tx.execute(
		INSERT_REMOTE_ITEM_SQL,
		params![
			op.entity_id,
			op.space_id,
			body.kind.as_str(),
			op.origin_device_id,
			body.sort_ts_ms,
			body.total_bytes as i64,
			body.preview_text,
			body.search_text,
			op.hlc.ts_ms,
			i64::from(op.hlc.counter),
			op.now_ms,
			op.now_ms,
		],
	)
	.map_err(|error| store_error("insert remote clipboard item", error))?;
	for representation in &body.representations {
		tx.execute(
			INSERT_REMOTE_REP_SQL,
			params![
				op.entity_id,
				i64::from(representation.rep_index),
				representation.mime,
				representation.rel_name,
				representation.blake3_hex,
				representation.size_bytes as i64,
			],
		)
		.map_err(|error| store_error("insert remote representation", error))?;
		tx.execute(
			REFERENCE_BLOB_SQL,
			params![op.now_ms, representation.blake3_hex],
		)
		.map_err(|error| store_error("reference remote blob", error))?;
	}
	apply_pending_pins(tx, op.space_id, op.space_key, op.entity_id, op.now_ms)
}

fn apply_remote_pin(
	tx: &Transaction<'_>,
	op: &RemoteOp<'_>,
	pinned: bool,
) -> Result<(), CoreError> {
	let existing: Option<(i64, i64, i64, Option<String>)> = tx
		.query_row(ITEM_PIN_SQL, params![op.entity_id, op.space_id], |row| {
			Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
		})
		.optional()
		.map_err(|error| store_error("load item for remote pin", error))?;
	let Some((is_deleted, current_ts, current_counter, current_origin)) = existing else {
		return Ok(());
	};
	if is_deleted != 0 {
		return Ok(());
	}
	let current_counter = u32::try_from(current_counter).map_err(|_| CoreError::CorruptData {
		reason: "clipboard_items.pin_hlc_counter is negative".to_owned(),
	})?;
	let current_origin = current_origin.as_deref().unwrap_or("");
	if !lww_wins(
		Hlc::new(current_ts, current_counter),
		current_origin,
		op.hlc,
		op.origin_device_id,
	) {
		return Ok(());
	}
	update_pin_fields(
		tx,
		op.entity_id,
		pinned,
		op.hlc,
		op.origin_device_id,
		op.now_ms,
	)
}

fn apply_remote_delete(tx: &Transaction<'_>, op: &RemoteOp<'_>) -> Result<(), CoreError> {
	let existing: Option<(i64, i64, i64, Option<String>)> = tx
		.query_row(ITEM_DELETE_SQL, params![op.entity_id, op.space_id], |row| {
			Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
		})
		.optional()
		.map_err(|error| store_error("load item for remote delete", error))?;
	let Some((is_deleted, existing_ts, existing_counter, existing_origin)) = existing else {
		return insert_tombstone_shell(tx, op);
	};
	if is_deleted == 0 {
		release_item_representations(tx, op.entity_id)?;
		tx.execute(
			MARK_DELETED_SQL,
			params![
				op.hlc.ts_ms,
				i64::from(op.hlc.counter),
				op.origin_device_id,
				op.now_ms,
				op.entity_id,
			],
		)
		.map_err(|error| store_error("apply remote tombstone", error))?;
		return Ok(());
	}
	let existing_counter = u32::try_from(existing_counter).map_err(|_| CoreError::CorruptData {
		reason: "clipboard_items.delete_hlc_counter is negative".to_owned(),
	})?;
	let existing_origin = existing_origin.as_deref().unwrap_or("");
	if lww_wins(
		Hlc::new(existing_ts, existing_counter),
		existing_origin,
		op.hlc,
		op.origin_device_id,
	) {
		tx.execute(
			UPDATE_DELETE_HLC_SQL,
			params![
				op.hlc.ts_ms,
				i64::from(op.hlc.counter),
				op.origin_device_id,
				op.now_ms,
				op.entity_id,
			],
		)
		.map_err(|error| store_error("update tombstone delete HLC", error))?;
	}
	Ok(())
}

/// Create a minimal tombstone shell for an `item_delete` that beats any upsert
/// to a device that never saw the item (§4.7.4 C).
fn insert_tombstone_shell(tx: &Transaction<'_>, op: &RemoteOp<'_>) -> Result<(), CoreError> {
	tx.execute(
		INSERT_SHELL_SQL,
		params![
			op.entity_id,
			op.space_id,
			op.origin_device_id,
			op.hlc.ts_ms,
			op.hlc.ts_ms,
			i64::from(op.hlc.counter),
			op.now_ms,
		],
	)
	.map_err(|error| store_error("insert tombstone shell", error))?;
	Ok(())
}

fn remote_origin_head(
	tx: &Transaction<'_>,
	space_id: &str,
	origin_device_id: &str,
) -> Result<u64, CoreError> {
	let head: Option<i64> = tx
		.query_row(
			"SELECT max_origin_seq FROM sync_watermarks WHERE space_id = ?1 AND origin_device_id = ?2",
			params![space_id, origin_device_id],
			|row| row.get(0),
		)
		.optional()
		.map_err(|error| store_error("load remote origin head", error))?;
	u64::try_from(head.unwrap_or(0)).map_err(|_| CoreError::CorruptData {
		reason: "sync_watermarks.max_origin_seq is negative".to_owned(),
	})
}

fn verify_duplicate_payload(tx: &Transaction<'_>, op: &RemoteOp<'_>) -> Result<(), CoreError> {
	let existing: Option<Vec<u8>> = tx
		.query_row(
			"SELECT payload_blob FROM oplog WHERE space_id = ?1 AND origin_device_id = ?2 \
			 AND origin_seq = ?3",
			params![op.space_id, op.origin_device_id, op.origin_seq as i64],
			|row| row.get(0),
		)
		.optional()
		.map_err(|error| store_error("load duplicate oplog payload", error))?;
	if existing
		.as_deref()
		.is_some_and(|row| row != op.payload_blob)
	{
		return Err(CoreError::CorruptData {
			reason: format!(
				"duplicate origin_seq {} for {} has different ciphertext",
				op.origin_seq, op.origin_device_id
			),
		});
	}
	Ok(())
}
