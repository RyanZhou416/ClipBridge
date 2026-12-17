//! 强类型事件载荷（Core 文档 §4.5.5）。
//!
//! `CoreEvent` / `CoreEventEnvelope` 从 `clipboard_types.rs` 迁入本模块，由
//! `types.rs` 与 `lib.rs` 保持同名重导出，外部路径（`cb_core_ffi::CoreEvent`、
//! `cb_core_ffi::CoreEventEnvelope`）不变。

use cb_core::api as core_api;

use crate::clipboard_types::{FetchFailureReason, HistoryItem};
use crate::peer_types::{PeerInfo, SpaceInfo, SyncPeerState};
use crate::policy_types::ProfilePolicy;
use crate::types::CorePhase;

macro_rules! to_ffi_arms {
	($value:expr; $($variant:ident { $($field:ident),* $(,)? }),+ $(,)?) => {
		match $value {
			$(
				core_api::CoreEvent::$variant { $($field),* } => CoreEvent::$variant {
					$($field: $field.into(),)*
				},
			)+
			_ => unreachable!("SpacesUpdated is converted explicitly"),
		}
	};
}

macro_rules! to_core_arms {
	($value:expr; $($variant:ident { $($field:ident),* $(,)? }),+ $(,)?) => {
		match $value {
			$(
				CoreEvent::$variant { $($field),* } => core_api::CoreEvent::$variant {
					$($field: $field.into(),)*
				},
			)+
			_ => unreachable!("SpacesUpdated is converted explicitly"),
		}
	};
}

/// 强类型事件载荷（Core 文档 §4.5.5）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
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

/// 事件信封：`seq` 在单实例内单调递增。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CoreEventEnvelope {
	pub seq: u64,
	pub ts_ms: i64,
	pub event: CoreEvent,
}

impl From<core_api::CoreEvent> for CoreEvent {
	fn from(value: core_api::CoreEvent) -> Self {
		match value {
			core_api::CoreEvent::SpacesUpdated { spaces } => Self::SpacesUpdated {
				spaces: spaces.into_iter().map(Into::into).collect(),
			},
			value => to_ffi_arms!(
				value;
				PhaseChanged { phase, reason },
				StreamGap { dropped_count },
				PolicyUpdated { policy },
				AccountKeyRotated { account_key_epoch },
				ItemAdded { item },
				ItemUpdated { item },
				ItemDeleted { item_id, tombstone_hlc_ts_ms, tombstone_hlc_counter },
				RepresentationReady {
					fetch_id,
					item_id,
					rep_index,
					blake3_hex,
					size_bytes,
					durable,
				},
				FetchFailed { fetch_id, item_id, rep_index, reason, message },
				PeerUpdated { peer },
				PeerPresenceChanged { endpoint_id, online, session_epoch },
				PendingPeerApproval { endpoint_id, device_name, sas, expires_ms },
				SyncUpdated { space_id, peer_endpoint_id, state, last_sync_ms },
				AccountPasswordRotated { endpoint_id },
			),
		}
	}
}

impl From<CoreEvent> for core_api::CoreEvent {
	fn from(value: CoreEvent) -> Self {
		match value {
			CoreEvent::SpacesUpdated { spaces } => Self::SpacesUpdated {
				spaces: spaces.into_iter().map(Into::into).collect(),
			},
			value => to_core_arms!(
				value;
				PhaseChanged { phase, reason },
				StreamGap { dropped_count },
				PolicyUpdated { policy },
				AccountKeyRotated { account_key_epoch },
				ItemAdded { item },
				ItemUpdated { item },
				ItemDeleted { item_id, tombstone_hlc_ts_ms, tombstone_hlc_counter },
				RepresentationReady {
					fetch_id,
					item_id,
					rep_index,
					blake3_hex,
					size_bytes,
					durable,
				},
				FetchFailed { fetch_id, item_id, rep_index, reason, message },
				PeerUpdated { peer },
				PeerPresenceChanged { endpoint_id, online, session_epoch },
				PendingPeerApproval { endpoint_id, device_name, sas, expires_ms },
				SyncUpdated { space_id, peer_endpoint_id, state, last_sync_ms },
				AccountPasswordRotated { endpoint_id },
			),
		}
	}
}

impl From<core_api::CoreEventEnvelope> for CoreEventEnvelope {
	fn from(value: core_api::CoreEventEnvelope) -> Self {
		Self {
			seq: value.seq,
			ts_ms: value.ts_ms,
			event: value.event.into(),
		}
	}
}

impl From<CoreEventEnvelope> for core_api::CoreEventEnvelope {
	fn from(value: CoreEventEnvelope) -> Self {
		Self {
			seq: value.seq,
			ts_ms: value.ts_ms,
			event: value.event.into(),
		}
	}
}
