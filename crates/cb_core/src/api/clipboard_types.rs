//! Clipboard domain request and response DTOs (§4.5.4).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
	Text,
	RichText,
	Image,
	FileList,
}

impl ItemKind {
	pub fn as_str(&self) -> &'static str {
		match self {
			Self::Text => "text",
			Self::RichText => "rich_text",
			Self::Image => "image",
			Self::FileList => "file_list",
		}
	}

	pub fn parse(raw: &str) -> Option<Self> {
		match raw {
			"text" => Some(Self::Text),
			"rich_text" => Some(Self::RichText),
			"image" => Some(Self::Image),
			"file_list" => Some(Self::FileList),
			_ => None,
		}
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalRepresentation {
	pub rep_index: u32,
	pub mime: String,
	pub rel_name: Option<String>,
	pub blake3_hex: String,
	pub size_bytes: u64,
	pub ingest_lease_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardMeta {
	pub kind: ItemKind,
	pub representations: Vec<LocalRepresentation>,
	pub preview_text: Option<String>,
	pub search_text: Option<String>,
	pub acknowledge_over_soft: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngestOutcome {
	pub item_id: String,
	pub total_bytes: u64,
	pub representation_count: u32,
	pub over_soft_limit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryCursor {
	pub sort_ts_ms: i64,
	pub item_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepresentationState {
	Ready,
	Partial,
	Missing,
}

impl RepresentationState {
	pub fn from_blob_state(raw: &str) -> Self {
		match raw {
			"complete" => Self::Ready,
			"partial" => Self::Partial,
			_ => Self::Missing,
		}
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepresentationInfo {
	pub rep_index: u32,
	pub mime: String,
	pub rel_name: Option<String>,
	pub blake3_hex: String,
	pub size_bytes: u64,
	pub state: RepresentationState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPage {
	pub items: Vec<HistoryItem>,
	pub next_cursor: Option<HistoryCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPage {
	pub items: Vec<HistoryItem>,
	pub next_cursor: Option<HistoryCursor>,
	pub candidate_window: u32,
	pub window_exhausted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchRequest {
	pub item_id: String,
	pub rep_index: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchHandle {
	pub fetch_id: String,
	pub item_id: String,
	pub rep_index: u32,
	pub blake3_hex: String,
	pub size_bytes: u64,
	pub already_ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemPinOutcome {
	pub item_id: String,
	pub pinned: bool,
	pub changed: bool,
	pub pin_hlc_ts_ms: i64,
	pub pin_hlc_counter: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteOutcome {
	pub item_id: String,
	pub already_deleted: bool,
	pub tombstone_hlc_ts_ms: i64,
	pub tombstone_hlc_counter: u32,
	pub released_blob_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvictOutcome {
	pub item_id: String,
	pub evicted_blobs: u32,
	pub skipped_shared_blobs: u32,
	pub skipped_leased_blobs: u32,
	pub skipped_local_source: u32,
	pub freed_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedFile {
	pub rep_index: u32,
	pub rel_name: String,
	pub exported_path: String,
	pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportLease {
	pub export_id: String,
	pub item_id: String,
	pub files: Vec<ExportedFile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchFailureReason {
	Offline,
	Timeout,
	Canceled,
	Denied,
	Storage,
	Protocol,
	Internal,
}
