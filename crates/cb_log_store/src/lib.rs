#![forbid(unsafe_code)]

//! Independent, bounded, SQLite-backed log store exported as its own UniFFI
//! namespace. It owns only the `logs.db` schema and is deliberately decoupled
//! from `cb_core`; `cb_core_ffi` links it into the single native delivery library.

uniffi::setup_scaffolding!("cb_log_store");

mod db;
mod reader;
mod ring;
mod types;
mod writer;

use std::{path::PathBuf, sync::Arc, thread::JoinHandle};

use parking_lot::Mutex;

use crate::ring::RingGate;
use crate::types::sanitize_record;
use crate::writer::{Wake, FLUSH_WAKE_THRESHOLD};

pub use crate::types::LogPage;
pub use crate::types::LogQuery;
pub use crate::types::LogRetention;
pub use crate::types::LogStats;
pub use crate::types::LogStoreError;
pub use crate::types::StoreLogLevel;
pub use crate::types::StoreLogRecord;
pub use crate::types::StoreLogSource;
pub use crate::types::StoredLogEntry;

/// Keeps this crate's `#[no_mangle]` UniFFI scaffolding reachable when
/// `cb_core_ffi` links the rlib into the single native delivery library.
///
/// The call is deliberately `#[inline(never)]`, so an optimizing build cannot
/// erase the reference to the namespace metadata and re-export helper.
#[inline(never)]
pub fn __force_link() {
	let _ = std::hint::black_box(&UNIFFI_META_NAMESPACE_CB_LOG_STORE);
	let _ = std::hint::black_box(uniffi_reexport_hack as fn());
}

/// Client for the independent log store.
///
/// `new` only creates the ring so pre-start logs can be buffered; `start` opens
/// `logs.db` and launches the single flush thread. `push`/`push_batch` never
/// touch SQLite. Reads remain available after `flush_and_shutdown` for diagnostics.
#[derive(uniffi::Object)]
pub struct LogStoreClient {
	log_dir: PathBuf,
	retention: LogRetention,
	ring: Arc<Mutex<RingGate>>,
	wake: Arc<Wake>,
	lifecycle: Mutex<Lifecycle>,
	db_path: Mutex<Option<PathBuf>>,
}

struct Lifecycle {
	phase: Phase,
	worker: Option<JoinHandle<()>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
	NotStarted,
	Running,
	ShuttingDown,
	Shutdown,
}

impl LogStoreClient {
	fn reader_db_path(&self) -> Result<PathBuf, LogStoreError> {
		let db_path = self.db_path.lock().clone();
		match db_path {
			Some(path) => Ok(path),
			None => Err(not_started()),
		}
	}
}

#[uniffi::export]
impl LogStoreClient {
	/// Creates the client and its pre-start buffer without opening the database.
	#[uniffi::constructor]
	pub fn new(log_dir: String, retention: LogRetention) -> Result<Arc<Self>, LogStoreError> {
		if log_dir.trim().is_empty() {
			return Err(LogStoreError::InvalidArgument {
				reason: "log_dir must not be empty".to_owned(),
			});
		}
		Ok(Arc::new(Self {
			log_dir: PathBuf::from(log_dir),
			retention,
			ring: Arc::new(Mutex::new(RingGate::new())),
			wake: Arc::new(Wake::new()),
			lifecycle: Mutex::new(Lifecycle {
				phase: Phase::NotStarted,
				worker: None,
			}),
			db_path: Mutex::new(None),
		}))
	}

	/// Opens `logs.db` and starts the flush thread; idempotent while running.
	pub fn start(&self) -> Result<(), LogStoreError> {
		let mut lifecycle = self.lifecycle.lock();
		match lifecycle.phase {
			Phase::Running => return Ok(()),
			Phase::ShuttingDown | Phase::Shutdown => return Err(LogStoreError::AlreadyShutDown),
			Phase::NotStarted => {}
		}
		let (conn, db_path) = db::open_writer_db(&self.log_dir)?;
		let handle = writer::spawn_flush_thread(
			conn,
			Arc::clone(&self.ring),
			Arc::clone(&self.wake),
			self.retention.clone(),
		)?;
		*self.db_path.lock() = Some(db_path);
		lifecycle.worker = Some(handle);
		lifecycle.phase = Phase::Running;
		Ok(())
	}

	/// Non-blocking enqueue; returns whether the record was retained by the ring.
	pub fn push(&self, record: StoreLogRecord) -> bool {
		let record = sanitize_record(record);
		let (retained, notify) = {
			let mut gate = self.ring.lock();
			if !gate.accepting {
				return false;
			}
			let retained = gate.ring.push(record);
			(retained, gate.ring.len() >= FLUSH_WAKE_THRESHOLD)
		};
		if notify {
			self.wake.notify();
		}
		retained
	}

	/// Non-blocking enqueue of a batch; returns how many records were retained.
	pub fn push_batch(&self, records: Vec<StoreLogRecord>) -> u32 {
		let mut retained = 0u32;
		let notify = {
			let mut gate = self.ring.lock();
			if !gate.accepting {
				return 0;
			}
			for record in records {
				let record = sanitize_record(record);
				if gate.ring.push(record) {
					retained = retained.saturating_add(1);
				}
			}
			gate.ring.len() >= FLUSH_WAKE_THRESHOLD
		};
		if notify {
			self.wake.notify();
		}
		retained
	}

	/// Queries persisted records; `limit` is clamped to `1..=2000`.
	pub fn query(&self, query: LogQuery) -> Result<LogPage, LogStoreError> {
		let db_path = self.reader_db_path()?;
		let conn = db::open_reader_db(&db_path)?;
		reader::query_logs(&conn, &query)
	}

	/// Returns persisted row, size and health counters.
	pub fn stats(&self) -> Result<LogStats, LogStoreError> {
		let db_path = self.reader_db_path()?;
		let conn = db::open_reader_db(&db_path)?;
		reader::read_stats(&conn, &db_path)
	}

	/// Deletes specific records through the single writer thread.
	pub fn delete_ids(&self, log_ids: Vec<i64>) -> Result<u64, LogStoreError> {
		let lifecycle = self.lifecycle.lock();
		match lifecycle.phase {
			Phase::Running => {}
			Phase::NotStarted => return Err(not_started()),
			Phase::ShuttingDown | Phase::Shutdown => return Err(LogStoreError::AlreadyShutDown),
		}
		writer::request_delete(&self.wake, log_ids)
	}

	/// Deletes every record older than `ts_ms` through the single writer thread.
	pub fn prune_before(&self, ts_ms: i64) -> Result<u64, LogStoreError> {
		let lifecycle = self.lifecycle.lock();
		match lifecycle.phase {
			Phase::Running => {}
			Phase::NotStarted => return Err(not_started()),
			Phase::ShuttingDown | Phase::Shutdown => return Err(LogStoreError::AlreadyShutDown),
		}
		writer::request_prune(&self.wake, ts_ms)
	}

	/// Drains the ring, flushes the last batch and joins the writer thread; idempotent.
	pub fn flush_and_shutdown(&self) -> Result<(), LogStoreError> {
		let mut lifecycle = self.lifecycle.lock();
		match lifecycle.phase {
			Phase::Shutdown => return Ok(()),
			Phase::NotStarted => {
				lifecycle.phase = Phase::Shutdown;
				self.ring.lock().accepting = false;
				return Ok(());
			}
			Phase::ShuttingDown | Phase::Running => {}
		}
		lifecycle.phase = Phase::ShuttingDown;
		self.ring.lock().accepting = false;
		self.wake.request_shutdown();
		let joined = match lifecycle.worker.take() {
			Some(handle) => handle.join().is_ok(),
			None => true,
		};
		lifecycle.phase = Phase::Shutdown;
		if joined {
			Ok(())
		} else {
			Err(LogStoreError::Db {
				reason: "log flush thread panicked".to_owned(),
			})
		}
	}
}

fn not_started() -> LogStoreError {
	LogStoreError::InvalidArgument {
		reason: "log store has not been started".to_owned(),
	}
}

#[cfg(test)]
mod tests {
	use std::{
		sync::Arc,
		thread,
		time::{Duration, Instant},
	};

	use tempfile::TempDir;

	use super::*;

	fn record(
		level: StoreLogLevel,
		source: StoreLogSource,
		module: &str,
		message: &str,
	) -> StoreLogRecord {
		StoreLogRecord {
			ts_ms: 1_700_000_000_000,
			level,
			source,
			module: module.to_owned(),
			trace_id: None,
			profile_id: None,
			message: message.to_owned(),
			fields_json: None,
		}
	}

	fn core_info(module: &str, message: &str) -> StoreLogRecord {
		record(StoreLogLevel::Info, StoreLogSource::Core, module, message)
	}

	fn host_info(module: &str, message: &str) -> StoreLogRecord {
		record(
			StoreLogLevel::Info,
			StoreLogSource::HostILogger,
			module,
			message,
		)
	}

	fn query(limit: u32) -> LogQuery {
		LogQuery {
			limit,
			..LogQuery::default()
		}
	}

	fn new_store(dir: &TempDir, retention: LogRetention) -> Arc<LogStoreClient> {
		let log_dir = dir.path().to_string_lossy().into_owned();
		let result = LogStoreClient::new(log_dir, retention);
		result.expect("construct log store")
	}

	fn wait_until<F: Fn() -> bool>(what: &str, condition: F) {
		let deadline = Instant::now() + Duration::from_secs(10);
		while !condition() {
			if Instant::now() >= deadline {
				panic!("timed out waiting for {what}");
			}
			thread::sleep(Duration::from_millis(10));
		}
	}

	fn count_rows(store: &LogStoreClient) -> u64 {
		match store.stats() {
			Ok(stats) => stats.total_rows,
			Err(_) => 0,
		}
	}

	fn wait_total(store: &LogStoreClient, expected: u64) {
		wait_until("flushed rows", || count_rows(store) == expected);
	}

	fn read_all(store: &LogStoreClient) -> Vec<StoredLogEntry> {
		let mut entries = Vec::new();
		let mut after_id = None;
		loop {
			let mut q = query(2000);
			q.after_id = after_id;
			let page = store.query(q).expect("query page");
			entries.extend(page.entries);
			if !page.has_more {
				break;
			}
			after_id = page.next_after_id;
		}
		entries
	}

	fn message_list(entries: &[StoredLogEntry]) -> String {
		let messages: Vec<String> = entries.iter().map(|entry| entry.message.clone()).collect();
		messages.join(",")
	}

	#[test]
	fn prestart_buffer_flushes_in_order() {
		let dir = tempfile::tempdir().expect("temp dir");
		let store = new_store(&dir, LogRetention::default());
		for index in 0..5 {
			let mut entry = core_info("boot", &format!("boot-{index}"));
			entry.source = StoreLogSource::Bootstrap;
			assert!(store.push(entry));
		}
		store.start().expect("start");
		wait_total(&store, 5);
		let entries = read_all(&store);
		assert_eq!(message_list(&entries), "boot-0,boot-1,boot-2,boot-3,boot-4");
		for pair in entries.windows(2) {
			assert!(pair[0].log_id < pair[1].log_id);
		}
		store.flush_and_shutdown().expect("shutdown");
	}

	#[test]
	fn full_ring_evicts_low_level_records_and_writes_warning() {
		let dir = tempfile::tempdir().expect("temp dir");
		let store = new_store(&dir, LogRetention::default());
		let capacity = crate::ring::DEFAULT_RING_CAPACITY;
		let mut expected = Vec::new();
		for index in 0..capacity {
			let level = if index == 0 {
				StoreLogLevel::Trace
			} else if index == 1 {
				StoreLogLevel::Debug
			} else {
				StoreLogLevel::Info
			};
			let message = format!("rec-{index}");
			assert!(store.push(record(level, StoreLogSource::Core, "mod", &message)));
			expected.push(message);
		}
		assert!(store.push(core_info("mod", "overflow-1")));
		assert!(store.push(core_info("mod", "overflow-2")));
		expected.remove(0);
		expected.remove(0);
		expected.push("overflow-1".to_owned());
		expected.push("overflow-2".to_owned());

		store.start().expect("start");
		wait_total(&store, (capacity + 1) as u64);
		let stats = store.stats().expect("stats");
		assert_eq!(stats.dropped_total, 2);
		assert_eq!(stats.flush_failures, 0);

		let mut warning_query = query(10);
		warning_query.source = Some(StoreLogSource::LogStore);
		warning_query.min_level = Some(StoreLogLevel::Warn);
		let warning_page = store.query(warning_query).expect("warning query");
		assert_eq!(warning_page.entries.len(), 1);
		let warning = &warning_page.entries[0];
		assert_eq!(warning.level, StoreLogLevel::Warn);
		assert_eq!(warning.module, "cb_log_store");
		let raw_fields = warning.fields_json.as_deref().expect("fields");
		let fields: serde_json::Value = serde_json::from_str(raw_fields).expect("json");
		assert_eq!(fields["dropped_since_last"], serde_json::Value::from(2u64));
		assert_eq!(fields["dropped_total"], serde_json::Value::from(2u64));

		let entries = read_all(&store);
		let kept: Vec<StoredLogEntry> = entries
			.into_iter()
			.filter(|entry| entry.source != StoreLogSource::LogStore)
			.collect();
		assert_eq!(message_list(&kept), expected.join(","));
		assert!(!kept.iter().any(|entry| entry.message == "rec-0"));
		assert!(!kept.iter().any(|entry| entry.message == "rec-1"));
		store.flush_and_shutdown().expect("shutdown");
	}

	#[test]
	fn query_filters_and_keyset_pagination() {
		let dir = tempfile::tempdir().expect("temp dir");
		let store = new_store(&dir, LogRetention::default());
		let first = core_info("cb_core::net", "alpha needle");
		let mut second = core_info("cb_core::net", "beta");
		second.level = StoreLogLevel::Warn;
		let mut third = core_info("cb_core::store", "gamma");
		third.level = StoreLogLevel::Error;
		let mut fourth = host_info("shell::ui", "delta");
		fourth.level = StoreLogLevel::Debug;
		let mut fifth = host_info("shell::ui", "epsilon");
		fifth.level = StoreLogLevel::Trace;
		let mut sixth = core_info("shell::log", "progress 100% done");
		sixth.source = StoreLogSource::OsLog;
		for entry in [first, second, third, fourth, fifth, sixth] {
			assert!(store.push(entry));
		}
		store.start().expect("start");
		wait_total(&store, 6);
		let entries = read_all(&store);
		let ids: Vec<i64> = entries.iter().map(|entry| entry.log_id).collect();

		let mut q = query(50);
		q.after_id = Some(ids[0]);
		let page = store.query(q).expect("after_id query");
		assert_eq!(
			message_list(&page.entries),
			"beta,gamma,delta,epsilon,progress 100% done"
		);

		let mut q = query(50);
		q.min_level = Some(StoreLogLevel::Warn);
		let page = store.query(q).expect("min_level query");
		assert_eq!(message_list(&page.entries), "beta,gamma");

		let mut q = query(50);
		q.source = Some(StoreLogSource::HostILogger);
		let page = store.query(q).expect("source query");
		assert_eq!(message_list(&page.entries), "delta,epsilon");

		let mut q = query(50);
		q.module_prefix = Some("cb_core".to_owned());
		let page = store.query(q).expect("module_prefix query");
		assert_eq!(message_list(&page.entries), "alpha needle,beta,gamma");

		let mut q = query(50);
		q.keyword = Some("needle".to_owned());
		let page = store.query(q).expect("keyword query");
		assert_eq!(message_list(&page.entries), "alpha needle");

		let mut q = query(50);
		q.keyword = Some("100%".to_owned());
		let page = store.query(q).expect("keyword escape query");
		assert_eq!(message_list(&page.entries), "progress 100% done");

		let first_page = store.query(query(2)).expect("first page");
		assert_eq!(message_list(&first_page.entries), "alpha needle,beta");
		assert!(first_page.has_more);
		assert_eq!(first_page.next_after_id, Some(ids[1]));
		let mut q = query(2);
		q.after_id = first_page.next_after_id;
		let second_page = store.query(q).expect("second page");
		assert_eq!(message_list(&second_page.entries), "gamma,delta");
		assert!(second_page.has_more);
		let mut q = query(2);
		q.after_id = second_page.next_after_id;
		let third_page = store.query(q).expect("third page");
		assert_eq!(
			message_list(&third_page.entries),
			"epsilon,progress 100% done"
		);
		assert!(!third_page.has_more);
		assert_eq!(third_page.next_after_id, Some(ids[5]));

		let clamped = store.query(query(0)).expect("clamped query");
		assert_eq!(clamped.entries.len(), 1);
		assert!(clamped.has_more);
		store.flush_and_shutdown().expect("shutdown");
	}

	#[test]
	fn delete_ids_does_not_resurrect_or_reuse_ids() {
		let dir = tempfile::tempdir().expect("temp dir");
		let store = new_store(&dir, LogRetention::default());
		for index in 0..5 {
			assert!(store.push(core_info("m", &format!("m-{index}"))));
		}
		store.start().expect("start");
		wait_total(&store, 5);
		let entries = read_all(&store);
		let ids: Vec<i64> = entries.iter().map(|entry| entry.log_id).collect();
		let deleted = store
			.delete_ids(vec![ids[1], ids[3], ids[3]])
			.expect("delete ids");
		assert_eq!(deleted, 2);
		let remaining = read_all(&store);
		let remaining_ids: Vec<i64> = remaining.iter().map(|entry| entry.log_id).collect();
		assert_eq!(remaining_ids, [ids[0], ids[2], ids[4]]);
		assert_eq!(store.stats().expect("stats").total_rows, 3);

		assert!(store.push(core_info("m", "m-new")));
		wait_total(&store, 4);
		let after = read_all(&store);
		let newest = after.last().expect("newest entry");
		let previous_max = *ids.iter().max().expect("max id");
		assert_eq!(newest.message, "m-new");
		assert!(newest.log_id > previous_max);
		assert!(after
			.iter()
			.all(|entry| entry.log_id != ids[1] && entry.log_id != ids[3]));
		store.flush_and_shutdown().expect("shutdown");
	}

	#[test]
	fn shutdown_is_idempotent_and_persists_the_last_batch() {
		let dir = tempfile::tempdir().expect("temp dir");
		let store = new_store(&dir, LogRetention::default());
		store.start().expect("start");
		let mut expected = Vec::new();
		for index in 0..3 {
			let message = format!("live-{index}");
			assert!(store.push(core_info("live", &message)));
			expected.push(message);
		}
		wait_total(&store, 3);
		for index in 0..48 {
			let message = format!("final-{index}");
			assert!(store.push(core_info("final", &message)));
			expected.push(message);
		}
		store.flush_and_shutdown().expect("shutdown");
		store.flush_and_shutdown().expect("second shutdown");
		assert!(!store.push(core_info("closed", "after shutdown")));
		assert!(matches!(store.start(), Err(LogStoreError::AlreadyShutDown)));
		let entries = read_all(&store);
		assert_eq!(entries.len(), 51);
		assert_eq!(message_list(&entries), expected.join(","));
	}

	#[test]
	fn retention_max_rows_keeps_the_newest_rows() {
		let dir = tempfile::tempdir().expect("temp dir");
		let retention = LogRetention {
			max_rows: Some(3),
			max_age_days: None,
		};
		let store = new_store(&dir, retention);
		for index in 0..6 {
			assert!(store.push(core_info("retention", &format!("row-{index}"))));
		}
		store.start().expect("start");
		wait_until("retention", || count_rows(&store) == 3);
		let entries = read_all(&store);
		assert_eq!(message_list(&entries), "row-3,row-4,row-5");
		store.flush_and_shutdown().expect("shutdown");
	}
}
