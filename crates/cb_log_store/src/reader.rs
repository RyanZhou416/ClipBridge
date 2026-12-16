//! Read-only queries, statistics and the delete/prune primitives executed by the writer.

use std::{fs, path::Path};

use rusqlite::{params, params_from_iter, types::Value, Connection, OptionalExtension};

use crate::db::{db_error, sidecar_path, META_DROPPED_TOTAL, META_FLUSH_FAILURES};
use crate::types::{LogPage, LogQuery, LogStats};
use crate::types::{LogStoreError, StoreLogLevel, StoreLogSource, StoredLogEntry};

const MAX_QUERY_LIMIT: u32 = 2000;

const SELECT_COLUMNS: &str = concat!(
	"SELECT log_id, ts_ms, level, source, module, trace_id, profile_id, message, fields_json ",
	"FROM logs WHERE 1 = 1"
);
const KEYWORD_FILTER: &str = concat!(
	" AND (message LIKE ? ESCAPE '\\' OR module LIKE ? ESCAPE '\\'",
	" OR fields_json LIKE ? ESCAPE '\\')"
);
const SELECT_META_SQL: &str = "SELECT value FROM log_meta WHERE key = ?1";

/// Keyset query ordered by ascending `log_id`.
///
/// `limit` is clamped to `1..=2000`, the SQL fetches one extra row to compute
/// `has_more`, and `next_after_id` is the last returned id (the resume cursor).
pub(crate) fn query_logs(conn: &Connection, query: &LogQuery) -> Result<LogPage, LogStoreError> {
	let limit = query.limit.clamp(1, MAX_QUERY_LIMIT);
	let mut sql = String::from(SELECT_COLUMNS);
	let mut values: Vec<Value> = Vec::new();
	if let Some(after_id) = query.after_id {
		sql.push_str(" AND log_id > ?");
		values.push(Value::from(after_id));
	}
	if let Some(before_id) = query.before_id {
		sql.push_str(" AND log_id < ?");
		values.push(Value::from(before_id));
	}
	if let Some(min_level) = query.min_level {
		sql.push_str(" AND level >= ?");
		values.push(Value::from(i64::from(min_level.as_i32())));
	}
	if let Some(source) = query.source {
		sql.push_str(" AND source = ?");
		values.push(Value::from(i64::from(source.as_i32())));
	}
	if let Some(prefix) = query.module_prefix.as_deref() {
		sql.push_str(" AND module LIKE ? ESCAPE '\\'");
		values.push(Value::from(like_prefix_pattern(prefix)));
	}
	if let Some(trace_id) = query.trace_id.as_deref() {
		sql.push_str(" AND trace_id = ?");
		values.push(Value::from(trace_id.to_owned()));
	}
	if let Some(profile_id) = query.profile_id.as_deref() {
		sql.push_str(" AND profile_id = ?");
		values.push(Value::from(profile_id.to_owned()));
	}
	if let Some(start_ms) = query.start_ms {
		sql.push_str(" AND ts_ms >= ?");
		values.push(Value::from(start_ms));
	}
	if let Some(end_ms) = query.end_ms {
		sql.push_str(" AND ts_ms <= ?");
		values.push(Value::from(end_ms));
	}
	if let Some(keyword) = query.keyword.as_deref() {
		sql.push_str(KEYWORD_FILTER);
		let pattern = like_contains_pattern(keyword);
		values.push(Value::from(pattern.clone()));
		values.push(Value::from(pattern.clone()));
		values.push(Value::from(pattern));
	}
	sql.push_str(" ORDER BY log_id ASC LIMIT ?");
	values.push(Value::from(i64::from(limit) + 1));

	let mut stmt = conn.prepare(&sql).map_err(db_error)?;
	let params = params_from_iter(values.iter());
	let rows = stmt.query_map(params, row_to_entry).map_err(db_error)?;
	let mut entries = Vec::new();
	for row in rows {
		entries.push(row.map_err(db_error)?);
	}
	let has_more = entries.len() > limit as usize;
	if has_more {
		entries.truncate(limit as usize);
	}
	let next_after_id = entries.last().map(|entry| entry.log_id);
	Ok(LogPage {
		entries,
		next_after_id,
		has_more,
	})
}

/// Total rows, database footprint and persisted health counters.
pub(crate) fn read_stats(conn: &Connection, db_path: &Path) -> Result<LogStats, LogStoreError> {
	let total_rows: i64 = conn
		.query_row("SELECT COUNT(*) FROM logs", [], |row| row.get(0))
		.map_err(db_error)?;
	let dropped_total = meta_u64_or_zero(conn, META_DROPPED_TOTAL)?;
	let flush_failures = meta_u64_or_zero(conn, META_FLUSH_FAILURES)?;
	let db_bytes = database_bytes(db_path);
	Ok(LogStats {
		total_rows: total_rows.max(0) as u64,
		db_bytes,
		dropped_total,
		flush_failures,
	})
}

/// Deletes specific records inside one write transaction; returns rows removed.
pub(crate) fn delete_by_ids(conn: &mut Connection, log_ids: &[i64]) -> Result<u64, LogStoreError> {
	if log_ids.is_empty() {
		return Ok(0);
	}
	let tx = conn.transaction().map_err(db_error)?;
	let mut deleted = 0u64;
	{
		let mut delete = tx
			.prepare("DELETE FROM logs WHERE log_id = ?1")
			.map_err(db_error)?;
		for log_id in log_ids {
			let changed = delete.execute(params![log_id]).map_err(db_error)?;
			deleted = deleted.saturating_add(changed as u64);
		}
	}
	tx.commit().map_err(db_error)?;
	Ok(deleted)
}

/// Deletes every record older than `ts_ms`; returns rows removed.
pub(crate) fn prune_before(conn: &Connection, ts_ms: i64) -> Result<u64, LogStoreError> {
	let changed = conn
		.execute("DELETE FROM logs WHERE ts_ms < ?1", params![ts_ms])
		.map_err(db_error)?;
	Ok(changed as u64)
}

/// Reads a `u64` metadata value; `None` when the key is missing or malformed.
pub(crate) fn meta_u64(conn: &Connection, key: &str) -> rusqlite::Result<Option<u64>> {
	let raw: Option<String> = conn
		.query_row(SELECT_META_SQL, params![key], |row| row.get(0))
		.optional()?;
	Ok(raw.and_then(|value| value.parse::<u64>().ok()))
}

/// Reads an `i64` metadata value; `None` when the key is missing or malformed.
pub(crate) fn meta_i64(conn: &Connection, key: &str) -> rusqlite::Result<Option<i64>> {
	let raw: Option<String> = conn
		.query_row(SELECT_META_SQL, params![key], |row| row.get(0))
		.optional()?;
	Ok(raw.and_then(|value| value.parse::<i64>().ok()))
}

fn meta_u64_or_zero(conn: &Connection, key: &str) -> Result<u64, LogStoreError> {
	let value = meta_u64(conn, key).map_err(db_error)?;
	Ok(value.unwrap_or(0))
}

fn database_bytes(db_path: &Path) -> u64 {
	let mut total = 0u64;
	for suffix in ["", "-wal", "-shm"] {
		let path = sidecar_path(db_path, suffix);
		if let Ok(metadata) = fs::metadata(&path) {
			total = total.saturating_add(metadata.len());
		}
	}
	total
}

fn row_to_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredLogEntry> {
	let level_raw: i32 = row.get(2)?;
	let source_raw: i32 = row.get(3)?;
	Ok(StoredLogEntry {
		log_id: row.get(0)?,
		ts_ms: row.get(1)?,
		level: StoreLogLevel::from_i32(level_raw).unwrap_or(StoreLogLevel::Info),
		source: StoreLogSource::from_i32(source_raw).unwrap_or(StoreLogSource::LogStore),
		module: row.get(4)?,
		trace_id: row.get(5)?,
		profile_id: row.get(6)?,
		message: row.get(7)?,
		fields_json: row.get(8)?,
	})
}

fn like_contains_pattern(keyword: &str) -> String {
	let mut pattern = String::with_capacity(keyword.len() + 2);
	pattern.push('%');
	push_escaped(&mut pattern, keyword);
	pattern.push('%');
	pattern
}

fn like_prefix_pattern(prefix: &str) -> String {
	let mut pattern = String::with_capacity(prefix.len() + 1);
	push_escaped(&mut pattern, prefix);
	pattern.push('%');
	pattern
}

fn push_escaped(pattern: &mut String, value: &str) {
	for ch in value.chars() {
		if matches!(ch, '\\' | '%' | '_') {
			pattern.push('\\');
		}
		pattern.push(ch);
	}
}
