//! `transfer_tasks` / `transfer_task_files` 只读查询、keyset 分页与行映射辅助。

use rusqlite::types::FromSql;
use rusqlite::{params, OptionalExtension, Params, Row, Transaction};

use super::TaskFileRow;
use crate::api::error::CoreError;
use crate::api::transfers::types::{
	TaskErrorCode, TransferDirection as Dir, TransferTask, TransferTaskPage, TransferTaskQuery,
	TransferTaskState as St,
};
use crate::runtime::budget::{MAX_CONTROL_DTO_BYTES, TRANSFER_DEFAULT_LIMIT, TRANSFER_MAX_LIMIT};

pub(super) const TASK_COLS: &str = "task_id, endpoint_id, direction, state, reason, files_total, files_done, files_failed, bytes_total, bytes_done, retry_count, current_transfer_id, destination_root, created_ts_ms, updated_ts_ms, last_error_code, last_error";
pub(super) const FILE_COLS: &str = "task_id, file_index, rel_name, size_bytes, blake3_hex, state, bytes_done, attempts, last_error_code, local_path, source_mtime_ms, committed_path, verified_groups";

/// 查询单个任务。
pub fn tx_get_task(tx: &Transaction<'_>, task_id: &str) -> Result<Option<TransferTask>, CoreError> {
	let sql = format!("SELECT {TASK_COLS} FROM transfer_tasks WHERE task_id=?1");
	tx.query_row(&sql, params![task_id], |r| Ok(read_task(r)))
		.optional()
		.map_err(db_err)?
		.transpose()
}

/// 按 `file_index ASC` 查询任务的全部文件。
pub fn tx_get_task_files(
	tx: &Transaction<'_>,
	task_id: &str,
) -> Result<Vec<TaskFileRow>, CoreError> {
	let sql = format!(
		"SELECT {FILE_COLS} FROM transfer_task_files WHERE task_id=?1 ORDER BY file_index ASC"
	);
	let mut stmt = tx.prepare(&sql).map_err(db_err)?;
	let rows = stmt
		.query_map(params![task_id], |r| Ok(read_file(r)))
		.map_err(db_err)?;
	rows.map(|r| match r {
		Ok(v) => v,
		Err(e) => Err(db_err(e)),
	})
	.collect()
}

/// 按 `(created_ts_ms DESC, task_id DESC)` keyset 游标分页查询任务并遵守 256 KiB DTO 预算。
pub fn tx_list_tasks_page(
	tx: &Transaction<'_>,
	query: &TransferTaskQuery,
) -> Result<TransferTaskPage, CoreError> {
	let limit = query
		.limit
		.unwrap_or(TRANSFER_DEFAULT_LIMIT)
		.clamp(1, TRANSFER_MAX_LIMIT) as usize;
	let cursor = query
		.after_cursor
		.as_deref()
		.map(|raw| {
			let (ts_s, id) = raw.split_once(':').ok_or_else(|| inv("malformed cursor"))?;
			let ts = ts_s
				.parse::<i64>()
				.map_err(|_| inv("malformed cursor ts"))?;
			if id.is_empty() {
				return Err(inv("empty cursor task_id"));
			}
			Ok((ts, id.to_owned()))
		})
		.transpose()?;
	let sql = format!(
		"SELECT {TASK_COLS} FROM transfer_tasks WHERE (?1 IS NULL OR state=?1) AND (?2 IS NULL OR direction=?2) AND (?3 IS NULL OR endpoint_id=?3) AND (?4 IS NULL OR created_ts_ms<?4 OR (created_ts_ms=?4 AND task_id<?5)) ORDER BY created_ts_ms DESC, task_id DESC LIMIT ?6"
	);
	let p = params![
		query.state.map(|s| s.as_str()),
		query.direction.map(|d| d.as_str()),
		query.endpoint_id.as_deref(),
		cursor.as_ref().map(|(ts, _)| *ts),
		cursor.as_ref().map(|(_, id)| id.as_str()),
		limit as i64 + 1
	];
	let (mut tasks, mut bytes, mut truncated) = (Vec::new(), 0usize, false);
	for t in query_tasks(tx, &sql, p)? {
		if tasks.len() >= limit {
			truncated = true;
			break;
		}
		let est = 160
			+ t.task_id.len()
			+ t.endpoint_id.len()
			+ [
				&t.reason,
				&t.current_transfer_id,
				&t.destination_root,
				&t.last_error,
			]
			.iter()
			.filter_map(|o| o.as_ref())
			.map(String::len)
			.sum::<usize>();
		if !tasks.is_empty() && bytes.saturating_add(est) > MAX_CONTROL_DTO_BYTES {
			truncated = true;
			break;
		}
		bytes = bytes.saturating_add(est);
		tasks.push(t);
	}
	let next_cursor = truncated
		.then(|| {
			tasks
				.last()
				.map(|t| format!("{}:{}", t.created_ts_ms, t.task_id))
		})
		.flatten();
	Ok(TransferTaskPage { tasks, next_cursor })
}

/// 查询指定对端当前需要发送 offer 或拉取文件的活跃任务。
pub fn tx_list_active_tasks_for_peer(
	tx: &Transaction<'_>,
	endpoint_id: &str,
) -> Result<Vec<TransferTask>, CoreError> {
	let sql = format!(
		"SELECT {TASK_COLS} FROM transfer_tasks WHERE endpoint_id=?1 AND state IN ('Queued','Running') AND COALESCE(reason,'') NOT IN ('hashing','awaiting_accept') ORDER BY created_ts_ms ASC, task_id ASC"
	);
	query_tasks(tx, &sql, params![endpoint_id])
}

/// 校验对端是否有权读取指定 outgoing 任务文件（主文档 §3.5.2）。
pub fn tx_get_authorized_outgoing_file(
	tx: &Transaction<'_>,
	endpoint_id: &str,
	task_id: &str,
	file_index: u32,
	expected_hash_hex: &str,
) -> Result<Option<TaskFileRow>, CoreError> {
	let Some(t) = tx_get_task(tx, task_id)? else {
		return Ok(None);
	};
	if t.direction != Dir::Outgoing || t.endpoint_id != endpoint_id || t.state.is_terminal() {
		return Ok(None);
	}
	Ok(tx_get_task_files(tx, task_id)?
		.into_iter()
		.find(|f| f.file_index == file_index)
		.filter(|f| {
			f.blake3_hex.as_deref() == Some(expected_hash_hex)
				&& !matches!(f.state.as_str(), "hashing" | "cancelled" | "failed")
				&& f.local_path.is_some()
		}))
}

pub(super) fn query_tasks(
	tx: &Transaction<'_>,
	sql: &str,
	p: impl Params,
) -> Result<Vec<TransferTask>, CoreError> {
	let mut stmt = tx.prepare(sql).map_err(db_err)?;
	let rows = stmt.query_map(p, |r| Ok(read_task(r))).map_err(db_err)?;
	rows.map(|r| match r {
		Ok(v) => v,
		Err(e) => Err(db_err(e)),
	})
	.collect()
}

fn read_task(row: &Row<'_>) -> Result<TransferTask, CoreError> {
	let (dir, state): (String, String) = (col(row, 2)?, col(row, 3)?);
	Ok(TransferTask {
		task_id: col(row, 0)?,
		endpoint_id: col(row, 1)?,
		direction: Dir::parse(&dir).ok_or_else(|| corrupt("invalid direction"))?,
		state: St::parse(&state).ok_or_else(|| corrupt("invalid task state"))?,
		reason: col(row, 4)?,
		files_total: col_u32(row, 5)?,
		files_done: col_u32(row, 6)?,
		files_failed: col_u32(row, 7)?,
		bytes_total: col_u64(row, 8)?,
		bytes_done: col_u64(row, 9)?,
		retry_count: col_u32(row, 10)?,
		current_transfer_id: col(row, 11)?,
		destination_root: col(row, 12)?,
		created_ts_ms: col(row, 13)?,
		updated_ts_ms: col(row, 14)?,
		last_error_code: col_err(row, 15)?,
		last_error: col(row, 16)?,
	})
}

fn read_file(row: &Row<'_>) -> Result<TaskFileRow, CoreError> {
	Ok(TaskFileRow {
		task_id: col(row, 0)?,
		file_index: col_u32(row, 1)?,
		rel_name: col(row, 2)?,
		size_bytes: col_u64(row, 3)?,
		blake3_hex: col(row, 4)?,
		state: col(row, 5)?,
		bytes_done: col_u64(row, 6)?,
		attempts: col_u32(row, 7)?,
		last_error_code: col_err(row, 8)?,
		local_path: col(row, 9)?,
		source_mtime_ms: col(row, 10)?,
		committed_path: col(row, 11)?,
		verified_groups: col(row, 12)?,
	})
}

fn col<T: FromSql>(row: &Row<'_>, idx: usize) -> Result<T, CoreError> {
	row.get(idx).map_err(db_err)
}

fn col_u32(row: &Row<'_>, idx: usize) -> Result<u32, CoreError> {
	u32::try_from(col::<i64>(row, idx)?).map_err(|_| corrupt("integer column out of u32 range"))
}

fn col_u64(row: &Row<'_>, idx: usize) -> Result<u64, CoreError> {
	u64::try_from(col::<i64>(row, idx)?).map_err(|_| corrupt("integer column is negative"))
}

fn col_err(row: &Row<'_>, idx: usize) -> Result<Option<TaskErrorCode>, CoreError> {
	col::<Option<String>>(row, idx)?
		.as_deref()
		.map(|c| TaskErrorCode::parse(c).ok_or_else(|| corrupt("invalid task error code")))
		.transpose()
}

pub(super) fn inv(reason: &str) -> CoreError {
	CoreError::InvalidArgument {
		reason: reason.to_owned(),
	}
}

pub(super) fn corrupt(reason: &str) -> CoreError {
	CoreError::CorruptData {
		reason: reason.to_owned(),
	}
}

pub(super) fn db_err(e: rusqlite::Error) -> CoreError {
	CoreError::Internal {
		reason: format!("state.db transfer query failed: {e}"),
	}
}
