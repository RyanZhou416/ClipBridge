use super::error::CoreError;
use super::types::CorePhase;
use crate::policy::ProfilePolicy;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
	Trace,
	Debug,
	Info,
	Warn,
	Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogSource {
	Core,
	HostILogger,
	OsLog,
	Bootstrap,
	LogStore,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
	pub ts_ms: i64,
	pub level: LogLevel,
	pub source: LogSource,
	pub module: String,
	pub trace_id: Option<String>,
	pub profile_id: Option<String>,
	pub message: String,
	pub fields_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
// PolicyUpdated carries the typed snapshot required by the event contract.
#[allow(clippy::large_enum_variant)]
pub enum CoreEvent {
	PhaseChanged {
		phase: CorePhase,
		reason: Option<String>,
	},
	StreamGap {
		dropped_count: u64,
	},
	PolicyUpdated {
		policy: ProfilePolicy,
	},
	AccountKeyRotated {
		account_key_epoch: u64,
	},
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreEventEnvelope {
	pub seq: u64,
	pub ts_ms: i64,
	pub event: CoreEvent,
}

pub trait KeyStorePort: Send + Sync {
	fn load_device_key(&self, profile_id: &str) -> Result<Option<Vec<u8>>, CoreError>;

	fn store_device_key(&self, profile_id: &str, key: &[u8]) -> Result<(), CoreError>;

	fn delete_device_key(&self, profile_id: &str) -> Result<(), CoreError>;
}

pub trait EventSinkPort: Send + Sync {
	fn on_event(&self, envelope: CoreEventEnvelope);
}

pub trait LogSinkPort: Send + Sync {
	fn on_log_batch(&self, records: Vec<LogRecord>);
}
