//! Clipboard GC transactions (history retention, tombstone purge, cache LRU).
//!
//! These functions run inside the caller's `BEGIN IMMEDIATE` transaction.
//! Physical blob files are never deleted here: the returned hashes are removed
//! by the caller after commit (§4.7.5).

use std::collections::HashSet;

use rusqlite::{params, Transaction};

use crate::api::error::CoreError;
use crate::identity::space::SpaceKey;
use crate::store::clipboard_write::tx_delete_item;
use crate::store::store_error;
use crate::util::hlc::HlcClock;

/// History retention GC: delete (as syncable tombstones) unpinned live items
/// beyond `max_items` or older than `max_age_days`. Pinned items are exempt.
#[allow(clippy::too_many_arguments)]
pub fn tx_gc_history(
	tx: &Transaction<'_>,
	space_id: &str,
	space_key: &SpaceKey,
	origin_device_id: &str,
	hlc_clock: &HlcClock,
	now_ms: i64,
	max_items: u32,
	max_age_days: u32,
) -> Result<u32, CoreError> {
	let mut candidates: Vec<String> = Vec::new();
	let mut seen = HashSet::new();
	if max_items > 0 {
		let sql = "SELECT item_id FROM clipboard_items WHERE space_id = ?1 AND is_deleted = 0 \
			 AND pinned = 0 ORDER BY sort_ts_ms DESC, item_id DESC LIMIT -1 OFFSET ?2";
		let mut stmt = tx
			.prepare(sql)
			.map_err(|error| store_error("prepare history retention query", error))?;
		let rows = stmt
			.query_map(params![space_id, i64::from(max_items)], |row| {
				row.get::<_, String>(0)
			})
			.map_err(|error| store_error("query history retention", error))?;
		for row in rows {
			let item_id = row.map_err(|error| store_error("read history retention row", error))?;
			if seen.insert(item_id.clone()) {
				candidates.push(item_id);
			}
		}
	}
	if max_age_days > 0 {
		let age_ms = i64::from(max_age_days).saturating_mul(86_400_000);
		let cutoff = now_ms.saturating_sub(age_ms);
		let sql = "SELECT item_id FROM clipboard_items WHERE space_id = ?1 AND is_deleted = 0 \
			 AND pinned = 0 AND sort_ts_ms < ?2 ORDER BY sort_ts_ms DESC, item_id DESC";
		let mut stmt = tx
			.prepare(sql)
			.map_err(|error| store_error("prepare age retention query", error))?;
		let rows = stmt
			.query_map(params![space_id, cutoff], |row| row.get::<_, String>(0))
			.map_err(|error| store_error("query age retention", error))?;
		for row in rows {
			let item_id = row.map_err(|error| store_error("read age retention row", error))?;
			if seen.insert(item_id.clone()) {
				candidates.push(item_id);
			}
		}
	}
	let mut deleted = 0u32;
	for item_id in candidates {
		let hlc = hlc_clock.send_at(now_ms);
		tx_delete_item(
			tx,
			space_id,
			space_key,
			origin_device_id,
			hlc,
			now_ms,
			&item_id,
		)?;
		deleted = deleted.saturating_add(1);
	}
	Ok(deleted)
}

/// Physically purge tombstone projections older than `cutoff_ms`, only when the
/// matching `item_delete` op is still retained in the local OpLog.
pub fn tx_gc_tombstones(tx: &Transaction<'_>, cutoff_ms: i64) -> Result<u32, CoreError> {
	let changed = tx
		.execute(
			"DELETE FROM clipboard_items WHERE is_deleted = 1 AND delete_hlc_ts_ms < ?1 \
			 AND EXISTS (SELECT 1 FROM oplog WHERE oplog.space_id = clipboard_items.space_id \
			 AND oplog.entity_type = 'item_delete' AND oplog.entity_id = clipboard_items.item_id)",
			params![cutoff_ms],
		)
		.map_err(|error| store_error("purge tombstones", error))?;
	Ok(u32::try_from(changed).unwrap_or(u32::MAX))
}

/// Purge orphan `pending_gc` rows, then LRU-evict `remote_cache` blobs until
/// the cache fits `cache_max_bytes`. Returns `(evicted, deleted, file_hashes)`
/// where the hashes are deleted outside the transaction.
pub fn tx_gc_cache_and_orphans(
	tx: &Transaction<'_>,
	cache_max_bytes: u64,
	is_leased: impl Fn(&str) -> bool,
) -> Result<(u32, u32, Vec<String>), CoreError> {
	let mut files = Vec::new();
	let orphans: Vec<String> = {
		let mut stmt = tx
			.prepare(
				"SELECT blake3_hex FROM blobs WHERE ref_count = 0 AND pending_gc = 1 \
				 ORDER BY last_access_ms ASC, blake3_hex ASC",
			)
			.map_err(|error| store_error("prepare orphan blob query", error))?;
		let rows = stmt
			.query_map([], |row| row.get::<_, String>(0))
			.map_err(|error| store_error("query orphan blobs", error))?;
		let mut out = Vec::new();
		for row in rows {
			out.push(row.map_err(|error| store_error("read orphan blob", error))?);
		}
		out
	};
	let mut deleted = 0u32;
	for hash in orphans {
		if is_leased(&hash) {
			continue;
		}
		let changed = tx
			.execute(
				"DELETE FROM blobs WHERE blake3_hex = ?1 AND ref_count = 0 AND pending_gc = 1",
				params![hash],
			)
			.map_err(|error| store_error("delete orphan blob row", error))?;
		if changed > 0 {
			deleted = deleted.saturating_add(1);
			files.push(hash);
		}
	}
	let total_row: i64 = tx
		.query_row(
			"SELECT COALESCE(SUM(size_bytes), 0) FROM blobs \
			 WHERE origin = 'remote_cache' AND state = 'complete'",
			[],
			|row| row.get(0),
		)
		.map_err(|error| store_error("sum remote cache bytes", error))?;
	let mut total = u64::try_from(total_row).unwrap_or(0);
	let mut evicted = 0u32;
	if total > cache_max_bytes {
		let candidates: Vec<(String, i64)> = {
			let mut stmt = tx
				.prepare(
					"SELECT blake3_hex, size_bytes FROM blobs \
					 WHERE origin = 'remote_cache' AND state = 'complete' \
					 ORDER BY last_access_ms ASC, blake3_hex ASC",
				)
				.map_err(|error| store_error("prepare cache eviction query", error))?;
			let rows = stmt
				.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
				.map_err(|error| store_error("query cache eviction candidates", error))?;
			let mut out = Vec::new();
			for row in rows {
				out.push(row.map_err(|error| store_error("read cache eviction candidate", error))?);
			}
			out
		};
		for (hash, size_bytes) in candidates {
			if total <= cache_max_bytes {
				break;
			}
			if is_leased(&hash) {
				continue;
			}
			let changed = tx
				.execute(
					"UPDATE blobs SET state = 'missing', durable = 0, verified_groups = NULL \
					 WHERE blake3_hex = ?1 AND origin = 'remote_cache' AND state = 'complete'",
					params![hash],
				)
				.map_err(|error| store_error("evict remote cache blob", error))?;
			if changed > 0 {
				evicted = evicted.saturating_add(1);
				total = total.saturating_sub(u64::try_from(size_bytes).unwrap_or(0));
				files.push(hash);
			}
		}
	}
	Ok((evicted, deleted, files))
}
