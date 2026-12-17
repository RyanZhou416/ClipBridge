//! M1-B 端到端集成测试：真实 `cb_data_*` 摄入 + `CoreClient` 剪贴板控制面与
//! 真实四域 GC。每个测试独立使用 `tempfile::tempdir()`，不触碰真实用户目录。

use std::fs;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};

use cb_core::util::hash::bytes_to_hex;
use cb_core_ffi::callback_gate::{CoreEventSink, KeyStoreProvider, LogSinkCallback};
use cb_core_ffi::data_plane::{
	cb_data_ingest_bytes, cb_data_ingest_file, CbBlobReceipt, CB_DATA_OK,
};
use cb_core_ffi::{
	CapturePolicy, ClipboardMeta, CoreAuthMode, CoreClient, CoreConfig, CoreError, CoreEvent,
	CoreEventEnvelope, FetchRequest, GcScope, HistoryCursor, HistoryQuery, ItemKind, LimitsPolicy,
	LocalRepresentation, LogRecord, PolicyPatch, SearchQuery,
};

const ACCOUNT_PASSWORD: &str = "correct-horse-battery-staple";
const RECOVERY_KEY: &str = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// 一次性密钥库：本测试只创建 Profile，不需要跨重启稳定 DeviceKey。
struct EmptyKeyStore;

impl KeyStoreProvider for EmptyKeyStore {
	fn load_device_key(&self, _profile_id: String) -> Result<Option<Vec<u8>>, CoreError> {
		Ok(None)
	}

	fn store_device_key(&self, _profile_id: String, _key: Vec<u8>) -> Result<(), CoreError> {
		Ok(())
	}

	fn delete_device_key(&self, _profile_id: String) -> Result<(), CoreError> {
		Ok(())
	}
}

struct TestLogSink;

impl LogSinkCallback for TestLogSink {
	fn on_log_batch(&self, _records: Vec<LogRecord>) {}
}

#[derive(Clone, Default)]
struct EventLog {
	events: Arc<Mutex<Vec<CoreEventEnvelope>>>,
}

impl EventLog {
	fn snapshot(&self) -> Vec<CoreEvent> {
		self.events
			.lock()
			.expect("events lock")
			.iter()
			.map(|envelope| envelope.event.clone())
			.collect()
	}
}

impl CoreEventSink for EventLog {
	fn on_event(&self, envelope: CoreEventEnvelope) {
		self.events.lock().expect("events lock").push(envelope);
	}
}

fn block_on<F: Future>(future: F) -> F::Output {
	tokio::runtime::Builder::new_current_thread()
		.build()
		.expect("tokio runtime")
		.block_on(future)
}

fn setup(instance_id: u64, profile_id: &str) -> (tempfile::TempDir, EventLog, Arc<CoreClient>) {
	let dir = tempfile::tempdir().expect("tempdir");
	let events = EventLog::default();
	let config = CoreConfig {
		instance_id,
		data_root: dir.path().to_str().expect("data root UTF-8").to_owned(),
		profile_id: profile_id.to_owned(),
		device_name: "test-device".to_owned(),
		account_uid: "test-account".to_owned(),
		auth: CoreAuthMode::CreateProfile {
			account_password: ACCOUNT_PASSWORD.to_owned(),
			recovery_key: RECOVERY_KEY.to_owned(),
		},
	};
	let client = CoreClient::new(
		config,
		Box::new(EmptyKeyStore),
		Box::new(events.clone()),
		Box::new(TestLogSink),
	)
	.expect("CoreClient::new");
	(dir, events, client)
}

fn ingest_bytes(instance_id: u64, data: &[u8]) -> CbBlobReceipt {
	let mut receipt = CbBlobReceipt::default();
	let status = unsafe {
		cb_data_ingest_bytes(
			instance_id,
			data.as_ptr(),
			data.len() as u64,
			0,
			&mut receipt,
		)
	};
	assert_eq!(status, CB_DATA_OK, "cb_data_ingest_bytes");
	receipt
}

fn ingest_file(instance_id: u64, path: &Path) -> CbBlobReceipt {
	let text = path.to_str().expect("ingest path UTF-8");
	let mut receipt = CbBlobReceipt::default();
	let status = unsafe {
		cb_data_ingest_file(
			instance_id,
			text.as_ptr().cast(),
			text.len() as u64,
			0,
			&mut receipt,
		)
	};
	assert_eq!(status, CB_DATA_OK, "cb_data_ingest_file");
	receipt
}

fn hex_of(receipt: &CbBlobReceipt) -> String {
	bytes_to_hex(&receipt.blake3)
}

fn single_rep_meta(
	kind: ItemKind,
	mime: &str,
	text: &str,
	receipt: &CbBlobReceipt,
	acknowledge_over_soft: bool,
) -> ClipboardMeta {
	ClipboardMeta {
		kind,
		representations: vec![LocalRepresentation {
			rep_index: 0,
			mime: mime.to_owned(),
			rel_name: None,
			blake3_hex: hex_of(receipt),
			size_bytes: receipt.size_bytes,
			ingest_lease_id: receipt.lease_id,
		}],
		preview_text: Some(text.to_owned()),
		search_text: Some(text.to_owned()),
		acknowledge_over_soft,
	}
}

fn ingest_item(client: &CoreClient, meta: ClipboardMeta) -> cb_core_ffi::IngestOutcome {
	block_on(client.ingest_clipboard_meta(meta)).expect("ingest clipboard meta")
}

fn history_query(limit: Option<u32>, cursor: Option<HistoryCursor>) -> HistoryQuery {
	HistoryQuery {
		space_id: None,
		limit,
		cursor,
		kind: None,
		origin_device_id: None,
		pinned_only: false,
		from_ms: None,
		to_ms: None,
	}
}

fn search_query(query: &str) -> SearchQuery {
	SearchQuery {
		query: query.to_owned(),
		space_id: None,
		kind: None,
		origin_device_id: None,
		pinned_only: false,
		from_ms: None,
		to_ms: None,
		candidate_window: None,
		limit: Some(50),
		cursor: None,
	}
}

fn item_added_events(events: &EventLog) -> Vec<cb_core_ffi::HistoryItem> {
	events
		.snapshot()
		.into_iter()
		.filter_map(|event| match event {
			CoreEvent::ItemAdded { item } => Some(item),
			_ => None,
		})
		.collect()
}

#[test]
fn clipboard_kinds_ingest_and_emit_item_added() {
	let (dir, events, client) = setup(0x00C1_0B10_0001_0001, "profile-kinds");
	let instance_id = client.health_snapshot().instance_id;

	let text = "hello clipboard text";
	let text_receipt = ingest_bytes(instance_id, text.as_bytes());
	let text_outcome = ingest_item(
		&client,
		single_rep_meta(ItemKind::Text, "text/plain", text, &text_receipt, false),
	);
	assert_eq!(text_outcome.representation_count, 1);
	assert_eq!(text_outcome.total_bytes, text.len() as u64);

	let rich_text = "rich <b>clipboard</b> text";
	let rich_receipt = ingest_bytes(instance_id, rich_text.as_bytes());
	let rich_outcome = ingest_item(
		&client,
		single_rep_meta(
			ItemKind::RichText,
			"text/html",
			rich_text,
			&rich_receipt,
			false,
		),
	);
	assert_eq!(rich_outcome.representation_count, 1);

	let image = b"\x89PNG\r\n\x1a\nclipbridge-image-bytes";
	let image_receipt = ingest_bytes(instance_id, image);
	let image_outcome = ingest_item(
		&client,
		single_rep_meta(ItemKind::Image, "image/png", "image", &image_receipt, false),
	);
	assert_eq!(image_outcome.representation_count, 1);

	let file_a = dir.path().join("one.txt");
	let file_b = dir.path().join("two.txt");
	fs::write(&file_a, b"first exported file payload").expect("write file a");
	fs::write(&file_b, b"second exported file payload").expect("write file b");
	let receipt_a = ingest_file(instance_id, &file_a);
	let receipt_b = ingest_file(instance_id, &file_b);
	let file_meta = ClipboardMeta {
		kind: ItemKind::FileList,
		representations: vec![
			LocalRepresentation {
				rep_index: 0,
				mime: "text/plain".to_owned(),
				rel_name: Some("one.txt".to_owned()),
				blake3_hex: hex_of(&receipt_a),
				size_bytes: receipt_a.size_bytes,
				ingest_lease_id: receipt_a.lease_id,
			},
			LocalRepresentation {
				rep_index: 1,
				mime: "text/plain".to_owned(),
				rel_name: Some("two.txt".to_owned()),
				blake3_hex: hex_of(&receipt_b),
				size_bytes: receipt_b.size_bytes,
				ingest_lease_id: receipt_b.lease_id,
			},
		],
		preview_text: Some("one.txt two.txt".to_owned()),
		search_text: Some("one.txt two.txt".to_owned()),
		acknowledge_over_soft: false,
	};
	let file_outcome = ingest_item(&client, file_meta);
	assert_eq!(file_outcome.representation_count, 2);

	let added = item_added_events(&events);
	assert_eq!(added.len(), 4, "one ItemAdded per ingest");
	let text_item = added
		.iter()
		.find(|item| item.item_id == text_outcome.item_id)
		.expect("text item event");
	assert_eq!(text_item.kind, ItemKind::Text);
	assert_eq!(text_item.preview_text.as_deref(), Some(text));
	let file_item = added
		.iter()
		.find(|item| item.item_id == file_outcome.item_id)
		.expect("file list item event");
	assert_eq!(file_item.kind, ItemKind::FileList);
	assert_eq!(file_item.representations.len(), 2);
	assert!(file_item
		.representations
		.iter()
		.any(|representation| representation.rel_name.as_deref() == Some("one.txt")));

	client.shutdown().expect("shutdown");
}

#[test]
fn soft_limit_rejection_keeps_the_ingest_lease() {
	let (_dir, _events, client) = setup(0x00C1_0B10_0001_0002, "profile-soft");
	let instance_id = client.health_snapshot().instance_id;
	let patch = PolicyPatch {
		limits: Some(LimitsPolicy {
			soft_text_bytes: 16,
			soft_image_bytes: 30 * 1024 * 1024,
			soft_file_total_bytes: 300 * 1024 * 1024,
			hard_text_bytes: 16 * 1024 * 1024,
			hard_image_bytes: 256 * 1024 * 1024,
			hard_file_total_bytes: 2 * 1024 * 1024 * 1024,
		}),
		..PolicyPatch::default()
	};
	block_on(client.update_policy(patch)).expect("update limits");

	let payload = vec![b'x'; 64];
	let receipt = ingest_bytes(instance_id, &payload);
	let meta = single_rep_meta(ItemKind::Text, "text/plain", "over", &receipt, false);
	let error = block_on(client.ingest_clipboard_meta(meta)).expect_err("soft limit exceeded");
	assert!(
		matches!(error, CoreError::SoftLimitExceeded { .. }),
		"unexpected error: {error:?}"
	);

	// The rejected attempt must not consume the lease: acknowledging the limit
	// with the same lease must succeed immediately.
	let retry = single_rep_meta(ItemKind::Text, "text/plain", "over", &receipt, true);
	let outcome = block_on(client.ingest_clipboard_meta(retry)).expect("acknowledged ingest");
	assert!(outcome.over_soft_limit);
	assert_eq!(outcome.total_bytes, payload.len() as u64);

	client.shutdown().expect("shutdown");
}

#[test]
fn capture_disabled_returns_policy_denied() {
	let (_dir, _events, client) = setup(0x00C1_0B10_0001_0003, "profile-capture");
	let instance_id = client.health_snapshot().instance_id;
	let patch = PolicyPatch {
		capture: Some(CapturePolicy {
			enabled: false,
			max_files_per_list: 128,
		}),
		..PolicyPatch::default()
	};
	block_on(client.update_policy(patch)).expect("disable capture");

	let receipt = ingest_bytes(instance_id, b"capture-disabled-payload");
	let meta = single_rep_meta(ItemKind::Text, "text/plain", "denied", &receipt, false);
	let error = block_on(client.ingest_clipboard_meta(meta)).expect_err("capture disabled");
	assert!(
		matches!(error, CoreError::PolicyDenied { .. }),
		"unexpected error: {error:?}"
	);

	client.shutdown().expect("shutdown");
}

#[test]
fn history_pagination_and_search_cover_cjk_short_and_special_queries() {
	let (_dir, _events, client) = setup(0x00C1_0B10_0001_0004, "profile-history");
	let instance_id = client.health_snapshot().instance_id;
	let texts = [
		"alpha beta gamma",
		"alpha delta",
		"你好世界 中文测试",
		"只有中文",
		"quote \"and\" AND (test)",
		"ab short",
	];
	let mut ingested_ids = Vec::new();
	for text in texts {
		let receipt = ingest_bytes(instance_id, text.as_bytes());
		let outcome = ingest_item(
			&client,
			single_rep_meta(ItemKind::Text, "text/plain", text, &receipt, false),
		);
		ingested_ids.push(outcome.item_id);
	}

	// Keyset pagination: no duplicates, no omissions across two-item pages.
	let mut seen = Vec::new();
	let mut cursor: Option<HistoryCursor> = None;
	let mut pages = 0usize;
	loop {
		let page = block_on(client.list_history(history_query(Some(2), cursor.clone())))
			.expect("list history page");
		assert!(page.items.len() <= 2);
		for item in &page.items {
			assert_eq!(item.space_id, "default");
			seen.push(item.item_id.clone());
		}
		pages += 1;
		assert!(pages <= 10, "pagination must terminate");
		match page.next_cursor {
			Some(next) => cursor = Some(next),
			None => break,
		}
	}
	assert_eq!(pages, 3);
	assert_eq!(seen.len(), ingested_ids.len());
	let unique: std::collections::BTreeSet<String> = seen.iter().cloned().collect();
	assert_eq!(unique.len(), seen.len(), "no duplicate items across pages");
	let expected: std::collections::BTreeSet<String> = ingested_ids.iter().cloned().collect();
	assert_eq!(unique, expected, "no missing items across pages");

	let alpha = block_on(client.search_history(search_query("alpha"))).expect("search alpha");
	assert_eq!(alpha.items.len(), 2);
	assert!(alpha.items.iter().all(|item| item
		.preview_text
		.as_deref()
		.unwrap_or("")
		.contains("alpha")));

	let chinese = block_on(client.search_history(search_query("你好世"))).expect("search cjk");
	assert_eq!(chinese.items.len(), 1);
	assert!(chinese.items[0]
		.preview_text
		.as_deref()
		.unwrap_or("")
		.contains("你好世"));

	let short_cjk =
		block_on(client.search_history(search_query("中文"))).expect("search short cjk");
	assert_eq!(
		short_cjk.items.len(),
		2,
		"two-character query uses fallback"
	);

	let short = block_on(client.search_history(search_query("ab"))).expect("search short");
	assert_eq!(short.items.len(), 1);
	assert_eq!(short.items[0].preview_text.as_deref(), Some("ab short"));

	let special = block_on(client.search_history(search_query("\"alpha\" AND (")))
		.expect("special characters must not break FTS");
	assert!(special.items.len() <= 2);

	client.shutdown().expect("shutdown");
}

#[test]
fn pin_export_and_release_roundtrip() {
	let (dir, events, client) = setup(0x00C1_0B10_0001_0005, "profile-export");
	let instance_id = client.health_snapshot().instance_id;
	let file_a = dir.path().join("one.txt");
	let file_b = dir.path().join("two.txt");
	let content_a = b"export file one content";
	let content_b = b"export file two content";
	fs::write(&file_a, content_a).expect("write file a");
	fs::write(&file_b, content_b).expect("write file b");
	let receipt_a = ingest_file(instance_id, &file_a);
	let receipt_b = ingest_file(instance_id, &file_b);
	let meta = ClipboardMeta {
		kind: ItemKind::FileList,
		representations: vec![
			LocalRepresentation {
				rep_index: 0,
				mime: "text/plain".to_owned(),
				rel_name: Some("one.txt".to_owned()),
				blake3_hex: hex_of(&receipt_a),
				size_bytes: receipt_a.size_bytes,
				ingest_lease_id: receipt_a.lease_id,
			},
			LocalRepresentation {
				rep_index: 1,
				mime: "text/plain".to_owned(),
				rel_name: Some("two.txt".to_owned()),
				blake3_hex: hex_of(&receipt_b),
				size_bytes: receipt_b.size_bytes,
				ingest_lease_id: receipt_b.lease_id,
			},
		],
		preview_text: Some("one.txt two.txt".to_owned()),
		search_text: Some("one.txt two.txt".to_owned()),
		acknowledge_over_soft: false,
	};
	let item_id = ingest_item(&client, meta).item_id;

	let pinned = block_on(client.set_item_pinned(item_id.clone(), true)).expect("pin");
	assert!(pinned.changed);
	assert!(pinned.pinned);
	let updated = events.snapshot().into_iter().any(|event| {
		matches!(event, CoreEvent::ItemUpdated { item } if item.item_id == item_id && item.pinned)
	});
	assert!(updated, "pin emits ItemUpdated");

	let lease = block_on(client.materialize_item_export(item_id.clone())).expect("export");
	assert_eq!(lease.item_id, item_id);
	assert_eq!(lease.files.len(), 2);
	let export_dir = Path::new(&lease.files[0].exported_path)
		.parent()
		.expect("exported file has a parent directory")
		.to_path_buf();
	assert!(export_dir.is_dir());
	for file in &lease.files {
		let expected: &[u8] = match file.rel_name.as_str() {
			"one.txt" => &content_a[..],
			"two.txt" => &content_b[..],
			other => panic!("unexpected exported file {other}"),
		};
		let exported = fs::read(&file.exported_path).expect("read exported file");
		assert_eq!(exported.as_slice(), expected);
		assert_eq!(file.size_bytes, expected.len() as u64);
	}

	client
		.release_export(lease.export_id.clone())
		.expect("release export");
	assert!(!export_dir.exists(), "release_export removes the directory");
	client
		.release_export(lease.export_id)
		.expect("release export is idempotent");

	client.shutdown().expect("shutdown");
}

#[test]
fn ensure_representation_ready_returns_already_ready_locally() {
	let (_dir, _events, client) = setup(0x00C1_0B10_0001_0006, "profile-ready");
	let instance_id = client.health_snapshot().instance_id;
	let text = "locally ready representation";
	let receipt = ingest_bytes(instance_id, text.as_bytes());
	let item_id = ingest_item(
		&client,
		single_rep_meta(ItemKind::Text, "text/plain", text, &receipt, false),
	)
	.item_id;

	let handle = block_on(client.ensure_representation_ready(FetchRequest {
		item_id: item_id.clone(),
		rep_index: 0,
	}))
	.expect("ensure ready");
	assert!(handle.already_ready);
	assert_eq!(handle.item_id, item_id);
	assert_eq!(handle.rep_index, 0);
	assert_eq!(handle.blake3_hex, hex_of(&receipt));
	assert_eq!(handle.size_bytes, receipt.size_bytes);
	assert!(!handle.fetch_id.is_empty());

	client.shutdown().expect("shutdown");
}

#[test]
fn delete_then_full_gc_removes_orphan_blob_files() {
	let (dir, events, client) = setup(0x00C1_0B10_0001_0007, "profile-gc");
	let instance_id = client.health_snapshot().instance_id;
	let text = "unique orphan blob payload for gc";
	let receipt = ingest_bytes(instance_id, text.as_bytes());
	let blob_hex = hex_of(&receipt);
	let item_id = ingest_item(
		&client,
		single_rep_meta(ItemKind::Text, "text/plain", text, &receipt, false),
	)
	.item_id;
	let blob_path = dir
		.path()
		.join("profiles")
		.join("profile-gc")
		.join("blobs")
		.join(&blob_hex[..2])
		.join(&blob_hex);
	assert!(blob_path.is_file(), "ingested blob file exists before GC");

	let deleted = block_on(client.delete_item(item_id.clone())).expect("delete");
	assert!(!deleted.already_deleted);
	assert_eq!(deleted.released_blob_count, 1);
	let deleted_event = events.snapshot().into_iter().any(|event| {
		matches!(
			event,
			CoreEvent::ItemDeleted { item_id: event_item_id, .. } if event_item_id == item_id
		)
	});
	assert!(deleted_event, "delete emits ItemDeleted");

	let history =
		block_on(client.list_history(history_query(Some(50), None))).expect("list after delete");
	assert!(history.items.is_empty());
	let search =
		block_on(client.search_history(search_query("orphan"))).expect("search after delete");
	assert!(search.items.is_empty());

	let report = block_on(client.trigger_gc(GcScope::All)).expect("trigger gc");
	assert!(report.total_bytes_freed > 0, "GC frees the orphan payload");
	let cache = report
		.scopes
		.iter()
		.find(|scope| scope.scope == GcScope::Cache)
		.expect("cache scope report");
	assert!(cache.blobs_deleted >= 1);
	assert!(cache.bytes_freed > 0);
	assert!(!blob_path.exists(), "orphan blob file is removed by GC");

	client.shutdown().expect("shutdown");
}
