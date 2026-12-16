//! UniFFI DTOs, error types and record normalisation for the independent log store.

use serde_json::Value;

/// Error type returned by every fallible [`crate::LogStoreClient`] entry point.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum LogStoreError {
	#[error("invalid argument: {reason}")]
	InvalidArgument { reason: String },
	#[error("io error: {reason}")]
	Io { reason: String },
	#[error("database error: {reason}")]
	Db { reason: String },
	#[error("log store has already been shut down")]
	AlreadyShutDown,
}

/// Unified five-level severity shared with the Core log stream.
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreLogLevel {
	Trace,
	Debug,
	Info,
	Warn,
	Error,
}

impl StoreLogLevel {
	/// Stable integer encoding persisted in `logs.level`.
	pub fn as_i32(self) -> i32 {
		match self {
			Self::Trace => 0,
			Self::Debug => 1,
			Self::Info => 2,
			Self::Warn => 3,
			Self::Error => 4,
		}
	}

	/// Decodes the integer encoding persisted in `logs.level`.
	pub fn from_i32(value: i32) -> Option<Self> {
		match value {
			0 => Some(Self::Trace),
			1 => Some(Self::Debug),
			2 => Some(Self::Info),
			3 => Some(Self::Warn),
			4 => Some(Self::Error),
			_ => None,
		}
	}
}

/// Origin of a log record; all sources share one bounded ring and one `dropped_total`.
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreLogSource {
	Core,
	HostILogger,
	OsLog,
	Bootstrap,
	LogStore,
}

impl StoreLogSource {
	/// Stable integer encoding persisted in `logs.source`.
	pub fn as_i32(self) -> i32 {
		match self {
			Self::Core => 0,
			Self::HostILogger => 1,
			Self::OsLog => 2,
			Self::Bootstrap => 3,
			Self::LogStore => 4,
		}
	}

	/// Decodes the integer encoding persisted in `logs.source`.
	pub fn from_i32(value: i32) -> Option<Self> {
		match value {
			0 => Some(Self::Core),
			1 => Some(Self::HostILogger),
			2 => Some(Self::OsLog),
			3 => Some(Self::Bootstrap),
			4 => Some(Self::LogStore),
			_ => None,
		}
	}
}

/// A log record as pushed by Core, the host logger, OSLog and pre-start buffering.
#[derive(uniffi::Record, Clone, Debug)]
pub struct StoreLogRecord {
	pub ts_ms: i64,
	pub level: StoreLogLevel,
	pub source: StoreLogSource,
	pub module: String,
	pub trace_id: Option<String>,
	pub profile_id: Option<String>,
	pub message: String,
	pub fields_json: Option<String>,
}

/// A persisted log record with its globally monotonic `log_id`.
#[derive(uniffi::Record, Clone, Debug)]
pub struct StoredLogEntry {
	pub log_id: i64,
	pub ts_ms: i64,
	pub level: StoreLogLevel,
	pub source: StoreLogSource,
	pub module: String,
	pub trace_id: Option<String>,
	pub profile_id: Option<String>,
	pub message: String,
	pub fields_json: Option<String>,
}

/// Bounded retention policy applied by the flush thread.
#[derive(uniffi::Record, Clone, Debug, Default)]
pub struct LogRetention {
	pub max_rows: Option<u64>,
	pub max_age_days: Option<u32>,
}

/// Filter and keyset-pagination query. `limit` is clamped to `1..=2000`.
#[derive(uniffi::Record, Clone, Debug, Default)]
pub struct LogQuery {
	pub after_id: Option<i64>,
	pub before_id: Option<i64>,
	pub min_level: Option<StoreLogLevel>,
	pub source: Option<StoreLogSource>,
	pub module_prefix: Option<String>,
	pub trace_id: Option<String>,
	pub profile_id: Option<String>,
	pub start_ms: Option<i64>,
	pub end_ms: Option<i64>,
	pub keyword: Option<String>,
	pub limit: u32,
}

/// One page of records in ascending `log_id` order.
#[derive(uniffi::Record, Clone, Debug)]
pub struct LogPage {
	pub entries: Vec<StoredLogEntry>,
	pub next_after_id: Option<i64>,
	pub has_more: bool,
}

/// Health counters surfaced to the host log page.
#[derive(uniffi::Record, Clone, Debug)]
pub struct LogStats {
	pub total_rows: u64,
	pub db_bytes: u64,
	pub dropped_total: u64,
	pub flush_failures: u64,
}

const MAX_MODULE_BYTES: usize = 128;
const MAX_TRACE_ID_BYTES: usize = 64;
const MAX_MESSAGE_BYTES: usize = 8192;
const MAX_FIELDS_JSON_BYTES: usize = 8192;

/// Applies the fixed field limits, truncating on UTF-8 boundaries.
///
/// `fields_json` must stay a valid JSON object, otherwise it is dropped rather than
/// forwarded as malformed metadata.
pub(crate) fn sanitize_record(mut record: StoreLogRecord) -> StoreLogRecord {
	let module = std::mem::take(&mut record.module);
	record.module = truncate_utf8(module, MAX_MODULE_BYTES);
	record.trace_id = record
		.trace_id
		.take()
		.map(|trace_id| truncate_utf8(trace_id, MAX_TRACE_ID_BYTES));
	let message = std::mem::take(&mut record.message);
	record.message = truncate_utf8(message, MAX_MESSAGE_BYTES);
	record.fields_json = sanitize_fields_json(record.fields_json.take());
	record
}

fn sanitize_fields_json(fields_json: Option<String>) -> Option<String> {
	let value = truncate_utf8(fields_json?, MAX_FIELDS_JSON_BYTES);
	match serde_json::from_str::<Value>(&value) {
		Ok(Value::Object(_)) => Some(value),
		_ => None,
	}
}

fn truncate_utf8(value: String, max_bytes: usize) -> String {
	if value.len() <= max_bytes {
		return value;
	}
	let mut end = max_bytes;
	while end > 0 && !value.is_char_boundary(end) {
		end -= 1;
	}
	let mut truncated = value;
	truncated.truncate(end);
	truncated
}
