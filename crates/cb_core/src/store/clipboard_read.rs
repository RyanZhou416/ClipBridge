//! Read-only clipboard queries (§4.7.6). Every function runs inside the
//! `BEGIN DEFERRED` snapshot supplied by [`super::db::StateDb::run_read_tx`].

use rusqlite::{params, OptionalExtension, Transaction};

use super::{load_representations, map_head, store_error, ItemHead, HEAD_COLUMNS};
use crate::api::clipboard_types::{
	HistoryCursor, HistoryItem, HistoryPage, HistoryQuery, RepresentationInfo, RepresentationState,
	SearchPage, SearchQuery,
};
use crate::api::error::CoreError;
use crate::domain::clipboard::normalize_search_text;
use crate::runtime::budget::{
	HISTORY_DEFAULT_LIMIT, HISTORY_MAX_LIMIT, MAX_CONTROL_DTO_BYTES, SEARCH_QUERY_MAX_BYTES,
};
use crate::util::hlc::Hlc;

const MIN_SEARCH_WINDOW: u32 = 500;
const MAX_SEARCH_WINDOW: u32 = 5000;

/// Load the highest HLC in `oplog`/`sync_watermarks` and the local origin's
/// highest `origin_seq`, so a restart never reuses a sequence or clock value.
pub fn tx_load_initial_hlc_and_seq(
	tx: &Transaction<'_>,
	space_id: &str,
	origin_device_id: &str,
) -> Result<(Hlc, u64), CoreError> {
	let oplog_hlc: Option<(i64, u32)> = tx
		.query_row(
			"SELECT hlc_ts_ms, hlc_counter FROM oplog WHERE space_id = ?1 \
			 ORDER BY hlc_ts_ms DESC, hlc_counter DESC LIMIT 1",
			params![space_id],
			|row| Ok((row.get(0)?, row.get(1)?)),
		)
		.optional()
		.map_err(|error| store_error("load max oplog HLC", error))?;
	let watermark_hlc: Option<(i64, u32)> = tx
		.query_row(
			"SELECT hlc_ts_ms, hlc_counter FROM sync_watermarks WHERE space_id = ?1 \
			 ORDER BY hlc_ts_ms DESC, hlc_counter DESC LIMIT 1",
			params![space_id],
			|row| Ok((row.get(0)?, row.get(1)?)),
		)
		.optional()
		.map_err(|error| store_error("load max watermark HLC", error))?;
	let mut best = Hlc::ZERO;
	for (ts, counter) in oplog_hlc.into_iter().chain(watermark_hlc) {
		let candidate = Hlc::new(ts, counter);
		if candidate > best {
			best = candidate;
		}
	}
	let watermark_seq: Option<i64> = tx
		.query_row(
			"SELECT max_origin_seq FROM sync_watermarks WHERE space_id = ?1 AND origin_device_id = ?2",
			params![space_id, origin_device_id],
			|row| row.get(0),
		)
		.optional()
		.map_err(|error| store_error("load local watermark seq", error))?;
	let oplog_seq: i64 = tx
		.query_row(
			"SELECT COALESCE(MAX(origin_seq), 0) FROM oplog \
			 WHERE space_id = ?1 AND origin_device_id = ?2",
			params![space_id, origin_device_id],
			|row| row.get(0),
		)
		.map_err(|error| store_error("load max oplog seq", error))?;
	let max_seq = watermark_seq.unwrap_or(0).max(oplog_seq);
	let seq = u64::try_from(max_seq).map_err(|_| CoreError::CorruptData {
		reason: "sync_watermarks.max_origin_seq is negative".to_owned(),
	})?;
	Ok((best, seq))
}

/// Load one live item plus all of its representations in two statements.
pub fn tx_get_item(tx: &Transaction<'_>, item_id: &str) -> Result<Option<HistoryItem>, CoreError> {
	let sql = format!(
		"SELECT {HEAD_COLUMNS} FROM clipboard_items AS ci \
		 WHERE ci.item_id = ?1 AND ci.is_deleted = 0"
	);
	let mut stmt = tx
		.prepare(&sql)
		.map_err(|error| store_error("prepare item query", error))?;
	let head = stmt
		.query_row(params![item_id], map_head)
		.optional()
		.map_err(|error| store_error("load item", error))?;
	let Some(head) = head else {
		return Ok(None);
	};
	let mut grouped = load_representations(tx, std::slice::from_ref(&head.item_id))?;
	let representations = grouped.remove(&head.item_id).unwrap_or_default();
	head.into_item(representations).map(Some)
}

/// Load a single live item representation and its blob state.
pub fn tx_get_representation(
	tx: &Transaction<'_>,
	item_id: &str,
	rep_index: u32,
) -> Result<RepresentationInfo, CoreError> {
	let exists = tx
		.query_row(
			"SELECT 1 FROM clipboard_items WHERE item_id = ?1 AND is_deleted = 0",
			params![item_id],
			|_| Ok(()),
		)
		.optional()
		.map_err(|error| store_error("check item for representation", error))?;
	if exists.is_none() {
		return Err(CoreError::ItemNotFound {
			item_id: item_id.to_owned(),
		});
	}
	let row = tx
		.query_row(
			"SELECT ir.rep_index, ir.mime, ir.rel_name, ir.blake3_hex, ir.size_bytes, b.state \
			 FROM item_representations AS ir JOIN blobs AS b ON b.blake3_hex = ir.blake3_hex \
			 WHERE ir.item_id = ?1 AND ir.rep_index = ?2",
			params![item_id, i64::from(rep_index)],
			|row| {
				Ok((
					row.get::<_, i64>(0)?,
					row.get::<_, String>(1)?,
					row.get::<_, Option<String>>(2)?,
					row.get::<_, String>(3)?,
					row.get::<_, i64>(4)?,
					row.get::<_, String>(5)?,
				))
			},
		)
		.optional()
		.map_err(|error| store_error("load representation", error))?;
	let Some((raw_index, mime, rel_name, blake3_hex, size_bytes, state)) = row else {
		return Err(CoreError::RepresentationNotFound {
			item_id: item_id.to_owned(),
			rep_index,
		});
	};
	Ok(RepresentationInfo {
		rep_index: u32::try_from(raw_index).map_err(|_| CoreError::CorruptData {
			reason: "item_representations.rep_index is negative".to_owned(),
		})?,
		mime,
		rel_name,
		blake3_hex,
		size_bytes: u64::try_from(size_bytes).map_err(|_| CoreError::CorruptData {
			reason: "item_representations.size_bytes is negative".to_owned(),
		})?,
		state: RepresentationState::from_blob_state(&state),
	})
}

/// One keyset page of live history (no FTS), byte-budgeted.
pub fn tx_list_history(
	tx: &Transaction<'_>,
	query: &HistoryQuery,
) -> Result<HistoryPage, CoreError> {
	let limit = history_limit(query.limit);
	let sql = format!(
		"SELECT {HEAD_COLUMNS} FROM clipboard_items AS ci \
		 WHERE ci.space_id = :space_id AND ci.is_deleted = 0 \
		 AND (:kind IS NULL OR ci.kind = :kind) \
		 AND (:origin IS NULL OR ci.origin_device_id = :origin) \
		 AND (:pinned_only = 0 OR ci.pinned = 1) \
		 AND (:from_ms IS NULL OR ci.sort_ts_ms >= :from_ms) \
		 AND (:to_ms IS NULL OR ci.sort_ts_ms < :to_ms) \
		 AND (:cursor_ts IS NULL OR ci.sort_ts_ms < :cursor_ts \
		 OR (ci.sort_ts_ms = :cursor_ts AND ci.item_id < :cursor_id)) \
		 ORDER BY ci.sort_ts_ms DESC, ci.item_id DESC LIMIT :limit_plus_one"
	);
	let space_id = query.space_id.as_deref().unwrap_or("default");
	let kind = query.kind.map(|kind| kind.as_str());
	let origin = query.origin_device_id.as_deref();
	let cursor_ts = query.cursor.as_ref().map(|cursor| cursor.sort_ts_ms);
	let cursor_id = query.cursor.as_ref().map(|cursor| cursor.item_id.as_str());
	let mut stmt = tx
		.prepare(&sql)
		.map_err(|error| store_error("prepare history query", error))?;
	let rows = stmt
		.query_map(
			rusqlite::named_params! {
				":space_id": space_id,
				":kind": kind,
				":origin": origin,
				":pinned_only": if query.pinned_only { 1i64 } else { 0i64 },
				":from_ms": query.from_ms,
				":to_ms": query.to_ms,
				":cursor_ts": cursor_ts,
				":cursor_id": cursor_id,
				":limit_plus_one": limit as i64 + 1,
			},
			map_head,
		)
		.map_err(|error| store_error("query history", error))?;
	let mut heads = Vec::new();
	for row in rows {
		heads.push(row.map_err(|error| store_error("read history row", error))?);
	}
	drop(stmt);
	build_page(tx, heads, limit)
}

/// FTS5 search with a bounded `rowid DESC` candidate window, plus the
/// `<3`-scalar short-query fallback over the same window (§4.7.6).
pub fn tx_search_history(
	tx: &Transaction<'_>,
	query: &SearchQuery,
	default_window: u32,
) -> Result<SearchPage, CoreError> {
	if query.query.is_empty() || query.query.len() > SEARCH_QUERY_MAX_BYTES {
		return Err(CoreError::InvalidArgument {
			reason: format!("search query must be 1..={SEARCH_QUERY_MAX_BYTES} UTF-8 bytes"),
		});
	}
	let needle = normalize_search_text(&query.query);
	if needle.is_empty() {
		return Err(CoreError::InvalidArgument {
			reason: "search query is empty after normalization".to_owned(),
		});
	}
	let window = query
		.candidate_window
		.unwrap_or(default_window)
		.clamp(MIN_SEARCH_WINDOW, MAX_SEARCH_WINDOW);
	let limit = history_limit(query.limit);
	let window_i64 = i64::from(window);
	let space_id = query.space_id.as_deref().unwrap_or("default");
	let kind = query.kind.map(|kind| kind.as_str());
	let origin = query.origin_device_id.as_deref();
	let pinned_only = if query.pinned_only { 1i64 } else { 0i64 };
	let cursor_ts = query.cursor.as_ref().map(|cursor| cursor.sort_ts_ms);
	let cursor_id = query.cursor.as_ref().map(|cursor| cursor.item_id.as_str());
	let (heads, window_exhausted) = if needle.chars().count() >= 3 {
		let fts = fts_literal(&needle);
		let cte = "WITH recent_matches AS MATERIALIZED (\
			 SELECT rowid AS rid FROM clipboard_items_fts \
			 WHERE clipboard_items_fts MATCH ?1 ORDER BY rowid DESC LIMIT ?2)";
		let count_sql = format!("{cte} SELECT count(*) FROM recent_matches");
		let matched: i64 = tx
			.query_row(&count_sql, params![fts, window_i64], |row| row.get(0))
			.map_err(|error| store_error("count FTS candidate window", error))?;
		let page_sql = format!(
			"{cte} SELECT {HEAD_COLUMNS} FROM recent_matches AS rm \
			 JOIN clipboard_items AS ci ON ci.seq_id = rm.rid \
			 WHERE ci.space_id = ?3 AND ci.is_deleted = 0 \
			 AND (?4 IS NULL OR ci.kind = ?4) \
			 AND (?5 IS NULL OR ci.origin_device_id = ?5) \
			 AND (?6 = 0 OR ci.pinned = 1) \
			 AND (?7 IS NULL OR ci.sort_ts_ms >= ?7) \
			 AND (?8 IS NULL OR ci.sort_ts_ms < ?8) \
			 AND (?9 IS NULL OR ci.sort_ts_ms < ?9 \
			 OR (ci.sort_ts_ms = ?9 AND ci.item_id < ?10)) \
			 ORDER BY ci.sort_ts_ms DESC, ci.item_id DESC LIMIT ?11"
		);
		let mut stmt = tx
			.prepare(&page_sql)
			.map_err(|error| store_error("prepare FTS page query", error))?;
		let rows = stmt
			.query_map(
				params![
					fts,
					window_i64,
					space_id,
					kind,
					origin,
					pinned_only,
					query.from_ms,
					query.to_ms,
					cursor_ts,
					cursor_id,
					limit as i64 + 1,
				],
				map_head,
			)
			.map_err(|error| store_error("query FTS page", error))?;
		let mut heads = Vec::new();
		for row in rows {
			heads.push(row.map_err(|error| store_error("read FTS row", error))?);
		}
		(heads, matched >= window_i64)
	} else {
		short_query_heads(tx, query, &needle, space_id, window)?
	};
	let page = build_page(tx, heads, limit)?;
	Ok(SearchPage {
		items: page.items,
		next_cursor: page.next_cursor,
		candidate_window: window,
		window_exhausted,
	})
}

/// Short-query fallback: scan the most recent `window` live items in the space
/// and apply the remaining filters, case-insensitive substring and cursor in
/// memory. The window stays bounded, never a full-table scan.
fn short_query_heads(
	tx: &Transaction<'_>,
	query: &SearchQuery,
	needle: &str,
	space_id: &str,
	window: u32,
) -> Result<(Vec<ItemHead>, bool), CoreError> {
	let limit = history_limit(query.limit);
	let sql = "SELECT ci.item_id, ci.space_id, ci.kind, ci.origin_device_id, \
		 ci.sort_ts_ms, ci.total_bytes, ci.preview_text, ci.preview_thumb_hash, ci.pinned, \
		 ci.created_ms, ci.search_text \
		 FROM clipboard_items AS ci WHERE ci.space_id = ?1 AND ci.is_deleted = 0 \
		 ORDER BY ci.sort_ts_ms DESC, ci.item_id DESC LIMIT ?2";
	let mut stmt = tx
		.prepare(sql)
		.map_err(|error| store_error("prepare short query window", error))?;
	let rows = stmt
		.query_map(params![space_id, i64::from(window)], |row| {
			Ok((map_head(row)?, row.get::<_, Option<String>>(10)?))
		})
		.map_err(|error| store_error("query short query window", error))?;
	let needle_lower = needle.to_lowercase();
	let mut heads = Vec::new();
	let mut fetched = 0usize;
	for row in rows {
		let (head, search_text) =
			row.map_err(|error| store_error("read short query row", error))?;
		fetched += 1;
		if heads.len() > limit {
			continue;
		}
		if !passes_filters(&head, query) {
			continue;
		}
		let Some(search_text) = search_text else {
			continue;
		};
		if !search_text.to_lowercase().contains(&needle_lower) {
			continue;
		}
		heads.push(head);
	}
	Ok((heads, fetched == window as usize))
}

fn passes_filters(head: &ItemHead, query: &SearchQuery) -> bool {
	if let Some(kind) = query.kind {
		if head.kind.as_str() != kind.as_str() {
			return false;
		}
	}
	if let Some(origin) = query.origin_device_id.as_deref() {
		if head.origin_device_id.as_str() != origin {
			return false;
		}
	}
	if query.pinned_only && head.pinned == 0 {
		return false;
	}
	if let Some(from_ms) = query.from_ms {
		if head.sort_ts_ms < from_ms {
			return false;
		}
	}
	if let Some(to_ms) = query.to_ms {
		if head.sort_ts_ms >= to_ms {
			return false;
		}
	}
	if let Some(cursor) = &query.cursor {
		if head.sort_ts_ms > cursor.sort_ts_ms {
			return false;
		}
		if head.sort_ts_ms == cursor.sort_ts_ms && head.item_id >= cursor.item_id {
			return false;
		}
	}
	true
}

/// Load item heads into a byte-budgeted page. Representations are loaded in a
/// single batched query for the whole page (no N+1) and never split from their
/// owning item.
fn build_page(
	tx: &Transaction<'_>,
	heads: Vec<ItemHead>,
	limit: usize,
) -> Result<HistoryPage, CoreError> {
	let ids: Vec<String> = heads
		.iter()
		.take(limit + 1)
		.map(|head| head.item_id.clone())
		.collect();
	let mut grouped = load_representations(tx, &ids)?;
	let mut items = Vec::new();
	let mut bytes = 0usize;
	let mut next_cursor = None;
	for (index, head) in heads.into_iter().enumerate() {
		if index >= limit {
			next_cursor = items.last().map(cursor_of);
			break;
		}
		let representations = grouped.remove(&head.item_id).unwrap_or_default();
		let item = head.into_item(representations)?;
		let estimate = estimate_item_bytes(&item);
		if !items.is_empty() && bytes.saturating_add(estimate) > MAX_CONTROL_DTO_BYTES {
			next_cursor = items.last().map(cursor_of);
			break;
		}
		bytes = bytes.saturating_add(estimate);
		items.push(item);
	}
	Ok(HistoryPage { items, next_cursor })
}

fn history_limit(limit: Option<u32>) -> usize {
	limit
		.unwrap_or(HISTORY_DEFAULT_LIMIT)
		.clamp(1, HISTORY_MAX_LIMIT) as usize
}

/// Estimated control-DTO bytes for one item, including its representations.
fn estimate_item_bytes(item: &HistoryItem) -> usize {
	let mut bytes = 128 + item.item_id.len() + item.space_id.len() + item.origin_device_id.len();
	if let Some(text) = &item.preview_text {
		bytes += text.len();
	}
	if let Some(hash) = &item.preview_thumb_hash {
		bytes += hash.len();
	}
	for representation in &item.representations {
		bytes += 64 + representation.mime.len() + representation.blake3_hex.len();
		if let Some(rel_name) = &representation.rel_name {
			bytes += rel_name.len();
		}
	}
	bytes
}

fn cursor_of(item: &HistoryItem) -> HistoryCursor {
	HistoryCursor {
		sort_ts_ms: item.sort_ts_ms,
		item_id: item.item_id.clone(),
	}
}

/// Quote a literal substring for FTS5 MATCH: wrap in double quotes and double
/// any embedded quote so `AND`/`OR`/`NEAR`/`*`/quotes are plain characters.
fn fts_literal(needle: &str) -> String {
	let mut out = String::with_capacity(needle.len() + 2);
	out.push('"');
	for character in needle.chars() {
		if character == '"' {
			out.push('"');
		}
		out.push(character);
	}
	out.push('"');
	out
}
