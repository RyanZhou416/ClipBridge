//! Local clipboard write transactions (§4.7.4). Every function runs inside the
//! `BEGIN IMMEDIATE` transaction supplied by [`super::db::StateDb::run_write_tx`];
//! no file I/O happens inside.

use rusqlite::{params, OptionalExtension, Transaction};

use super::{
	advance_watermark, ensure_local_blob, insert_oplog, insert_representation, next_origin_seq,
	release_item_representations, store_error, update_pin_fields,
};
use crate::api::clipboard_types::{DeleteOutcome, EvictOutcome, HistoryItem, ItemPinOutcome};
use crate::api::error::CoreError;
use crate::domain::clipboard::ValidatedIngest;
use crate::identity::space::SpaceKey;
use crate::sync::codec::{
	encode_op_body, ItemUpsertBody, OpBody, OpBodyEnvelope, OpRep, ENTITY_ITEM_DELETE,
	ENTITY_ITEM_PIN, ENTITY_ITEM_UPSERT,
};
use crate::sync::oplog::{encrypt_oplog_payload, OpAadMeta};
use crate::util::hlc::Hlc;

const INSERT_ITEM_SQL: &str = "INSERT INTO clipboard_items (item_id, space_id, kind, \
	 origin_device_id, sort_ts_ms, total_bytes, preview_text, search_text, created_hlc_ts_ms, \
	 created_hlc_counter, created_ms, updated_ms) \
	 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)";
const REFERENCE_BLOB_SQL: &str = "UPDATE blobs SET ref_count = ref_count + 1, pending_gc = 0, \
	 last_access_ms = ?1 WHERE blake3_hex = ?2";
const ITEM_PIN_SQL: &str = "SELECT pinned, is_deleted, pin_hlc_ts_ms, pin_hlc_counter \
	 FROM clipboard_items WHERE item_id = ?1 AND space_id = ?2";
const ITEM_DELETE_SQL: &str = "SELECT is_deleted, delete_hlc_ts_ms, delete_hlc_counter \
	 FROM clipboard_items WHERE item_id = ?1 AND space_id = ?2";
const MARK_DELETED_SQL: &str = "UPDATE clipboard_items SET is_deleted = 1, preview_text = NULL, \
	 preview_thumb_hash = NULL, search_text = NULL, pinned = 0, total_bytes = 0, \
	 delete_hlc_ts_ms = ?1, delete_hlc_counter = ?2, delete_origin_device_id = ?3, \
	 updated_ms = ?4 WHERE item_id = ?5";
const LIVE_ITEM_SQL: &str = "SELECT 1 FROM clipboard_items WHERE item_id = ?1 AND is_deleted = 0";
const EVICT_CANDIDATES_SQL: &str = "SELECT DISTINCT b.blake3_hex, b.size_bytes, b.origin, \
	 b.state, b.ref_count FROM item_representations AS ir JOIN blobs AS b \
	 ON b.blake3_hex = ir.blake3_hex WHERE ir.item_id = ?1";
const EVICT_BLOB_SQL: &str =
	"UPDATE blobs SET state = 'missing', durable = 0, verified_groups = NULL \
	 WHERE blake3_hex = ?1";

/// Local write context: one space key plus the allocated HLC/time of a local
/// op. Shared by ingest, pin and delete.
pub struct LocalIngestWrite<'a> {
	pub hlc: Hlc,
	pub space_id: &'a str,
	pub space_key: &'a SpaceKey,
	pub origin_device_id: &'a str,
	pub now_ms: i64,
}

/// Build, encrypt and persist one local op, then advance the local watermark.
fn write_local_op(
	tx: &Transaction<'_>,
	local: &LocalIngestWrite<'_>,
	entity_type: &str,
	entity_id: &str,
	body: OpBody,
) -> Result<u64, CoreError> {
	let origin_seq = next_origin_seq(tx, local.space_id, local.origin_device_id)?;
	let envelope = OpBodyEnvelope {
		entity_type: entity_type.to_owned(),
		entity_id: entity_id.to_owned(),
		body,
	};
	let plaintext = encode_op_body(&envelope)?;
	let meta = OpAadMeta {
		space_id: local.space_id,
		space_key_id: local.space_key.key_id(),
		origin_device_id: local.origin_device_id,
		origin_seq,
		hlc: local.hlc,
	};
	let payload_blob = encrypt_oplog_payload(local.space_key, &meta, &plaintext)?;
	insert_oplog(
		tx,
		local.space_id,
		local.origin_device_id,
		origin_seq,
		entity_type,
		entity_id,
		local.hlc,
		local.now_ms,
		&payload_blob,
	)?;
	advance_watermark(
		tx,
		local.space_id,
		local.origin_device_id,
		origin_seq,
		local.hlc,
		local.now_ms,
	)?;
	Ok(origin_seq)
}

/// Create a local clipboard item from validated ingest metadata in one
/// transaction: blobs promoted to `local_source`, item + representations,
/// reference counts, `item_upsert` op, watermark and FTS via trigger (§4.7.4 A).
#[allow(clippy::too_many_arguments)]
pub fn tx_ingest_local_item(
	tx: &Transaction<'_>,
	space_id: &str,
	space_key: &SpaceKey,
	origin_device_id: &str,
	hlc: Hlc,
	now_ms: i64,
	item_id: &str,
	validated_meta: &ValidatedIngest,
) -> Result<HistoryItem, CoreError> {
	let local = LocalIngestWrite {
		hlc,
		space_id,
		space_key,
		origin_device_id,
		now_ms,
	};
	for representation in &validated_meta.representations {
		ensure_local_blob(tx, representation, now_ms)?;
	}
	tx.execute(
		INSERT_ITEM_SQL,
		params![
			item_id,
			space_id,
			validated_meta.kind.as_str(),
			origin_device_id,
			now_ms,
			validated_meta.total_bytes as i64,
			validated_meta.preview_text,
			validated_meta.search_text,
			hlc.ts_ms,
			i64::from(hlc.counter),
			now_ms,
			now_ms,
		],
	)
	.map_err(|error| store_error("insert clipboard item", error))?;
	for representation in &validated_meta.representations {
		insert_representation(tx, item_id, representation)?;
		tx.execute(
			REFERENCE_BLOB_SQL,
			params![now_ms, representation.blake3_hex],
		)
		.map_err(|error| store_error("reference ingested blob", error))?;
	}
	let body = OpBody::ItemUpsert(ItemUpsertBody {
		kind: validated_meta.kind,
		sort_ts_ms: now_ms,
		total_bytes: validated_meta.total_bytes,
		preview_text: validated_meta.preview_text.clone(),
		search_text: validated_meta.search_text.clone(),
		representations: validated_meta
			.representations
			.iter()
			.map(|representation| OpRep {
				rep_index: representation.rep_index,
				mime: representation.mime.clone(),
				rel_name: representation.rel_name.clone(),
				blake3_hex: representation.blake3_hex.clone(),
				size_bytes: representation.size_bytes,
			})
			.collect(),
	});
	write_local_op(tx, &local, ENTITY_ITEM_UPSERT, item_id, body)?;
	super::clipboard_read::tx_get_item(tx, item_id)?.ok_or_else(|| CoreError::Internal {
		reason: "ingested clipboard item is missing inside its own transaction".to_owned(),
	})
}

/// Pin or unpin a live item with LWW metadata. Only a real state change writes
/// an `item_pin` op; `search_text` is never touched (no FTS trigger).
#[allow(clippy::too_many_arguments)]
pub fn tx_set_item_pinned(
	tx: &Transaction<'_>,
	space_id: &str,
	space_key: &SpaceKey,
	origin_device_id: &str,
	hlc: Hlc,
	now_ms: i64,
	item_id: &str,
	pinned: bool,
) -> Result<(ItemPinOutcome, Option<HistoryItem>), CoreError> {
	let existing: Option<(i64, i64, i64, i64)> = tx
		.query_row(ITEM_PIN_SQL, params![item_id, space_id], |row| {
			Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
		})
		.optional()
		.map_err(|error| store_error("load item for pin", error))?;
	let Some((current_pinned, is_deleted, current_ts, current_counter)) = existing else {
		return Err(CoreError::ItemNotFound {
			item_id: item_id.to_owned(),
		});
	};
	let current_counter = u32::try_from(current_counter).map_err(|_| CoreError::CorruptData {
		reason: "clipboard_items.pin_hlc_counter is negative".to_owned(),
	})?;
	if is_deleted != 0 {
		return Err(CoreError::ItemNotFound {
			item_id: item_id.to_owned(),
		});
	}
	let wanted = if pinned { 1i64 } else { 0i64 };
	if current_pinned == wanted {
		return Ok((
			ItemPinOutcome {
				item_id: item_id.to_owned(),
				pinned,
				changed: false,
				pin_hlc_ts_ms: current_ts,
				pin_hlc_counter: current_counter,
			},
			None,
		));
	}
	update_pin_fields(tx, item_id, pinned, hlc, origin_device_id, now_ms)?;
	let local = LocalIngestWrite {
		hlc,
		space_id,
		space_key,
		origin_device_id,
		now_ms,
	};
	write_local_op(
		tx,
		&local,
		ENTITY_ITEM_PIN,
		item_id,
		OpBody::ItemPin { pinned },
	)?;
	let item = super::clipboard_read::tx_get_item(tx, item_id)?;
	Ok((
		ItemPinOutcome {
			item_id: item_id.to_owned(),
			pinned,
			changed: true,
			pin_hlc_ts_ms: hlc.ts_ms,
			pin_hlc_counter: hlc.counter,
		},
		item,
	))
}

/// Delete a live item: release representations/references, write the syncable
/// tombstone, clear FTS via the `search_text = NULL` trigger, and record an
/// `item_delete` op (§4.7.4 C). Already-deleted items are idempotent.
pub fn tx_delete_item(
	tx: &Transaction<'_>,
	space_id: &str,
	space_key: &SpaceKey,
	origin_device_id: &str,
	hlc: Hlc,
	now_ms: i64,
	item_id: &str,
) -> Result<DeleteOutcome, CoreError> {
	let existing: Option<(i64, i64, i64)> = tx
		.query_row(ITEM_DELETE_SQL, params![item_id, space_id], |row| {
			Ok((row.get(0)?, row.get(1)?, row.get(2)?))
		})
		.optional()
		.map_err(|error| store_error("load item for delete", error))?;
	let Some((is_deleted, existing_ts, existing_counter)) = existing else {
		return Err(CoreError::ItemNotFound {
			item_id: item_id.to_owned(),
		});
	};
	if is_deleted != 0 {
		let existing_counter =
			u32::try_from(existing_counter).map_err(|_| CoreError::CorruptData {
				reason: "clipboard_items.delete_hlc_counter is negative".to_owned(),
			})?;
		return Ok(DeleteOutcome {
			item_id: item_id.to_owned(),
			already_deleted: true,
			tombstone_hlc_ts_ms: existing_ts,
			tombstone_hlc_counter: existing_counter,
			released_blob_count: 0,
		});
	}
	let released = release_item_representations(tx, item_id)?;
	tx.execute(
		MARK_DELETED_SQL,
		params![
			hlc.ts_ms,
			i64::from(hlc.counter),
			origin_device_id,
			now_ms,
			item_id,
		],
	)
	.map_err(|error| store_error("write item tombstone", error))?;
	let local = LocalIngestWrite {
		hlc,
		space_id,
		space_key,
		origin_device_id,
		now_ms,
	};
	write_local_op(tx, &local, ENTITY_ITEM_DELETE, item_id, OpBody::ItemDelete)?;
	Ok(DeleteOutcome {
		item_id: item_id.to_owned(),
		already_deleted: false,
		tombstone_hlc_ts_ms: hlc.ts_ms,
		tombstone_hlc_counter: hlc.counter,
		released_blob_count: released,
	})
}

/// Clear only this item's unshared `remote_cache` blobs by marking them
/// `missing`; returns the hashes whose files the caller must delete outside
/// the transaction (§4.7.5). No OpLog entry is written.
pub fn tx_evict_item_local_cache(
	tx: &Transaction<'_>,
	item_id: &str,
	is_leased: impl Fn(&str) -> bool,
) -> Result<(EvictOutcome, Vec<String>), CoreError> {
	let live: Option<i64> = tx
		.query_row(LIVE_ITEM_SQL, params![item_id], |row| row.get(0))
		.optional()
		.map_err(|error| store_error("load item for cache eviction", error))?;
	if live.is_none() {
		return Err(CoreError::ItemNotFound {
			item_id: item_id.to_owned(),
		});
	}
	let candidates: Vec<(String, i64, String, String, i64)> = {
		let mut stmt = tx
			.prepare(EVICT_CANDIDATES_SQL)
			.map_err(|error| store_error("prepare cache eviction", error))?;
		let rows = stmt
			.query_map(params![item_id], |row| {
				Ok((
					row.get(0)?,
					row.get(1)?,
					row.get(2)?,
					row.get(3)?,
					row.get(4)?,
				))
			})
			.map_err(|error| store_error("query cache eviction candidates", error))?;
		let mut out = Vec::new();
		for row in rows {
			out.push(row.map_err(|error| store_error("read eviction candidate", error))?);
		}
		out
	};
	let mut outcome = EvictOutcome {
		item_id: item_id.to_owned(),
		evicted_blobs: 0,
		skipped_shared_blobs: 0,
		skipped_leased_blobs: 0,
		skipped_local_source: 0,
		freed_bytes: 0,
	};
	let mut files = Vec::new();
	for (blake3_hex, size_bytes, origin, state, ref_count) in candidates {
		if origin == "local_source" {
			outcome.skipped_local_source += 1;
			continue;
		}
		if state != "complete" {
			continue;
		}
		if ref_count > 1 {
			outcome.skipped_shared_blobs += 1;
			continue;
		}
		if is_leased(&blake3_hex) {
			outcome.skipped_leased_blobs += 1;
			continue;
		}
		let changed = tx
			.execute(EVICT_BLOB_SQL, params![blake3_hex])
			.map_err(|error| store_error("evict blob cache row", error))?;
		if changed > 0 {
			outcome.evicted_blobs += 1;
			outcome.freed_bytes = outcome
				.freed_bytes
				.saturating_add(u64::try_from(size_bytes).unwrap_or(0));
			files.push(blake3_hex);
		}
	}
	Ok((outcome, files))
}
