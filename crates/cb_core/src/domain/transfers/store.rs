//! `transfer_tasks` / `transfer_task_files` 单写者持久化状态机（ADR-011、§4.4.8–§4.4.9）。

use rusqlite::{params, Params, Transaction};

use super::query::{db_err, inv, query_tasks, TASK_COLS};
pub use super::query::{
	tx_get_authorized_outgoing_file, tx_get_task, tx_get_task_files, tx_list_active_tasks_for_peer,
	tx_list_tasks_page,
};
use super::{map_wire_code, validate_incoming_offer, IncomingOfferDecision, PreparedOutgoingFile};
use crate::api::error::CoreError;
use crate::api::transfers::types::{
	TaskErrorCode, TransferControlAction as Act, TransferDirection as Dir, TransferTask,
	TransferTaskState as St,
};
use crate::net::protocol::wire_task::TaskFileOffer;
use crate::net::protocol::{error_code, sanitize_display_text};
use crate::policy::types::{TransferAcceptPolicy, TransferPolicy};
use crate::util::hash::hex_to_fixed;

const SQL_INS_OUT_TASK: &str = "INSERT INTO transfer_tasks (task_id, endpoint_id, direction, state, reason, files_total, bytes_total, created_ts_ms, updated_ts_ms) VALUES (?1, ?2, 'outgoing', 'Queued', 'hashing', ?3, ?4, ?5, ?5)";
const SQL_INS_OUT_FILE: &str = "INSERT INTO transfer_task_files (task_id, file_index, rel_name, size_bytes, state, local_path, source_mtime_ms) VALUES (?1, ?2, ?3, ?4, 'hashing', ?5, ?6)";
const SQL_INS_IN_TASK: &str = "INSERT INTO transfer_tasks (task_id, endpoint_id, direction, state, reason, files_total, bytes_total, destination_root, created_ts_ms, updated_ts_ms) VALUES (?1, ?2, 'incoming', 'Queued', ?3, ?4, ?5, ?6, ?7, ?8)";
const SQL_INS_IN_FILE: &str = "INSERT INTO transfer_task_files (task_id, file_index, rel_name, size_bytes, blake3_hex, state) VALUES (?1, ?2, ?3, ?4, ?5, 'queued')";
const SQL_HASH_FILE: &str = "UPDATE transfer_task_files SET blake3_hex=?1, state=CASE WHEN state='hashing' THEN 'queued' ELSE state END WHERE task_id=?2 AND file_index=?3";
const SQL_HASH_TASK: &str = "UPDATE transfer_tasks SET reason=CASE WHEN state='Queued' AND reason='hashing' AND NOT EXISTS (SELECT 1 FROM transfer_task_files WHERE task_id=?1 AND (blake3_hex IS NULL OR state='hashing')) THEN 'offering' ELSE reason END, updated_ts_ms=?2 WHERE task_id=?1";
const SQL_FAIL_FILES: &str = "UPDATE transfer_task_files SET state='failed', last_error_code=?2 WHERE task_id=?1 AND state NOT IN ('committed','cancelled')";
const SQL_FAIL_TASK: &str = "UPDATE transfer_tasks SET state='Failed', reason=NULL, current_transfer_id=NULL, files_failed=(SELECT COUNT(*) FROM transfer_task_files WHERE task_id=?1 AND state='failed'), last_error_code=?2, last_error=?3, updated_ts_ms=?4 WHERE task_id=?1";
const SQL_PENDING_BYTES: &str = "SELECT COALESCE(SUM(bytes_total),0) FROM transfer_tasks WHERE direction='incoming' AND state IN ('Queued','Running','Paused')";
const SQL_REPLY_ACCEPT: &str = "UPDATE transfer_tasks SET state='Running', reason='transferring', updated_ts_ms=?2 WHERE task_id=?1";
const SQL_ACCEPT_TASK: &str =
	"UPDATE transfer_tasks SET reason='accepted', updated_ts_ms=?2 WHERE task_id=?1";
const SQL_PAUSE_FILES: &str = "UPDATE transfer_task_files SET state='queued' WHERE task_id=?1 AND state IN ('transferring','verifying')";
const SQL_PAUSE_TASK: &str = "UPDATE transfer_tasks SET state='Paused', reason=?2, current_transfer_id=NULL, updated_ts_ms=?3 WHERE task_id=?1";
const SQL_RESUME_TASK: &str =
	"UPDATE transfer_tasks SET state='Queued', reason='resumed', updated_ts_ms=?2 WHERE task_id=?1";
const SQL_CANCEL_FILES: &str = "UPDATE transfer_task_files SET state='cancelled' WHERE task_id=?1 AND state NOT IN ('committed','cancelled')";
const SQL_CANCEL_TASK: &str = "UPDATE transfer_tasks SET state='Cancelled', reason=?2, current_transfer_id=NULL, updated_ts_ms=?3 WHERE task_id=?1";
const SQL_RETRY_FILES: &str = "UPDATE transfer_task_files SET state=CASE WHEN blake3_hex IS NULL THEN 'hashing' ELSE 'queued' END, last_error_code=NULL WHERE task_id=?1 AND state='failed'";
const SQL_RETRY_TASK: &str = "UPDATE transfer_tasks SET state='Queued', reason='retry', retry_count=retry_count+1, files_failed=0, current_transfer_id=NULL, last_error_code=NULL, last_error=NULL, updated_ts_ms=?2 WHERE task_id=?1";
const SQL_COMMIT_FILE: &str = "UPDATE transfer_task_files SET state='committed', bytes_done=size_bytes, committed_path=COALESCE(?3,committed_path), last_error_code=NULL WHERE task_id=?1 AND file_index=?2";
const SQL_COMMIT_TASK: &str = "UPDATE transfer_tasks SET files_done=?2, files_failed=?3, bytes_done=?4, state=CASE WHEN ?6=1 THEN 'Completed' ELSE state END, reason=CASE WHEN ?6=1 THEN NULL ELSE reason END, current_transfer_id=CASE WHEN ?6=1 THEN NULL ELSE current_transfer_id END, updated_ts_ms=?5 WHERE task_id=?1";
const SQL_UPDATE_STATE: &str = "UPDATE transfer_tasks SET state=?2, reason=?3, current_transfer_id=?4, updated_ts_ms=?5 WHERE task_id=?1";
const SQL_RECONCILE_FILES: &str = "UPDATE transfer_task_files SET state='queued' WHERE state IN ('transferring','verifying','committing')";
const SQL_RECONCILE_TASKS: &str = "UPDATE transfer_tasks SET state='Queued', reason='app_restart', current_transfer_id=NULL, updated_ts_ms=?1 WHERE state='Running'";
const SQL_SLEEP_FILES: &str = "UPDATE transfer_task_files SET state='queued' WHERE state IN ('transferring','verifying') AND task_id IN (SELECT task_id FROM transfer_tasks WHERE state='Running')";

/// 创建发送端定向传输任务（`Queued{reason:"hashing"}`，文件全置 `hashing`）。
pub fn tx_create_outgoing_task(
	tx: &Transaction<'_>,
	task_id: &str,
	endpoint_id: &str,
	files: &[PreparedOutgoingFile],
	now_ms: i64,
) -> Result<TransferTask, CoreError> {
	if task_id.len() != 36 || task_id.chars().any(char::is_control) {
		return Err(inv("task_id must be a 36-character identifier"));
	}
	check_endpoint(endpoint_id)?;
	if files.is_empty() {
		return Err(inv("outgoing task requires at least one file"));
	}
	if tx_get_task(tx, task_id)?.is_some() {
		return Err(CoreError::TaskConflict {
			task_id: task_id.to_owned(),
			reason: "task_id already exists".to_owned(),
		});
	}
	let total = files.iter().enumerate().try_fold(0u64, |acc, (i, f)| {
		if f.file_index != i as u32 {
			return Err(inv("outgoing file indices must be contiguous from 0"));
		}
		acc.checked_add(f.size_bytes)
			.ok_or_else(|| inv("outgoing total_bytes overflow"))
	})?;
	let p = params![
		task_id,
		endpoint_id,
		files.len() as i64,
		to_i64(total)?,
		now_ms
	];
	exec(tx, SQL_INS_OUT_TASK, p)?;
	for f in files {
		exec(
			tx,
			SQL_INS_OUT_FILE,
			params![
				task_id,
				i64::from(f.file_index),
				f.rel_name,
				to_i64(f.size_bytes)?,
				f.local_path,
				f.source_mtime_ms
			],
		)?;
	}
	require_task(tx, task_id)
}

/// 记录发送端单文件哈希完成；全部文件完成后将 `Queued(hashing)` 推进为 `offering`。
pub fn tx_record_file_hashed(
	tx: &Transaction<'_>,
	task_id: &str,
	file_index: u32,
	blake3_hex: &str,
	now_ms: i64,
) -> Result<Option<TransferTask>, CoreError> {
	if hex_to_fixed::<32>(blake3_hex).is_err() {
		return Err(inv("blake3_hex must be 64 lowercase hex characters"));
	}
	if exec(
		tx,
		SQL_HASH_FILE,
		params![blake3_hex, task_id, i64::from(file_index)],
	)? == 0
	{
		return Ok(None);
	}
	exec(tx, SQL_HASH_TASK, params![task_id, now_ms])?;
	tx_get_task(tx, task_id)
}

/// 标记任务为 `Failed` 并记录 `last_error_code` 与 `last_error`。
pub fn tx_fail_task(
	tx: &Transaction<'_>,
	task_id: &str,
	error_code: TaskErrorCode,
	message: &str,
	now_ms: i64,
) -> Result<Option<TransferTask>, CoreError> {
	let Some(task) = tx_get_task(tx, task_id)? else {
		return Ok(None);
	};
	if matches!(task.state, St::Completed | St::Cancelled) {
		return Ok(Some(task));
	}
	let msg = sanitize_display_text(message, 256);
	exec(tx, SQL_FAIL_FILES, params![task_id, error_code.as_str()])?;
	exec(
		tx,
		SQL_FAIL_TASK,
		params![task_id, error_code.as_str(), msg, now_ms],
	)?;
	tx_get_task(tx, task_id)
}

/// 接收对端 `TaskOffer`：幂等/冲突检查、策略硬限与待收配额校验后按接受策略落库。
#[allow(clippy::too_many_arguments)]
pub fn tx_receive_task_offer(
	tx: &Transaction<'_>,
	endpoint_id: &str,
	task_id: &str,
	files: &[TaskFileOffer],
	total_bytes: u64,
	created_ts_ms: i64,
	policy: &TransferPolicy,
	now_ms: i64,
) -> Result<IncomingOfferDecision, CoreError> {
	check_endpoint(endpoint_id)?;
	let rej = |code, m: &str| {
		Ok(IncomingOfferDecision::Rejected {
			code,
			message: m.to_owned(),
		})
	};
	if let Some(ex) = tx_get_task(tx, task_id)? {
		let cur = tx_get_task_files(tx, task_id)?;
		let same = !ex.state.is_terminal()
			&& ex.direction == Dir::Incoming
			&& ex.endpoint_id == endpoint_id
			&& ex.bytes_total == total_bytes
			&& cur.len() == files.len()
			&& cur.iter().zip(files).all(|(r, o)| {
				r.file_index == o.index
					&& r.rel_name == o.rel_name
					&& r.size_bytes == o.size_bytes
					&& r.blake3_hex.as_deref() == Some(o.blake3_hex.as_str())
			});
		return if same {
			Ok(IncomingOfferDecision::DuplicateActive { task: ex })
		} else {
			rej(
				error_code::TASK_CONFLICT,
				"task_id conflicts with existing task",
			)
		};
	}
	if let Some(rejection) = validate_incoming_offer(task_id, files, total_bytes, policy) {
		return Ok(rejection);
	}
	let pending: i64 = tx
		.query_row(SQL_PENDING_BYTES, [], |r| r.get(0))
		.map_err(db_err)?;
	if u64::try_from(pending)
		.unwrap_or(0)
		.saturating_add(total_bytes)
		> policy.max_pending_incoming_bytes
	{
		return rej(error_code::TASK_NO_SPACE, "pending incoming quota exceeded");
	}
	let (reason, auto_accepted) = match policy.accept_policy {
		TransferAcceptPolicy::AutoAcceptTrusted => ("accepted", true),
		TransferAcceptPolicy::ManualApprove => ("awaiting_accept", false),
	};
	exec(
		tx,
		SQL_INS_IN_TASK,
		params![
			task_id,
			endpoint_id,
			reason,
			files.len() as i64,
			to_i64(total_bytes)?,
			policy.download_dir,
			created_ts_ms,
			now_ms
		],
	)?;
	for f in files {
		exec(
			tx,
			SQL_INS_IN_FILE,
			params![
				task_id,
				i64::from(f.index),
				f.rel_name,
				to_i64(f.size_bytes)?,
				f.blake3_hex
			],
		)?;
	}
	Ok(IncomingOfferDecision::Accepted {
		task: require_task(tx, task_id)?,
		auto_accepted,
	})
}

/// 应用对端对 outgoing 任务的 `TaskReply`。
pub fn tx_apply_task_reply(
	tx: &Transaction<'_>,
	task_id: &str,
	accepted: bool,
	code: Option<u32>,
	message: Option<&str>,
	now_ms: i64,
) -> Result<Option<TransferTask>, CoreError> {
	let Some(task) = tx_get_task(tx, task_id)? else {
		return Ok(None);
	};
	if task.direction != Dir::Outgoing || task.state.is_terminal() {
		return Ok(Some(task));
	}
	if accepted {
		exec(tx, SQL_REPLY_ACCEPT, params![task_id, now_ms])?;
		return tx_get_task(tx, task_id);
	}
	let err = map_wire_code(code);
	tx_fail_task(
		tx,
		task_id,
		err,
		message.unwrap_or_else(|| err.as_str()),
		now_ms,
	)
}

/// 执行任务控制动作并校验状态机迁移，非法迁移返回 `CoreError::TaskStateConflict`。
pub fn tx_control_task(
	tx: &Transaction<'_>,
	task_id: &str,
	action: Act,
	reason_override: Option<&str>,
	now_ms: i64,
) -> Result<TransferTask, CoreError> {
	let Some(t) = tx_get_task(tx, task_id)? else {
		return Err(CoreError::TaskNotFound {
			task_id: task_id.to_owned(),
		});
	};
	let conflict = |m: &str| CoreError::TaskStateConflict {
		task_id: task_id.to_owned(),
		reason: m.to_owned(),
	};
	let awaiting = t.direction == Dir::Incoming
		&& t.state == St::Queued
		&& t.reason.as_deref() == Some("awaiting_accept");
	let reason_or = |fb: &str| {
		reason_override
			.map(|r| sanitize_display_text(r, 256))
			.filter(|s| !s.is_empty())
			.unwrap_or_else(|| fb.to_owned())
	};
	match action {
		Act::Accept if awaiting => {
			exec(tx, SQL_ACCEPT_TASK, params![task_id, now_ms])?;
		}
		Act::Reject if awaiting => cancel_task(tx, task_id, "rejected", now_ms)?,
		Act::Accept | Act::Reject => {
			return Err(conflict("task is not awaiting acceptance"));
		}
		Act::Pause if t.state == St::Paused => return Ok(t),
		Act::Pause if matches!(t.state, St::Queued | St::Running) => {
			exec(tx, SQL_PAUSE_FILES, params![task_id])?;
			exec(
				tx,
				SQL_PAUSE_TASK,
				params![task_id, reason_or("user"), now_ms],
			)?;
		}
		Act::Pause => return Err(conflict("cannot pause terminal task")),
		Act::Resume if matches!(t.state, St::Queued | St::Running) => return Ok(t),
		Act::Resume if t.state == St::Paused => {
			exec(tx, SQL_RESUME_TASK, params![task_id, now_ms])?;
		}
		Act::Resume => return Err(conflict("cannot resume terminal task")),
		Act::Cancel if t.state == St::Cancelled => return Ok(t),
		Act::Cancel if !t.state.is_terminal() => {
			cancel_task(tx, task_id, &reason_or("user"), now_ms)?;
		}
		Act::Cancel => return Err(conflict("cannot cancel terminal task")),
		Act::Retry if t.state == St::Failed => {
			exec(tx, SQL_RETRY_FILES, params![task_id])?;
			exec(tx, SQL_RETRY_TASK, params![task_id, now_ms])?;
		}
		Act::Retry => return Err(conflict("only Failed tasks can be retried")),
	}
	require_task(tx, task_id)
}

/// 标记单文件已提交，重算进度；全部完成时自动将任务置 `Completed` 并清空 `reason`。
pub fn tx_mark_file_committed(
	tx: &Transaction<'_>,
	task_id: &str,
	file_index: u32,
	committed_path: Option<&str>,
	now_ms: i64,
) -> Result<Option<TransferTask>, CoreError> {
	if exec(
		tx,
		SQL_COMMIT_FILE,
		params![task_id, i64::from(file_index), committed_path],
	)? == 0
	{
		return Ok(None);
	}
	let files = tx_get_task_files(tx, task_id)?;
	let done = files.iter().filter(|f| f.state == "committed").count() as i64;
	let failed = files.iter().filter(|f| f.state == "failed").count() as i64;
	let bytes = to_i64(
		files
			.iter()
			.fold(0u64, |a, f| a.saturating_add(f.bytes_done)),
	)?;
	let fin = i64::from(!files.is_empty() && done >= files.len() as i64);
	exec(
		tx,
		SQL_COMMIT_TASK,
		params![task_id, done, failed, bytes, now_ms, fin],
	)?;
	tx_get_task(tx, task_id)
}

/// 更新任务状态、`reason` 与 `current_transfer_id`。
pub fn tx_update_task_state(
	tx: &Transaction<'_>,
	task_id: &str,
	state: St,
	reason: Option<&str>,
	transfer_id: Option<&str>,
	now_ms: i64,
) -> Result<Option<TransferTask>, CoreError> {
	let p = params![task_id, state.as_str(), reason, transfer_id, now_ms];
	if exec(tx, SQL_UPDATE_STATE, p)? == 0 {
		return Ok(None);
	}
	tx_get_task(tx, task_id)
}

/// 启动崩溃恢复：`Running → Queued(app_restart)`，在途文件回 `queued`，保留 `Paused(user)`。
pub fn tx_reconcile_on_startup(tx: &Transaction<'_>, now_ms: i64) -> Result<u32, CoreError> {
	exec(tx, SQL_RECONCILE_FILES, [])?;
	let n = exec(tx, SQL_RECONCILE_TASKS, params![now_ms])?;
	Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

/// `HostSignal::SystemSleep`：将 `Running` 任务转为 `Paused(system_suspend)`。
pub fn tx_apply_system_sleep(
	tx: &Transaction<'_>,
	now_ms: i64,
) -> Result<Vec<TransferTask>, CoreError> {
	exec(tx, SQL_SLEEP_FILES, [])?;
	update_returning(
		tx,
		"state='Paused', reason='system_suspend', current_transfer_id=NULL, updated_ts_ms=?1",
		"state='Running'",
		now_ms,
	)
}

/// `HostSignal::SystemWake`：仅恢复 `Paused(system_suspend)` → `Queued(system_wake)`。
pub fn tx_apply_system_wake(
	tx: &Transaction<'_>,
	now_ms: i64,
) -> Result<Vec<TransferTask>, CoreError> {
	update_returning(
		tx,
		"state='Queued', reason='system_wake', updated_ts_ms=?1",
		"state='Paused' AND reason='system_suspend'",
		now_ms,
	)
}

fn update_returning(
	tx: &Transaction<'_>,
	set_sql: &str,
	where_sql: &str,
	now_ms: i64,
) -> Result<Vec<TransferTask>, CoreError> {
	let sql =
		format!("UPDATE transfer_tasks SET {set_sql} WHERE {where_sql} RETURNING {TASK_COLS}");
	let mut tasks = query_tasks(tx, &sql, params![now_ms])?;
	tasks.sort_by(|a, b| (a.created_ts_ms, &a.task_id).cmp(&(b.created_ts_ms, &b.task_id)));
	Ok(tasks)
}

fn exec(tx: &Transaction<'_>, sql: &str, p: impl Params) -> Result<usize, CoreError> {
	tx.execute(sql, p).map_err(db_err)
}
fn cancel_task(tx: &Transaction<'_>, id: &str, reason: &str, now_ms: i64) -> Result<(), CoreError> {
	exec(tx, SQL_CANCEL_FILES, params![id])?;
	exec(tx, SQL_CANCEL_TASK, params![id, reason, now_ms])?;
	Ok(())
}
fn require_task(tx: &Transaction<'_>, id: &str) -> Result<TransferTask, CoreError> {
	tx_get_task(tx, id)?.ok_or_else(|| CoreError::Internal {
		reason: "task missing".to_owned(),
	})
}
fn check_endpoint(id: &str) -> Result<(), CoreError> {
	if id.len() != 64 || hex_to_fixed::<32>(id).is_err() {
		return Err(inv("endpoint_id must be 64 lowercase hex characters"));
	}
	Ok(())
}
fn to_i64(v: u64) -> Result<i64, CoreError> {
	i64::try_from(v).map_err(|_| inv("byte count exceeds i64::MAX"))
}
