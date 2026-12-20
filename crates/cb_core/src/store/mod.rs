use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, OptionalExtension, Transaction};

use crate::api::clipboard_types::{
	HistoryItem, ItemKind, LocalRepresentation, RepresentationInfo, RepresentationState,
};
use crate::api::error::CoreError;
use crate::identity::space::SpaceKey;
use crate::sync::codec::{decode_op_body, OpBody};
use crate::sync::merge::lww_wins;
use crate::sync::oplog::{decrypt_oplog_payload, format_op_id, OpAadMeta};
use crate::util::hlc::Hlc;

pub use crate::util::path::{create_staging, write_atomic};
pub mod blobs;
pub mod clipboard_read;
pub mod clipboard_write;
pub mod db;
pub mod exports;
pub mod profiles;
pub mod schema;

pub use self::db::{
	is_reserved_policy_key, AccountMeta, SpaceRow, StateDb, ACCOUNT_ARK_VERSION_KEY,
	ACCOUNT_CREATED_MS_KEY, ACCOUNT_KEY_EPOCH_KEY, ACCOUNT_RECOVERY_PUB_KEY, ACCOUNT_UID_KEY,
};

pub(crate) const BLOB_HEX_LEN: usize = 64;
/// Shared `SELECT` list for a clipboard item head (always aliased as `ci`).
pub(crate) const HEAD_COLUMNS: &str = "ci.item_id, ci.space_id, ci.kind, ci.origin_device_id, \
	 ci.sort_ts_ms, ci.total_bytes, ci.preview_text, ci.preview_thumb_hash, ci.pinned, \
	 ci.created_ms";

// ---------------------------------------------------------------------------
// Shared blob/file helpers
// ---------------------------------------------------------------------------

/// Total bytes of every blob file under `<profile>/blobs/<xx>/<hash>`.
pub(crate) fn scan_cached_bytes(blobs_dir: &Path) -> Result<u64, CoreError> {
	fn scan_dir(dir: &Path) -> Result<u64, CoreError> {
		let mut total = 0u64;
		for entry in fs::read_dir(dir)
			.map_err(|error| CoreError::io(format!("scan blob cache {}", dir.display()), error))?
		{
			let entry = entry.map_err(|error| {
				CoreError::io(format!("scan blob cache {}", dir.display()), error)
			})?;
			let path = entry.path();
			let file_type = entry.file_type().map_err(|error| {
				CoreError::io(format!("scan blob shard {}", path.display()), error)
			})?;
			if file_type.is_dir() {
				total = total.saturating_add(scan_dir(&path)?);
			} else if file_type.is_file()
				&& path
					.file_name()
					.and_then(|name| name.to_str())
					.is_some_and(is_blob_file_name)
			{
				let metadata = entry.metadata().map_err(|error| {
					CoreError::io(format!("scan blob entry {}", path.display()), error)
				})?;
				total = total.saturating_add(metadata.len());
			}
		}
		Ok(total)
	}
	scan_dir(blobs_dir)
}

pub(crate) fn is_blob_file_name(name: &str) -> bool {
	name.len() == BLOB_HEX_LEN
		&& name
			.bytes()
			.all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn is_staging_temp_file_name(name: &str) -> bool {
	name.ends_with(".tmp") || name.contains(".tmp.")
}

pub(crate) fn mtime_ms(metadata: &fs::Metadata) -> Option<i64> {
	let modified = metadata.modified().ok()?;
	let elapsed = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
	i64::try_from(elapsed.as_millis()).ok()
}

/// Removes a temporary file on drop unless [`TempFileGuard::disarm`] is called.
pub(crate) struct TempFileGuard {
	path: PathBuf,
	armed: bool,
}

impl TempFileGuard {
	pub(crate) fn new(path: PathBuf) -> Self {
		Self { path, armed: true }
	}

	pub(crate) fn disarm(&mut self) {
		self.armed = false;
	}
}

impl Drop for TempFileGuard {
	fn drop(&mut self) {
		if self.armed {
			let _ = fs::remove_file(&self.path);
		}
	}
}

// ---------------------------------------------------------------------------
// Shared clipboard row helpers
// ---------------------------------------------------------------------------

/// Raw columns of one `clipboard_items` row before kind/width conversion.
pub(crate) struct ItemHead {
	pub item_id: String,
	pub space_id: String,
	pub kind: String,
	pub origin_device_id: String,
	pub sort_ts_ms: i64,
	pub total_bytes: i64,
	pub preview_text: Option<String>,
	pub preview_thumb_hash: Option<String>,
	pub pinned: i64,
	pub created_ms: i64,
}

impl ItemHead {
	pub(crate) fn into_item(
		self,
		representations: Vec<RepresentationInfo>,
	) -> Result<HistoryItem, CoreError> {
		let kind = ItemKind::parse(&self.kind).ok_or_else(|| CoreError::CorruptData {
			reason: format!("clipboard_items.kind is not a known kind: {}", self.kind),
		})?;
		let total_bytes = u64::try_from(self.total_bytes).map_err(|_| CoreError::CorruptData {
			reason: "clipboard_items.total_bytes is negative".to_owned(),
		})?;
		Ok(HistoryItem {
			item_id: self.item_id,
			space_id: self.space_id,
			kind,
			origin_device_id: self.origin_device_id,
			sort_ts_ms: self.sort_ts_ms,
			total_bytes,
			preview_text: self.preview_text,
			preview_thumb_hash: self.preview_thumb_hash,
			pinned: self.pinned != 0,
			representations,
			created_ms: self.created_ms,
		})
	}
}

pub(crate) fn map_head(row: &rusqlite::Row<'_>) -> rusqlite::Result<ItemHead> {
	Ok(ItemHead {
		item_id: row.get(0)?,
		space_id: row.get(1)?,
		kind: row.get(2)?,
		origin_device_id: row.get(3)?,
		sort_ts_ms: row.get(4)?,
		total_bytes: row.get(5)?,
		preview_text: row.get(6)?,
		preview_thumb_hash: row.get(7)?,
		pinned: row.get(8)?,
		created_ms: row.get(9)?,
	})
}

/// Batch-load representations for many items, grouped by `item_id`, ordered by
/// `rep_index` within each item (never N+1).
pub(crate) fn load_representations(
	tx: &Transaction<'_>,
	item_ids: &[String],
) -> Result<HashMap<String, Vec<RepresentationInfo>>, CoreError> {
	if item_ids.is_empty() {
		return Ok(HashMap::new());
	}
	let placeholders = vec!["?"; item_ids.len()].join(",");
	let sql = format!(
		"SELECT ir.item_id, ir.rep_index, ir.mime, ir.rel_name, ir.blake3_hex, ir.size_bytes, b.state \
		 FROM item_representations AS ir JOIN blobs AS b ON b.blake3_hex = ir.blake3_hex \
		 WHERE ir.item_id IN ({placeholders}) ORDER BY ir.item_id ASC, ir.rep_index ASC"
	);
	let mut stmt = tx
		.prepare(&sql)
		.map_err(|error| store_error("prepare representation batch", error))?;
	let rows = stmt
		.query_map(rusqlite::params_from_iter(item_ids.iter()), |row| {
			Ok((
				row.get::<_, String>(0)?,
				row.get::<_, i64>(1)?,
				row.get::<_, String>(2)?,
				row.get::<_, Option<String>>(3)?,
				row.get::<_, String>(4)?,
				row.get::<_, i64>(5)?,
				row.get::<_, String>(6)?,
			))
		})
		.map_err(|error| store_error("query representations", error))?;
	let mut grouped: HashMap<String, Vec<RepresentationInfo>> = HashMap::new();
	for row in rows {
		let (item_id, rep_index, mime, rel_name, blake3_hex, size_bytes, state) =
			row.map_err(|error| store_error("read representation row", error))?;
		let rep_index = u32::try_from(rep_index).map_err(|_| CoreError::CorruptData {
			reason: "item_representations.rep_index is negative".to_owned(),
		})?;
		let size_bytes = u64::try_from(size_bytes).map_err(|_| CoreError::CorruptData {
			reason: "item_representations.size_bytes is negative".to_owned(),
		})?;
		grouped
			.entry(item_id)
			.or_default()
			.push(RepresentationInfo {
				rep_index,
				mime,
				rel_name,
				blake3_hex,
				size_bytes,
				state: RepresentationState::from_blob_state(&state),
			});
	}
	Ok(grouped)
}

// ---------------------------------------------------------------------------
// Shared clipboard write helpers
// ---------------------------------------------------------------------------

pub(crate) fn next_origin_seq(
	tx: &Transaction<'_>,
	space_id: &str,
	origin_device_id: &str,
) -> Result<u64, CoreError> {
	let current: Option<i64> = tx
		.query_row(
			"SELECT max_origin_seq FROM sync_watermarks WHERE space_id = ?1 AND origin_device_id = ?2",
			params![space_id, origin_device_id],
			|row| row.get(0),
		)
		.optional()
		.map_err(|error| store_error("load local origin seq", error))?;
	let next = current.unwrap_or(0).saturating_add(1);
	u64::try_from(next).map_err(|_| CoreError::CorruptData {
		reason: "sync_watermarks.max_origin_seq is negative".to_owned(),
	})
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_oplog(
	tx: &Transaction<'_>,
	space_id: &str,
	origin_device_id: &str,
	origin_seq: u64,
	entity_type: &str,
	entity_id: &str,
	hlc: Hlc,
	now_ms: i64,
	payload_blob: &[u8],
) -> Result<(), CoreError> {
	let op_id = format_op_id(origin_device_id, origin_seq);
	tx.execute(
		"INSERT INTO oplog (op_id, space_id, origin_device_id, origin_seq, entity_type, entity_id, hlc_ts_ms, hlc_counter, created_ms, payload_blob) \
		 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
		params![
			op_id,
			space_id,
			origin_device_id,
			origin_seq as i64,
			entity_type,
			entity_id,
			hlc.ts_ms,
			i64::from(hlc.counter),
			now_ms,
			payload_blob,
		],
	)
	.map_err(|error| store_error("insert oplog row", error))?;
	Ok(())
}

pub(crate) fn advance_watermark(
	tx: &Transaction<'_>,
	space_id: &str,
	origin_device_id: &str,
	origin_seq: u64,
	hlc: Hlc,
	now_ms: i64,
) -> Result<(), CoreError> {
	tx.execute(
		"INSERT INTO sync_watermarks (space_id, origin_device_id, max_origin_seq, hlc_ts_ms, hlc_counter, updated_ms) \
		 VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
		 ON CONFLICT(space_id, origin_device_id) DO UPDATE SET \
		   max_origin_seq = CASE WHEN excluded.max_origin_seq > sync_watermarks.max_origin_seq \
		     THEN excluded.max_origin_seq ELSE sync_watermarks.max_origin_seq END, \
		   hlc_ts_ms = CASE WHEN (excluded.hlc_ts_ms, excluded.hlc_counter) > (sync_watermarks.hlc_ts_ms, sync_watermarks.hlc_counter) \
		     THEN excluded.hlc_ts_ms ELSE sync_watermarks.hlc_ts_ms END, \
		   hlc_counter = CASE WHEN (excluded.hlc_ts_ms, excluded.hlc_counter) > (sync_watermarks.hlc_ts_ms, sync_watermarks.hlc_counter) \
		     THEN excluded.hlc_counter ELSE sync_watermarks.hlc_counter END, \
		   updated_ms = excluded.updated_ms",
		params![
			space_id,
			origin_device_id,
			origin_seq as i64,
			hlc.ts_ms,
			i64::from(hlc.counter),
			now_ms,
		],
	)
	.map_err(|error| store_error("advance sync watermark", error))?;
	Ok(())
}

pub(crate) fn insert_representation(
	tx: &Transaction<'_>,
	item_id: &str,
	representation: &LocalRepresentation,
) -> Result<(), CoreError> {
	tx.execute(
		"INSERT INTO item_representations (item_id, rep_index, mime, rel_name, blake3_hex, size_bytes) \
		 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
		params![
			item_id,
			i64::from(representation.rep_index),
			representation.mime,
			representation.rel_name,
			representation.blake3_hex,
			representation.size_bytes as i64,
		],
	)
	.map_err(|error| store_error("insert item representation", error))?;
	Ok(())
}

/// Ensure a local ingest blob is `complete`, `durable` and `local_source`,
/// promoting an existing `remote_cache` row in place.
pub(crate) fn ensure_local_blob(
	tx: &Transaction<'_>,
	representation: &LocalRepresentation,
	now_ms: i64,
) -> Result<(), CoreError> {
	tx.execute(
		"INSERT INTO blobs (blake3_hex, size_bytes, origin, state, durable, ref_count, pending_gc, last_access_ms, created_ms, verified_groups) \
		 VALUES (?1, ?2, 'local_source', 'complete', 1, 0, 0, ?3, ?3, NULL) \
		 ON CONFLICT(blake3_hex) DO UPDATE SET origin = 'local_source', state = 'complete', \
		   durable = 1, size_bytes = excluded.size_bytes, verified_groups = NULL, \
		   last_access_ms = excluded.last_access_ms",
		params![
			representation.blake3_hex,
			representation.size_bytes as i64,
			now_ms,
		],
	)
	.map_err(|error| store_error("ensure local blob row", error))?;
	Ok(())
}

/// Delete every representation of an item and release each blob reference.
/// Returns the count of distinct blobs whose reference was released.
pub(crate) fn release_item_representations(
	tx: &Transaction<'_>,
	item_id: &str,
) -> Result<u32, CoreError> {
	let hashes: Vec<String> = {
		let mut stmt = tx
			.prepare(
				"SELECT blake3_hex FROM item_representations WHERE item_id = ?1 \
				 ORDER BY rep_index ASC",
			)
			.map_err(|error| store_error("prepare representation release", error))?;
		let rows = stmt
			.query_map(params![item_id], |row| row.get::<_, String>(0))
			.map_err(|error| store_error("query representations to release", error))?;
		let mut out = Vec::new();
		for row in rows {
			out.push(row.map_err(|error| store_error("read representation to release", error))?);
		}
		out
	};
	tx.execute(
		"DELETE FROM item_representations WHERE item_id = ?1",
		params![item_id],
	)
	.map_err(|error| store_error("delete item representations", error))?;
	let mut released = std::collections::HashSet::new();
	for hash in &hashes {
		let changed = tx
			.execute(
				"UPDATE blobs SET ref_count = ref_count - 1, \
				 pending_gc = CASE WHEN ref_count - 1 = 0 THEN 1 ELSE pending_gc END \
				 WHERE blake3_hex = ?1 AND ref_count > 0",
				params![hash],
			)
			.map_err(|error| store_error("release blob reference", error))?;
		if changed > 0 {
			released.insert(hash.clone());
		}
	}
	Ok(u32::try_from(released.len()).unwrap_or(u32::MAX))
}

/// Update only pin metadata. `search_text` is deliberately absent from the
/// `SET` list, so the FTS5 trigger is never fired (§4.7.4 B / §4.7.6).
pub(crate) fn update_pin_fields(
	tx: &Transaction<'_>,
	item_id: &str,
	pinned: bool,
	hlc: Hlc,
	origin_device_id: &str,
	now_ms: i64,
) -> Result<(), CoreError> {
	tx.execute(
		"UPDATE clipboard_items SET pinned = ?1, pin_hlc_ts_ms = ?2, pin_hlc_counter = ?3, \
		 pin_origin_device_id = ?4, updated_ms = ?5 WHERE item_id = ?6 AND is_deleted = 0",
		params![
			if pinned { 1i64 } else { 0i64 },
			hlc.ts_ms,
			i64::from(hlc.counter),
			origin_device_id,
			now_ms,
			item_id,
		],
	)
	.map_err(|error| store_error("update item pin fields", error))?;
	Ok(())
}

/// Replay the LWW-winning `item_pin` op already stored locally for this item
/// (cross-origin out-of-order upsert). Decryption failures are skipped; the
/// stored ciphertext stays untouched.
pub(crate) fn apply_pending_pins(
	tx: &Transaction<'_>,
	space_id: &str,
	space_key: &SpaceKey,
	item_id: &str,
	now_ms: i64,
) -> Result<(), CoreError> {
	let rows: Vec<(String, i64, i64, i64, Vec<u8>)> = {
		let mut stmt = tx
			.prepare(
				"SELECT origin_device_id, origin_seq, hlc_ts_ms, hlc_counter, payload_blob \
				 FROM oplog WHERE space_id = ?1 AND entity_id = ?2 AND entity_type = 'item_pin' \
				 ORDER BY hlc_ts_ms ASC, hlc_counter ASC, origin_device_id ASC",
			)
			.map_err(|error| store_error("prepare pending pin scan", error))?;
		let rows = stmt
			.query_map(params![space_id, item_id], |row| {
				Ok((
					row.get(0)?,
					row.get(1)?,
					row.get(2)?,
					row.get(3)?,
					row.get(4)?,
				))
			})
			.map_err(|error| store_error("scan pending pins", error))?;
		let mut out = Vec::new();
		for row in rows {
			out.push(row.map_err(|error| store_error("read pending pin", error))?);
		}
		out
	};
	let mut winner: Option<(Hlc, String, bool)> = None;
	for (origin_device_id, origin_seq, hlc_ts_ms, hlc_counter, payload_blob) in rows {
		let (Ok(origin_seq), Ok(hlc_counter)) =
			(u64::try_from(origin_seq), u32::try_from(hlc_counter))
		else {
			continue;
		};
		let hlc = Hlc::new(hlc_ts_ms, hlc_counter);
		let meta = OpAadMeta {
			space_id,
			space_key_id: space_key.key_id(),
			origin_device_id: &origin_device_id,
			origin_seq,
			hlc,
		};
		let Ok(plaintext) = decrypt_oplog_payload(space_key, &meta, &payload_blob) else {
			continue;
		};
		let Ok(envelope) = decode_op_body(&plaintext) else {
			continue;
		};
		let OpBody::ItemPin { pinned } = envelope.body else {
			continue;
		};
		let replace = match &winner {
			None => true,
			Some((winner_hlc, winner_origin, _)) => {
				lww_wins(*winner_hlc, winner_origin, hlc, &origin_device_id)
			}
		};
		if replace {
			winner = Some((hlc, origin_device_id, pinned));
		}
	}
	let Some((pin_hlc, pin_origin, pinned)) = winner else {
		return Ok(());
	};
	update_pin_fields(tx, item_id, pinned, pin_hlc, &pin_origin, now_ms)
}

pub(crate) fn store_error(context: &str, error: rusqlite::Error) -> CoreError {
	CoreError::Internal {
		reason: format!("state.db {context}: {error}"),
	}
}
