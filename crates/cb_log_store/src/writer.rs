//! Background flush thread and the single-writer command channel for `logs.db`.

use std::{
	sync::{mpsc, Arc},
	thread::{self, JoinHandle},
	time::Duration,
};

use parking_lot::{Condvar, Mutex};
use rusqlite::{params, Connection, Statement};

use crate::db::{self, db_error, META_DROPPED_TOTAL, META_FLUSH_FAILURES, META_LAST_WARNING_MS};
use crate::reader;
use crate::ring::RingGate;
use crate::types::{LogRetention, LogStoreError, StoreLogLevel, StoreLogRecord, StoreLogSource};

/// Number of queued records that wakes the flush thread before the 100 ms tick.
pub(crate) const FLUSH_WAKE_THRESHOLD: usize = 64;

const FLUSH_INTERVAL: Duration = Duration::from_millis(100);
const FLUSH_BATCH_MAX: usize = 1024;
const DROP_WARN_INTERVAL_MS: i64 = 1000;
const RETRY_BASE_MS: u64 = 100;
const RETRY_MAX_MS: u64 = 1000;
const FLUSH_MAX_ATTEMPTS: u32 = 5;
const RETENTION_INTERVAL_MS: i64 = 1000;
const RETENTION_DELETE_BATCH: i64 = 1000;
const MS_PER_DAY: i64 = 86_400_000;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

const INSERT_LOG_SQL: &str = concat!(
	"INSERT INTO logs ",
	"(ts_ms, level, source, module, trace_id, profile_id, message, fields_json) ",
	"VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)"
);
const UPSERT_META_SQL: &str = "INSERT OR REPLACE INTO log_meta(key, value) VALUES (?1, ?2)";
const DELETE_OLD_AGE_SQL: &str = concat!(
	"DELETE FROM logs WHERE log_id IN ",
	"(SELECT log_id FROM logs WHERE ts_ms < ?1 ",
	"ORDER BY log_id ASC LIMIT ?2)"
);
const DELETE_OLDEST_SQL: &str = concat!(
	"DELETE FROM logs WHERE log_id IN ",
	"(SELECT log_id FROM logs ORDER BY log_id ASC LIMIT ?1)"
);

/// Mutating commands executed by the single writer thread on behalf of the client.
pub(crate) enum WriterCommand {
	Delete {
		log_ids: Vec<i64>,
		reply: mpsc::Sender<Result<u64, LogStoreError>>,
	},
	Prune {
		before_ts: i64,
		reply: mpsc::Sender<Result<u64, LogStoreError>>,
	},
}

struct WakeState {
	shutdown: bool,
	notify_pending: bool,
	commands: Vec<WriterCommand>,
}

/// Condvar-based wake channel shared by producers, client commands and the flush thread.
pub(crate) struct Wake {
	state: Mutex<WakeState>,
	condvar: Condvar,
}

impl Wake {
	pub(crate) fn new() -> Self {
		Self {
			state: Mutex::new(WakeState {
				shutdown: false,
				notify_pending: false,
				commands: Vec::new(),
			}),
			condvar: Condvar::new(),
		}
	}

	pub(crate) fn notify(&self) {
		{
			let mut state = self.state.lock();
			state.notify_pending = true;
		}
		self.condvar.notify_all();
	}

	pub(crate) fn request_shutdown(&self) {
		{
			let mut state = self.state.lock();
			state.shutdown = true;
			state.notify_pending = true;
		}
		self.condvar.notify_all();
	}

	fn is_shutdown(&self) -> bool {
		self.state.lock().shutdown
	}

	fn take_commands(&self) -> Vec<WriterCommand> {
		let mut state = self.state.lock();
		std::mem::take(&mut state.commands)
	}

	fn enqueue(&self, command: WriterCommand) {
		{
			let mut state = self.state.lock();
			state.commands.push(command);
			state.notify_pending = true;
		}
		self.condvar.notify_all();
	}

	fn wait_for_work(&self, timeout: Duration) {
		let mut state = self.state.lock();
		if state.shutdown || state.notify_pending || !state.commands.is_empty() {
			state.notify_pending = false;
			return;
		}
		let _ = self.condvar.wait_for(&mut state, timeout);
	}
}

impl Default for Wake {
	fn default() -> Self {
		Self::new()
	}
}

/// Spawns the named `cb-log-flush` thread that owns the only write connection.
pub(crate) fn spawn_flush_thread(
	conn: Connection,
	ring: Arc<Mutex<RingGate>>,
	wake: Arc<Wake>,
	retention: LogRetention,
) -> Result<JoinHandle<()>, LogStoreError> {
	thread::Builder::new()
		.name("cb-log-flush".to_owned())
		.spawn(move || {
			run_flush_loop(conn, &ring, &wake, &retention);
		})
		.map_err(|err| LogStoreError::Io {
			reason: format!("spawn log flush thread: {err}"),
		})
}

/// Sends a delete request to the writer thread and waits for its answer.
pub(crate) fn request_delete(wake: &Wake, log_ids: Vec<i64>) -> Result<u64, LogStoreError> {
	let (reply, response) = mpsc::channel();
	wake.enqueue(WriterCommand::Delete { log_ids, reply });
	await_command(response, "delete")
}

/// Sends a prune request to the writer thread and waits for its answer.
pub(crate) fn request_prune(wake: &Wake, before_ts: i64) -> Result<u64, LogStoreError> {
	let (reply, response) = mpsc::channel();
	wake.enqueue(WriterCommand::Prune { before_ts, reply });
	await_command(response, "prune")
}

fn await_command(
	response: mpsc::Receiver<Result<u64, LogStoreError>>,
	operation: &str,
) -> Result<u64, LogStoreError> {
	match response.recv_timeout(COMMAND_TIMEOUT) {
		Ok(result) => result,
		Err(_) => Err(LogStoreError::Db {
			reason: format!("log flush thread did not acknowledge {operation}"),
		}),
	}
}

struct FlushJob<'a> {
	batch: &'a [StoreLogRecord],
	warning: Option<&'a StoreLogRecord>,
	dropped_total: u64,
	flush_failures: u64,
	retention: Option<&'a LogRetention>,
}

fn run_flush_loop(
	mut conn: Connection,
	ring: &Mutex<RingGate>,
	wake: &Wake,
	retention: &LogRetention,
) {
	let mut pending_drops = 0u64;
	let mut last_warning_ms = reader::meta_i64(&conn, META_LAST_WARNING_MS)
		.ok()
		.flatten()
		.unwrap_or(0);
	let mut flush_failures = reader::meta_u64(&conn, META_FLUSH_FAILURES)
		.ok()
		.flatten()
		.unwrap_or(0);
	let mut last_retention_ms = 0i64;

	loop {
		for command in wake.take_commands() {
			handle_command(&mut conn, command);
		}

		let (batch, new_drops) = {
			let mut gate = ring.lock();
			gate.ring.drain_up_to(FLUSH_BATCH_MAX)
		};
		pending_drops = pending_drops.saturating_add(new_drops);

		let now = db::now_ms();
		let dropped_total = ring.lock().ring.dropped_total();
		let warn_due =
			pending_drops > 0 && now.saturating_sub(last_warning_ms) >= DROP_WARN_INTERVAL_MS;
		let warning = if warn_due {
			Some(build_warning_record(now, pending_drops, dropped_total))
		} else {
			None
		};
		let retention_due = now.saturating_sub(last_retention_ms) >= RETENTION_INTERVAL_MS
			&& (retention.max_rows.is_some() || retention.max_age_days.is_some());
		let need_write =
			!batch.is_empty() || warning.is_some() || retention_due || pending_drops > 0;

		if need_write {
			let job = FlushJob {
				batch: batch.as_slice(),
				warning: warning.as_ref(),
				dropped_total,
				flush_failures,
				retention: if retention_due { Some(retention) } else { None },
			};
			match run_job_with_retry(&mut conn, &job) {
				Ok(()) => {
					if warning.is_some() {
						pending_drops = 0;
						last_warning_ms = now;
					}
					if retention_due {
						last_retention_ms = now;
					}
				}
				Err(_) => {
					flush_failures = flush_failures.saturating_add(1);
					if !batch.is_empty() {
						let discarded = batch.len() as u64;
						ring.lock().ring.note_flush_dropped(discarded);
						pending_drops = pending_drops.saturating_add(discarded);
					}
					if retention_due {
						last_retention_ms = now;
					}
				}
			}
		}

		if wake.is_shutdown() {
			if ring.lock().ring.is_empty() {
				break;
			}
			continue;
		}

		if ring.lock().ring.len() >= FLUSH_WAKE_THRESHOLD {
			continue;
		}
		wake.wait_for_work(FLUSH_INTERVAL);
	}
}

fn handle_command(conn: &mut Connection, command: WriterCommand) {
	match command {
		WriterCommand::Delete { log_ids, reply } => {
			let result = reader::delete_by_ids(conn, &log_ids);
			let _ = reply.send(result);
		}
		WriterCommand::Prune { before_ts, reply } => {
			let result = reader::prune_before(conn, before_ts);
			let _ = reply.send(result);
		}
	}
}

fn run_job_with_retry(conn: &mut Connection, job: &FlushJob<'_>) -> Result<(), LogStoreError> {
	let mut attempt = 0u32;
	loop {
		attempt += 1;
		match run_job(conn, job) {
			Ok(()) => return Ok(()),
			Err(err) => {
				if attempt >= FLUSH_MAX_ATTEMPTS {
					return Err(db_error(err));
				}
				let backoff = RETRY_BASE_MS
					.saturating_mul(1u64 << (attempt - 1))
					.min(RETRY_MAX_MS);
				thread::sleep(Duration::from_millis(backoff));
			}
		}
	}
}

fn run_job(conn: &mut Connection, job: &FlushJob<'_>) -> rusqlite::Result<()> {
	let tx = conn.transaction()?;
	{
		let mut insert = tx.prepare(INSERT_LOG_SQL)?;
		for record in job.batch {
			insert_record(&mut insert, record)?;
		}
		if let Some(warning) = job.warning {
			insert_record(&mut insert, warning)?;
		}
	}
	set_meta(&tx, META_DROPPED_TOTAL, &job.dropped_total.to_string())?;
	set_meta(&tx, META_FLUSH_FAILURES, &job.flush_failures.to_string())?;
	if let Some(warning) = job.warning {
		set_meta(&tx, META_LAST_WARNING_MS, &warning.ts_ms.to_string())?;
	}
	if let Some(retention) = job.retention {
		apply_retention(&tx, retention)?;
	}
	tx.commit()
}

fn insert_record(statement: &mut Statement<'_>, record: &StoreLogRecord) -> rusqlite::Result<()> {
	statement.execute(params![
		record.ts_ms,
		record.level.as_i32(),
		record.source.as_i32(),
		record.module.as_str(),
		record.trace_id.as_deref(),
		record.profile_id.as_deref(),
		record.message.as_str(),
		record.fields_json.as_deref(),
	])?;
	Ok(())
}

fn set_meta(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
	conn.execute(UPSERT_META_SQL, params![key, value])?;
	Ok(())
}

fn apply_retention(conn: &Connection, retention: &LogRetention) -> rusqlite::Result<()> {
	if let Some(max_age_days) = retention.max_age_days {
		let max_age_ms = i64::from(max_age_days).saturating_mul(MS_PER_DAY);
		let cutoff = db::now_ms().saturating_sub(max_age_ms);
		conn.execute(DELETE_OLD_AGE_SQL, params![cutoff, RETENTION_DELETE_BATCH])?;
	}
	if let Some(max_rows) = retention.max_rows {
		let count: i64 = conn.query_row("SELECT COUNT(*) FROM logs", [], |row| row.get(0))?;
		let keep = i64::try_from(max_rows).unwrap_or(i64::MAX);
		let excess = count.saturating_sub(keep);
		if excess > 0 {
			let remove = excess.min(RETENTION_DELETE_BATCH);
			conn.execute(DELETE_OLDEST_SQL, params![remove])?;
		}
	}
	Ok(())
}

fn build_warning_record(ts_ms: i64, dropped_since_last: u64, dropped_total: u64) -> StoreLogRecord {
	let mut fields = serde_json::Map::new();
	fields.insert(
		"dropped_since_last".to_owned(),
		serde_json::Value::from(dropped_since_last),
	);
	fields.insert(
		"dropped_total".to_owned(),
		serde_json::Value::from(dropped_total),
	);
	StoreLogRecord {
		ts_ms,
		level: StoreLogLevel::Warn,
		source: StoreLogSource::LogStore,
		module: "cb_log_store".to_owned(),
		trace_id: None,
		profile_id: None,
		message: "log store dropped buffered log records".to_owned(),
		fields_json: Some(serde_json::Value::Object(fields).to_string()),
	}
}
