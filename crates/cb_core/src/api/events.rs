use super::clipboard_types::{FetchFailureReason, HistoryItem};
use super::error::CoreError;
use super::types::{CorePhase, PeerInfo, SpaceInfo, SyncPeerState};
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
	ItemAdded {
		item: HistoryItem,
	},
	ItemUpdated {
		item: HistoryItem,
	},
	ItemDeleted {
		item_id: String,
		tombstone_hlc_ts_ms: i64,
		tombstone_hlc_counter: u32,
	},
	RepresentationReady {
		fetch_id: String,
		item_id: String,
		rep_index: u32,
		blake3_hex: String,
		size_bytes: u64,
		durable: bool,
	},
	FetchFailed {
		fetch_id: String,
		item_id: String,
		rep_index: u32,
		reason: FetchFailureReason,
		message: Option<String>,
	},
	PeerUpdated {
		peer: PeerInfo,
	},
	PeerPresenceChanged {
		endpoint_id: String,
		online: bool,
		session_epoch: u64,
	},
	PendingPeerApproval {
		endpoint_id: String,
		device_name: String,
		sas: String,
		expires_ms: i64,
	},
	SpacesUpdated {
		spaces: Vec<SpaceInfo>,
	},
	SyncUpdated {
		space_id: String,
		peer_endpoint_id: String,
		state: SyncPeerState,
		last_sync_ms: i64,
	},
	AccountPasswordRotated {
		endpoint_id: String,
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
