//! 剪贴板域 UniFFI 控制面 DTO 与强类型 `CoreEvent`（Core 文档 §4.5.4 / §4.5.5）。
//!
//! 每个类型与 `cb_core::api` / `cb_core::api::clipboard_types` 的同名类型字段一一
//! 对应；只承载文本与数值，严禁出现原始字节数组或 Base64 正文。

use cb_core::api as core_api;
use cb_core::api::{
	FetchFailureReason as CoreFetchFailureReason, ItemKind as CoreItemKind,
	RepresentationState as CoreRepresentationState,
};

use crate::policy_types::ProfilePolicy;
use crate::types::CorePhase;

macro_rules! conv {
	(id, $value:expr) => {
		$value.into()
	};
	(opt, $value:expr) => {
		$value.map(Into::into)
	};
	(vec, $value:expr) => {
		$value.into_iter().map(Into::into).collect()
	};
}

macro_rules! mirror_record {
	($core:ty => $ffi:ty { $($field:ident: $kind:ident),+ $(,)? }) => {
		impl From<$core> for $ffi {
			fn from(value: $core) -> Self {
				Self { $($field: conv!($kind, value.$field),)+ }
			}
		}
		impl From<$ffi> for $core {
			fn from(value: $ffi) -> Self {
				Self { $($field: conv!($kind, value.$field),)+ }
			}
		}
	};
}

macro_rules! mirror_enum {
	($core:ident => $ffi:ident { $($variant:ident),+ $(,)? }) => {
		impl From<$core> for $ffi {
			fn from(value: $core) -> Self {
				match value { $($core::$variant => $ffi::$variant,)+ }
			}
		}
		impl From<$ffi> for $core {
			fn from(value: $ffi) -> Self {
				match value { $($ffi::$variant => $core::$variant,)+ }
			}
		}
	};
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ItemKind {
	Text,
	RichText,
	Image,
	FileList,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LocalRepresentation {
	pub rep_index: u32,
	pub mime: String,
	pub rel_name: Option<String>,
	pub blake3_hex: String,
	pub size_bytes: u64,
	pub ingest_lease_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ClipboardMeta {
	pub kind: ItemKind,
	pub representations: Vec<LocalRepresentation>,
	pub preview_text: Option<String>,
	pub search_text: Option<String>,
	pub acknowledge_over_soft: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct IngestOutcome {
	pub item_id: String,
	pub total_bytes: u64,
	pub representation_count: u32,
	pub over_soft_limit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HistoryCursor {
	pub sort_ts_ms: i64,
	pub item_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HistoryQuery {
	pub space_id: Option<String>,
	pub limit: Option<u32>,
	pub cursor: Option<HistoryCursor>,
	pub kind: Option<ItemKind>,
	pub origin_device_id: Option<String>,
	pub pinned_only: bool,
	pub from_ms: Option<i64>,
	pub to_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum RepresentationState {
	Ready,
	Partial,
	Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RepresentationInfo {
	pub rep_index: u32,
	pub mime: String,
	pub rel_name: Option<String>,
	pub blake3_hex: String,
	pub size_bytes: u64,
	pub state: RepresentationState,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HistoryItem {
	pub item_id: String,
	pub space_id: String,
	pub kind: ItemKind,
	pub origin_device_id: String,
	pub sort_ts_ms: i64,
	pub total_bytes: u64,
	pub preview_text: Option<String>,
	pub preview_thumb_hash: Option<String>,
	pub pinned: bool,
	pub representations: Vec<RepresentationInfo>,
	pub created_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HistoryPage {
	pub items: Vec<HistoryItem>,
	pub next_cursor: Option<HistoryCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SearchQuery {
	pub query: String,
	pub space_id: Option<String>,
	pub kind: Option<ItemKind>,
	pub origin_device_id: Option<String>,
	pub pinned_only: bool,
	pub from_ms: Option<i64>,
	pub to_ms: Option<i64>,
	pub candidate_window: Option<u32>,
	pub limit: Option<u32>,
	pub cursor: Option<HistoryCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SearchPage {
	pub items: Vec<HistoryItem>,
	pub next_cursor: Option<HistoryCursor>,
	pub candidate_window: u32,
	pub window_exhausted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FetchRequest {
	pub item_id: String,
	pub rep_index: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FetchHandle {
	pub fetch_id: String,
	pub item_id: String,
	pub rep_index: u32,
	pub blake3_hex: String,
	pub size_bytes: u64,
	pub already_ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ItemPinOutcome {
	pub item_id: String,
	pub pinned: bool,
	pub changed: bool,
	pub pin_hlc_ts_ms: i64,
	pub pin_hlc_counter: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DeleteOutcome {
	pub item_id: String,
	pub already_deleted: bool,
	pub tombstone_hlc_ts_ms: i64,
	pub tombstone_hlc_counter: u32,
	pub released_blob_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct EvictOutcome {
	pub item_id: String,
	pub evicted_blobs: u32,
	pub skipped_shared_blobs: u32,
	pub skipped_leased_blobs: u32,
	pub skipped_local_source: u32,
	pub freed_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ExportedFile {
	pub rep_index: u32,
	pub rel_name: String,
	pub exported_path: String,
	pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ExportLease {
	pub export_id: String,
	pub item_id: String,
	pub files: Vec<ExportedFile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FetchFailureReason {
	Offline,
	Timeout,
	Canceled,
	Denied,
	Storage,
	Protocol,
	Internal,
}

mirror_enum!(CoreItemKind => ItemKind { Text, RichText, Image, FileList });
mirror_enum!(CoreRepresentationState => RepresentationState { Ready, Partial, Missing });
mirror_enum!(CoreFetchFailureReason => FetchFailureReason {
	Offline,
	Timeout,
	Canceled,
	Denied,
	Storage,
	Protocol,
	Internal,
});

mirror_record!(core_api::LocalRepresentation => LocalRepresentation {
	rep_index: id,
	mime: id,
	rel_name: id,
	blake3_hex: id,
	size_bytes: id,
	ingest_lease_id: id,
});

mirror_record!(core_api::ClipboardMeta => ClipboardMeta {
	kind: id,
	representations: vec,
	preview_text: id,
	search_text: id,
	acknowledge_over_soft: id,
});

mirror_record!(core_api::IngestOutcome => IngestOutcome {
	item_id: id,
	total_bytes: id,
	representation_count: id,
	over_soft_limit: id,
});

mirror_record!(core_api::HistoryCursor => HistoryCursor { sort_ts_ms: id, item_id: id });

mirror_record!(core_api::HistoryQuery => HistoryQuery {
	space_id: id,
	limit: id,
	cursor: opt,
	kind: opt,
	origin_device_id: id,
	pinned_only: id,
	from_ms: id,
	to_ms: id,
});

mirror_record!(core_api::RepresentationInfo => RepresentationInfo {
	rep_index: id,
	mime: id,
	rel_name: id,
	blake3_hex: id,
	size_bytes: id,
	state: id,
});

mirror_record!(core_api::HistoryItem => HistoryItem {
	item_id: id,
	space_id: id,
	kind: id,
	origin_device_id: id,
	sort_ts_ms: id,
	total_bytes: id,
	preview_text: id,
	preview_thumb_hash: id,
	pinned: id,
	representations: vec,
	created_ms: id,
});

mirror_record!(core_api::HistoryPage => HistoryPage {
	items: vec,
	next_cursor: opt,
});

mirror_record!(core_api::SearchQuery => SearchQuery {
	query: id,
	space_id: id,
	kind: opt,
	origin_device_id: id,
	pinned_only: id,
	from_ms: id,
	to_ms: id,
	candidate_window: id,
	limit: id,
	cursor: opt,
});

mirror_record!(core_api::SearchPage => SearchPage {
	items: vec,
	next_cursor: opt,
	candidate_window: id,
	window_exhausted: id,
});

mirror_record!(core_api::FetchRequest => FetchRequest { item_id: id, rep_index: id });

mirror_record!(core_api::FetchHandle => FetchHandle {
	fetch_id: id,
	item_id: id,
	rep_index: id,
	blake3_hex: id,
	size_bytes: id,
	already_ready: id,
});

mirror_record!(core_api::ItemPinOutcome => ItemPinOutcome {
	item_id: id,
	pinned: id,
	changed: id,
	pin_hlc_ts_ms: id,
	pin_hlc_counter: id,
});

mirror_record!(core_api::DeleteOutcome => DeleteOutcome {
	item_id: id,
	already_deleted: id,
	tombstone_hlc_ts_ms: id,
	tombstone_hlc_counter: id,
	released_blob_count: id,
});

mirror_record!(core_api::EvictOutcome => EvictOutcome {
	item_id: id,
	evicted_blobs: id,
	skipped_shared_blobs: id,
	skipped_leased_blobs: id,
	skipped_local_source: id,
	freed_bytes: id,
});

mirror_record!(core_api::ExportedFile => ExportedFile {
	rep_index: id,
	rel_name: id,
	exported_path: id,
	size_bytes: id,
});

mirror_record!(core_api::ExportLease => ExportLease {
	export_id: id,
	item_id: id,
	files: vec,
});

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
}

impl From<core_api::CoreEvent> for CoreEvent {
	fn from(value: core_api::CoreEvent) -> Self {
		match value {
			core_api::CoreEvent::PhaseChanged { phase, reason } => Self::PhaseChanged {
				phase: phase.into(),
				reason,
			},
			core_api::CoreEvent::StreamGap { dropped_count } => Self::StreamGap { dropped_count },
			core_api::CoreEvent::PolicyUpdated { policy } => Self::PolicyUpdated {
				policy: policy.into(),
			},
			core_api::CoreEvent::AccountKeyRotated { account_key_epoch } => {
				Self::AccountKeyRotated { account_key_epoch }
			}
			core_api::CoreEvent::ItemAdded { item } => Self::ItemAdded { item: item.into() },
			core_api::CoreEvent::ItemUpdated { item } => Self::ItemUpdated { item: item.into() },
			core_api::CoreEvent::ItemDeleted {
				item_id,
				tombstone_hlc_ts_ms,
				tombstone_hlc_counter,
			} => Self::ItemDeleted {
				item_id,
				tombstone_hlc_ts_ms,
				tombstone_hlc_counter,
			},
			core_api::CoreEvent::RepresentationReady {
				fetch_id,
				item_id,
				rep_index,
				blake3_hex,
				size_bytes,
				durable,
			} => Self::RepresentationReady {
				fetch_id,
				item_id,
				rep_index,
				blake3_hex,
				size_bytes,
				durable,
			},
			core_api::CoreEvent::FetchFailed {
				fetch_id,
				item_id,
				rep_index,
				reason,
				message,
			} => Self::FetchFailed {
				fetch_id,
				item_id,
				rep_index,
				reason: reason.into(),
				message,
			},
		}
	}
}

impl From<CoreEvent> for core_api::CoreEvent {
	fn from(value: CoreEvent) -> Self {
		match value {
			CoreEvent::PhaseChanged { phase, reason } => Self::PhaseChanged {
				phase: phase.into(),
				reason,
			},
			CoreEvent::StreamGap { dropped_count } => Self::StreamGap { dropped_count },
			CoreEvent::PolicyUpdated { policy } => Self::PolicyUpdated {
				policy: policy.into(),
			},
			CoreEvent::AccountKeyRotated { account_key_epoch } => {
				Self::AccountKeyRotated { account_key_epoch }
			}
			CoreEvent::ItemAdded { item } => Self::ItemAdded { item: item.into() },
			CoreEvent::ItemUpdated { item } => Self::ItemUpdated { item: item.into() },
			CoreEvent::ItemDeleted {
				item_id,
				tombstone_hlc_ts_ms,
				tombstone_hlc_counter,
			} => Self::ItemDeleted {
				item_id,
				tombstone_hlc_ts_ms,
				tombstone_hlc_counter,
			},
			CoreEvent::RepresentationReady {
				fetch_id,
				item_id,
				rep_index,
				blake3_hex,
				size_bytes,
				durable,
			} => Self::RepresentationReady {
				fetch_id,
				item_id,
				rep_index,
				blake3_hex,
				size_bytes,
				durable,
			},
			CoreEvent::FetchFailed {
				fetch_id,
				item_id,
				rep_index,
				reason,
				message,
			} => Self::FetchFailed {
				fetch_id,
				item_id,
				rep_index,
				reason: reason.into(),
				message,
			},
		}
	}
}
