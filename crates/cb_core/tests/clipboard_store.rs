//! Clipboard store integration tests: single-transaction invariants, FTS5
//! search, remote merge, export materialization, GC and the moved StateDb
//! bootstrap/rewrap test.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::thread;

use cb_core::api::clipboard_types::{
	ClipboardMeta, HistoryCursor, HistoryItem, HistoryQuery, ItemKind, LocalRepresentation,
	RepresentationState, SearchQuery,
};
use cb_core::api::error::CoreError;
use cb_core::api::types::CorePhase;
use cb_core::domain::clipboard::{normalize_search_text, validate_clipboard_meta, ValidatedIngest};
use cb_core::domain::gc::{tx_gc_cache_and_orphans, tx_gc_history, tx_gc_tombstones};
use cb_core::domain::remote_apply::{tx_apply_remote_op, RemoteApplyOutcome, RemoteOp};
use cb_core::identity::space::SpaceKey;
use cb_core::policy::ProfilePolicy;
use cb_core::runtime::health::HealthCounters;
use cb_core::store::blobs::BlobStore;
use cb_core::store::clipboard_read::{
	tx_get_item, tx_get_representation, tx_list_history, tx_load_initial_hlc_and_seq,
	tx_search_history,
};
use cb_core::store::clipboard_write::{
	tx_delete_item, tx_evict_item_local_cache, tx_ingest_local_item, tx_set_item_pinned,
};
use cb_core::store::db::{AccountMeta, SpaceRow, StateDb};
use cb_core::store::exports::ExportManager;
use cb_core::sync::codec::{
	encode_op_body, ItemUpsertBody, OpBody, OpBodyEnvelope, OpRep, ENTITY_ITEM_DELETE,
	ENTITY_ITEM_PIN, ENTITY_ITEM_UPSERT,
};
use cb_core::sync::oplog::{encrypt_oplog_payload, OpAadMeta};
use cb_core::util::hash::bytes_to_hex;
use cb_core::util::hlc::{Hlc, HlcClock};

const SPACE: &str = "default";
const KEY_BYTES: [u8; 32] = [7u8; 32];

fn space_key() -> SpaceKey {
	SpaceKey::from_bytes(KEY_BYTES)
}

fn origin_a() -> String {
	"a".repeat(64)
}

fn origin_b() -> String {
	"b".repeat(64)
}

fn origin_c() -> String {
	"c".repeat(64)
}

fn item_id(serial: u32) -> String {
	format!("0190b6a2-0000-7000-8000-{serial:012}")
}

fn blob_hex(serial: u32) -> String {
	format!("{serial:064x}")
}

fn open_db() -> (tempfile::TempDir, StateDb) {
	let dir = tempfile::tempdir().expect("create temp dir");
	let db = StateDb::open(&dir.path().join("state.db")).expect("open state db");
	let meta = AccountMeta {
		account_uid: "acct-test".to_owned(),
		key_epoch: 1,
		ark_version: 1,
		created_ms: 1,
		recovery_pub_key_hex: "ab".repeat(32),
	};
	let space = SpaceRow {
		space_id: SPACE.to_owned(),
		name: "Default".to_owned(),
		space_epoch: 0,
		space_key_id: [1u8; 16],
		wrapped_by_account: [2u8; 73],
		wrapped_by_recovery: [3u8; 105],
		created_ms: 1,
		updated_ms: 1,
	};
	db.bootstrap_profile(&meta, &space, &[], 1)
		.expect("bootstrap profile");
	(dir, db)
}

fn validated_text(text: &str, hex: &str, size: u64, lease_id: u64) -> ValidatedIngest {
	let meta = ClipboardMeta {
		kind: ItemKind::Text,
		representations: vec![LocalRepresentation {
			rep_index: 0,
			mime: "text/plain".to_owned(),
			rel_name: None,
			blake3_hex: hex.to_owned(),
			size_bytes: size,
			ingest_lease_id: lease_id,
		}],
		preview_text: Some(text.to_owned()),
		search_text: Some(text.to_owned()),
		acknowledge_over_soft: false,
	};
	validate_clipboard_meta(meta, &ProfilePolicy::default()).expect("validate clipboard meta")
}

fn ingest(
	db: &StateDb,
	item: &str,
	hlc: Hlc,
	now_ms: i64,
	validated: ValidatedIngest,
) -> HistoryItem {
	let item = item.to_owned();
	let origin = origin_a();
	db.run_write_tx(move |tx| {
		let key = space_key();
		tx_ingest_local_item(tx, SPACE, &key, &origin, hlc, now_ms, &item, &validated)
	})
	.expect("ingest clipboard item")
}

fn upsert_body(sort_ts_ms: i64, text: &str, hex: &str, size: u64) -> ItemUpsertBody {
	ItemUpsertBody {
		kind: ItemKind::Text,
		sort_ts_ms,
		total_bytes: size,
		preview_text: Some(text.to_owned()),
		search_text: Some(normalize_search_text(text)),
		representations: vec![OpRep {
			rep_index: 0,
			mime: "text/plain".to_owned(),
			rel_name: None,
			blake3_hex: hex.to_owned(),
			size_bytes: size,
		}],
	}
}

#[allow(clippy::too_many_arguments)]
fn apply_remote(
	db: &StateDb,
	origin: &str,
	seq: u64,
	entity_type: &str,
	entity_id: &str,
	hlc: Hlc,
	body: OpBody,
	now_ms: i64,
) -> RemoteApplyOutcome {
	let key = space_key();
	let meta = OpAadMeta {
		space_id: SPACE,
		space_key_id: key.key_id(),
		origin_device_id: origin,
		origin_seq: seq,
		hlc,
	};
	let envelope = OpBodyEnvelope {
		entity_type: entity_type.to_owned(),
		entity_id: entity_id.to_owned(),
		body,
	};
	let plaintext = encode_op_body(&envelope).expect("encode remote op body");
	let payload = encrypt_oplog_payload(&key, &meta, &plaintext).expect("encrypt remote op");
	let origin = origin.to_owned();
	let entity_type = entity_type.to_owned();
	let entity_id = entity_id.to_owned();
	db.run_write_tx(move |tx| {
		let key = space_key();
		let op = RemoteOp {
			space_id: SPACE,
			space_key: &key,
			origin_device_id: origin.as_str(),
			origin_seq: seq,
			entity_type: entity_type.as_str(),
			entity_id: entity_id.as_str(),
			hlc,
			payload_blob: payload.as_slice(),
			now_ms,
		};
		tx_apply_remote_op(tx, &op)
	})
	.expect("apply remote op")
}

fn exec_sql(db: &StateDb, sql: &str) {
	let sql = sql.to_owned();
	db.run_write_tx(move |tx| {
		tx.execute_batch(&sql).map_err(|error| CoreError::Internal {
			reason: format!("test sql: {error}"),
		})
	})
	.expect("execute test sql");
}

fn read_i64(db: &StateDb, sql: &str) -> i64 {
	let sql = sql.to_owned();
	db.run_read_tx(move |tx| {
		tx.query_row(&sql, [], |row| row.get(0))
			.map_err(|error| CoreError::Internal {
				reason: format!("test query: {error}"),
			})
	})
	.expect("read test i64")
}

fn history_query(limit: u32, cursor: Option<HistoryCursor>) -> HistoryQuery {
	HistoryQuery {
		limit: Some(limit),
		cursor,
		..HistoryQuery::default()
	}
}

fn search_query(text: &str, window: Option<u32>) -> SearchQuery {
	SearchQuery {
		query: text.to_owned(),
		space_id: None,
		kind: None,
		origin_device_id: None,
		pinned_only: false,
		from_ms: None,
		to_ms: None,
		candidate_window: window,
		limit: Some(20),
		cursor: None,
	}
}

// ---------------------------------------------------------------------------
// Moved from store/db.rs
// ---------------------------------------------------------------------------

#[test]
fn bootstrap_rewrap_and_concurrent_reads() {
	let dir = tempfile::tempdir().expect("create temp dir");
	let path = dir.path().join("state.db");
	let db = Arc::new(StateDb::open(&path).expect("open state db"));
	let meta = AccountMeta {
		account_uid: "acct-1".to_owned(),
		key_epoch: 1,
		ark_version: 1,
		created_ms: 10,
		recovery_pub_key_hex: "ab".repeat(32),
	};
	let space = SpaceRow {
		space_id: "default".to_owned(),
		name: "Default".to_owned(),
		space_epoch: 0,
		space_key_id: [1u8; 16],
		wrapped_by_account: [2u8; 73],
		wrapped_by_recovery: [3u8; 105],
		created_ms: 10,
		updated_ms: 10,
	};
	let policy = vec![
		("capture.enabled".to_owned(), "true".to_owned()),
		("log_level".to_owned(), "\"Info\"".to_owned()),
	];

	db.bootstrap_profile(&meta, &space, &policy, 100)
		.expect("bootstrap profile");
	assert_eq!(db.load_account_meta().expect("load account meta"), meta);
	assert_eq!(db.load_spaces().expect("load spaces"), vec![space.clone()]);
	assert_eq!(db.load_policy_kvs().expect("load policy"), policy);

	db.write_policy_kvs(&[("history.max_items".to_owned(), "10".to_owned())], 150)
		.expect("write policy kvs");
	assert_eq!(
		db.load_policy_kvs().expect("load policy after write"),
		vec![
			("capture.enabled".to_owned(), "true".to_owned()),
			("history.max_items".to_owned(), "10".to_owned()),
			("log_level".to_owned(), "\"Info\"".to_owned()),
		]
	);

	let reserved = vec![
		("history.max_items".to_owned(), "99".to_owned()),
		("account.uid".to_owned(), "\"attacker\"".to_owned()),
	];
	let error = db
		.write_policy_kvs(&reserved, 160)
		.expect_err("reserved key must be denied");
	assert!(matches!(error, CoreError::PolicyDenied { .. }));
	assert_eq!(
		db.load_account_meta()
			.expect("account meta unchanged")
			.account_uid,
		"acct-1"
	);
	let history = db.load_policy_kvs().expect("policy after denied write");
	assert!(history.contains(&("history.max_items".to_owned(), "10".to_owned())));

	let new_wrapped = [9u8; 73];
	let updated = db
		.rewrap_spaces_account(2, 3, &[("default".to_owned(), new_wrapped)], 300)
		.expect("rewrap space");
	assert_eq!(updated, 1);
	let spaces = db.load_spaces().expect("load spaces after rewrap");
	assert_eq!(spaces[0].wrapped_by_account, new_wrapped);
	assert_eq!(spaces[0].wrapped_by_recovery, space.wrapped_by_recovery);
	assert_eq!(spaces[0].updated_ms, 300);
	let rotated = db
		.load_account_meta()
		.expect("load account meta after rewrap");
	assert_eq!(rotated.key_epoch, 2);
	assert_eq!(rotated.ark_version, 3);
	assert_eq!(rotated.account_uid, meta.account_uid);
	assert_eq!(rotated.created_ms, meta.created_ms);
	assert_eq!(rotated.recovery_pub_key_hex, meta.recovery_pub_key_hex);

	let missing = db
		.rewrap_spaces_account(4, 4, &[("missing".to_owned(), new_wrapped)], 400)
		.expect_err("unknown space must fail");
	assert!(matches!(missing, CoreError::NotFound { .. }));
	let rollback = db
		.load_account_meta()
		.expect("load account meta after rollback");
	assert_eq!(rollback.key_epoch, 2);

	let mut handles = Vec::new();
	for _ in 0..4 {
		let db = Arc::clone(&db);
		handles.push(thread::spawn(move || {
			for _ in 0..40 {
				assert_eq!(db.load_spaces().expect("concurrent spaces").len(), 1);
				assert!(!db.load_policy_kvs().expect("concurrent policy").is_empty());
				let meta = db.load_account_meta().expect("concurrent meta");
				assert_eq!(meta.account_uid, "acct-1");
			}
		}));
	}
	let writer = {
		let db = Arc::clone(&db);
		thread::spawn(move || {
			for index in 0..40i64 {
				let window = (1000 + index).to_string();
				let kvs = [("search.candidate_window".to_owned(), window)];
				db.write_policy_kvs(&kvs, 500 + index)
					.expect("concurrent write");
			}
		})
	};
	for handle in handles {
		handle.join().expect("reader thread");
	}
	writer.join().expect("writer thread");
	let kvs = db.load_policy_kvs().expect("policy after concurrency");
	assert!(kvs.contains(&("search.candidate_window".to_owned(), "1039".to_owned())));

	db.shutdown();
	db.shutdown();
}

// ---------------------------------------------------------------------------
// Ingest + history keyset
// ---------------------------------------------------------------------------

#[test]
fn ingest_writes_item_and_list_history_keyset_pages() {
	let (_dir, db) = open_db();
	let clock = HlcClock::new(Hlc::new(0, 0));
	let base = 1_000_000i64;
	let mut ids = Vec::new();
	for index in 0..5u32 {
		let id = item_id(index + 1);
		let now = base + i64::from(index) * 10;
		let hlc = clock.send_at(now);
		let validated = validated_text(
			&format!("item number {index}"),
			&blob_hex(index + 1),
			10 + u64::from(index),
			u64::from(index) + 1,
		);
		let item = ingest(&db, &id, hlc, now, validated);
		assert_eq!(item.item_id, id);
		assert_eq!(item.kind, ItemKind::Text);
		assert!(!item.pinned);
		assert_eq!(item.representations.len(), 1);
		assert_eq!(item.representations[0].state, RepresentationState::Ready);
		assert_eq!(item.representations[0].blake3_hex, blob_hex(index + 1));
		ids.push(id);
	}

	let page1 = db
		.run_read_tx(|tx| tx_list_history(tx, &history_query(2, None)))
		.expect("list page 1");
	assert_eq!(page1.items.len(), 2);
	assert_eq!(page1.items[0].item_id, ids[4]);
	assert_eq!(page1.items[1].item_id, ids[3]);
	assert_eq!(page1.items[0].representations.len(), 1);
	let cursor1 = page1.next_cursor.clone().expect("first page has cursor");

	let page2 = db
		.run_read_tx(|tx| tx_list_history(tx, &history_query(2, Some(cursor1))))
		.expect("list page 2");
	assert_eq!(page2.items.len(), 2);
	assert_eq!(page2.items[0].item_id, ids[2]);
	assert_eq!(page2.items[1].item_id, ids[1]);
	let cursor2 = page2.next_cursor.clone().expect("second page has cursor");

	let page3 = db
		.run_read_tx(|tx| tx_list_history(tx, &history_query(2, Some(cursor2))))
		.expect("list page 3");
	assert_eq!(page3.items.len(), 1);
	assert_eq!(page3.items[0].item_id, ids[0]);
	assert!(page3.next_cursor.is_none());

	let loaded = db
		.run_read_tx(|tx| tx_get_item(tx, &ids[0]))
		.expect("get item")
		.expect("item exists");
	assert_eq!(loaded.item_id, ids[0]);
	assert_eq!(loaded.representations[0].rep_index, 0);
	let representation = db
		.run_read_tx(|tx| tx_get_representation(tx, &ids[0], 0))
		.expect("get representation");
	assert_eq!(representation.blake3_hex, blob_hex(1));
	assert_eq!(representation.state, RepresentationState::Ready);
	let missing_item = db
		.run_read_tx(|tx| tx_get_representation(tx, &item_id(999), 0))
		.expect_err("missing item representation");
	assert!(matches!(missing_item, CoreError::ItemNotFound { .. }));
	let missing_rep = db
		.run_read_tx(|tx| tx_get_representation(tx, &ids[0], 5))
		.expect_err("missing representation index");
	assert!(matches!(
		missing_rep,
		CoreError::RepresentationNotFound { .. }
	));

	let (recovered_hlc, recovered_seq) = db
		.run_read_tx(|tx| tx_load_initial_hlc_and_seq(tx, SPACE, &origin_a()))
		.expect("load initial hlc");
	assert_eq!(recovered_seq, 5);
	assert_eq!(recovered_hlc, Hlc::new(base + 40, 0));
}

// ---------------------------------------------------------------------------
// FTS5 search
// ---------------------------------------------------------------------------

#[test]
fn fts_search_handles_trigram_chinese_english_short_and_syntax_literals() {
	let (_dir, db) = open_db();
	let clock = HlcClock::new(Hlc::new(0, 0));
	let english = "Hello ClipBridge clipboard";
	let chinese = "剪贴板同步测试";
	let special = "foo AND OR \"bar NEAR * baz";
	let items = [
		(item_id(1), english, blob_hex(1)),
		(item_id(2), chinese, blob_hex(2)),
		(item_id(3), special, blob_hex(3)),
	];
	for (index, (id, text, hex)) in items.iter().enumerate() {
		let now = 1000 + index as i64;
		let hlc = clock.send_at(now);
		let validated = validated_text(text, hex, 10, index as u64 + 1);
		ingest(&db, id, hlc, now, validated);
	}

	let search = |text: &str, window: Option<u32>| {
		let query = search_query(text, window);
		db.run_read_tx(|tx| tx_search_history(tx, &query, 2000))
			.expect("search history")
	};

	let page = search("ClipBridge", None);
	assert_eq!(page.items.len(), 1);
	assert_eq!(page.items[0].item_id, item_id(1));
	assert!(!page.window_exhausted);
	assert_eq!(page.candidate_window, 2000);

	let page = search("剪贴板", None);
	assert_eq!(page.items.len(), 1);
	assert_eq!(page.items[0].item_id, item_id(2));

	let short = search("he", None);
	assert_eq!(short.items.len(), 1);
	assert_eq!(short.items[0].item_id, item_id(1));

	let short_cjk = search("剪", None);
	assert_eq!(short_cjk.items.len(), 1);
	assert_eq!(short_cjk.items[0].item_id, item_id(2));

	let special_query = search("foo AND OR \"bar", None);
	assert_eq!(special_query.items.len(), 1);
	assert_eq!(special_query.items[0].item_id, item_id(3));

	assert_eq!(search("AND", None).items.len(), 1);
	assert_eq!(search("NEAR", None).items.len(), 1);
	assert_eq!(search("*", None).items.len(), 1);
	assert_eq!(search("no-such-token", None).items.len(), 0);

	let empty_query = search_query("", None);
	let empty = db.run_read_tx(|tx| tx_search_history(tx, &empty_query, 2000));
	assert!(matches!(empty, Err(CoreError::InvalidArgument { .. })));
	let too_long = "x".repeat(257);
	let long_query = search_query(&too_long, None);
	let long = db.run_read_tx(|tx| tx_search_history(tx, &long_query, 2000));
	assert!(matches!(long, Err(CoreError::InvalidArgument { .. })));

	// 500 recent matches fill the minimum candidate window exactly.
	db.run_write_tx(move |tx| {
		let key = space_key();
		let origin = origin_a();
		let clock = HlcClock::new(Hlc::new(0, 0));
		for index in 0..500u32 {
			let item = item_id(1000 + index);
			let hlc = clock.send_at(5000);
			let validated = validated_text(
				"windowexhausted",
				&blob_hex(1000 + index),
				10,
				u64::from(index) + 1,
			);
			tx_ingest_local_item(tx, SPACE, &key, &origin, hlc, 5000, &item, &validated)?;
		}
		Ok(())
	})
	.expect("bulk ingest for window exhaustion");

	let exhausted = search("windowexhausted", Some(500));
	assert!(exhausted.window_exhausted);
	assert_eq!(exhausted.candidate_window, 500);
	assert_eq!(exhausted.items.len(), 20);
	db.verify_fts_integrity().expect("FTS integrity");
}

// ---------------------------------------------------------------------------
// Pin (LWW, no FTS trigger)
// ---------------------------------------------------------------------------

#[test]
fn pin_updates_without_touching_fts_and_remote_pins_are_lww() {
	let (_dir, db) = open_db();
	let clock = HlcClock::new(Hlc::new(0, 0));
	let id = item_id(1);
	let hlc = clock.send_at(1000);
	let validated = validated_text("pin fts sentinel", &blob_hex(1), 5, 1);
	ingest(&db, &id, hlc, 1000, validated);
	let fts_before = read_i64(&db, "SELECT count(*) FROM clipboard_items_fts");
	assert_eq!(fts_before, 1);

	let applied = apply_remote(
		&db,
		&origin_b(),
		1,
		ENTITY_ITEM_PIN,
		&id,
		Hlc::new(2000, 0),
		OpBody::ItemPin { pinned: true },
		2000,
	);
	assert!(applied.applied);
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM clipboard_items WHERE item_id = '{id}' AND pinned = 1 \
				 AND pin_hlc_ts_ms = 2000 AND pin_origin_device_id = '{}'",
				origin_b()
			)
		),
		1
	);

	// A lower HLC pin loses LWW.
	let older = apply_remote(
		&db,
		&origin_b(),
		2,
		ENTITY_ITEM_PIN,
		&id,
		Hlc::new(1500, 0),
		OpBody::ItemPin { pinned: false },
		2001,
	);
	assert!(older.applied);
	assert_eq!(
		read_i64(
			&db,
			&format!("SELECT count(*) FROM clipboard_items WHERE item_id = '{id}' AND pinned = 1")
		),
		1
	);

	// Same HLC ties are broken by the origin string: "c" beats "b".
	let tie = apply_remote(
		&db,
		&origin_c(),
		1,
		ENTITY_ITEM_PIN,
		&id,
		Hlc::new(2000, 0),
		OpBody::ItemPin { pinned: false },
		2002,
	);
	assert!(tie.applied);
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM clipboard_items WHERE item_id = '{id}' AND pinned = 0 \
				 AND pin_origin_device_id = '{}'",
				origin_c()
			)
		),
		1
	);

	let pin_id = id.clone();
	let (pin_outcome, item) = db
		.run_write_tx(move |tx| {
			let key = space_key();
			tx_set_item_pinned(
				tx,
				SPACE,
				&key,
				&origin_a(),
				Hlc::new(3000, 0),
				3000,
				&pin_id,
				true,
			)
		})
		.expect("local pin");
	assert!(pin_outcome.changed);
	assert!(pin_outcome.pinned);
	assert_eq!(pin_outcome.pin_hlc_ts_ms, 3000);
	assert_eq!(pin_outcome.pin_hlc_counter, 0);
	let pinned_item = item.expect("pin returns the updated item");
	assert!(pinned_item.pinned);

	let duplicate_id = id.clone();
	let (duplicate, none) = db
		.run_write_tx(move |tx| {
			let key = space_key();
			tx_set_item_pinned(
				tx,
				SPACE,
				&key,
				&origin_a(),
				Hlc::new(3100, 0),
				3100,
				&duplicate_id,
				true,
			)
		})
		.expect("duplicate pin is a no-op");
	assert!(!duplicate.changed);
	assert!(none.is_none());

	assert_eq!(
		read_i64(&db, "SELECT count(*) FROM clipboard_items_fts"),
		fts_before
	);
	db.verify_fts_integrity().expect("FTS integrity after pin");
}

// ---------------------------------------------------------------------------
// Delete (reference release + FTS removal + Tombstone Wins)
// ---------------------------------------------------------------------------

#[test]
fn delete_releases_references_removes_fts_and_tombstone_wins() {
	let (_dir, db) = open_db();
	let clock = HlcClock::new(Hlc::new(0, 0));
	let id = item_id(1);
	let hlc = clock.send_at(1000);
	let validated = validated_text("unique deletable text", &blob_hex(1), 12, 1);
	ingest(&db, &id, hlc, 1000, validated);

	let query = search_query("unique deletable", None);
	let before = db
		.run_read_tx(|tx| tx_search_history(tx, &query, 2000))
		.expect("search before delete");
	assert_eq!(before.items.len(), 1);

	let delete_id = id.clone();
	let deleted = db
		.run_write_tx(move |tx| {
			let key = space_key();
			tx_delete_item(
				tx,
				SPACE,
				&key,
				&origin_a(),
				Hlc::new(2000, 0),
				2000,
				&delete_id,
			)
		})
		.expect("delete item");
	assert!(!deleted.already_deleted);
	assert_eq!(deleted.released_blob_count, 1);
	assert_eq!(deleted.tombstone_hlc_ts_ms, 2000);
	assert_eq!(deleted.tombstone_hlc_counter, 0);

	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM blobs WHERE blake3_hex = '{}' \
				 AND ref_count = 0 AND pending_gc = 1",
				blob_hex(1)
			)
		),
		1
	);
	assert_eq!(
		read_i64(
			&db,
			&format!("SELECT count(*) FROM item_representations WHERE item_id = '{id}'")
		),
		0
	);
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM clipboard_items WHERE item_id = '{id}' \
				 AND is_deleted = 1 AND preview_text IS NULL AND search_text IS NULL \
				 AND total_bytes = 0 AND pinned = 0"
			)
		),
		1
	);
	assert_eq!(
		read_i64(
			&db,
			"SELECT count(*) FROM clipboard_items_fts WHERE clipboard_items_fts MATCH 'unique'"
		),
		0
	);

	let after = db
		.run_read_tx(|tx| tx_search_history(tx, &query, 2000))
		.expect("search after delete");
	assert!(after.items.is_empty());
	db.verify_fts_integrity()
		.expect("FTS integrity after delete");

	let again_id = id.clone();
	let again = db
		.run_write_tx(move |tx| {
			let key = space_key();
			tx_delete_item(
				tx,
				SPACE,
				&key,
				&origin_a(),
				Hlc::new(3000, 0),
				3000,
				&again_id,
			)
		})
		.expect("delete is idempotent");
	assert!(again.already_deleted);
	assert_eq!(again.tombstone_hlc_ts_ms, 2000);

	// Tombstone Wins: a later remote upsert and pin cannot resurrect it.
	let upsert = apply_remote(
		&db,
		&origin_b(),
		1,
		ENTITY_ITEM_UPSERT,
		&id,
		Hlc::new(4000, 0),
		OpBody::ItemUpsert(upsert_body(4000, "resurrected", &blob_hex(9), 9)),
		4000,
	);
	assert!(upsert.applied);
	let pin = apply_remote(
		&db,
		&origin_b(),
		2,
		ENTITY_ITEM_PIN,
		&id,
		Hlc::new(4100, 0),
		OpBody::ItemPin { pinned: true },
		4100,
	);
	assert!(pin.applied);
	assert!(db
		.run_read_tx(|tx| tx_get_item(tx, &id))
		.expect("get tombstone")
		.is_none());
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM clipboard_items WHERE item_id = '{id}' \
				 AND is_deleted = 1 AND pinned = 0"
			)
		),
		1
	);
	assert_eq!(
		read_i64(
			&db,
			&format!("SELECT count(*) FROM item_representations WHERE item_id = '{id}'")
		),
		0
	);
}

#[test]
fn remote_delete_creates_tombstone_shell_that_blocks_old_upsert() {
	let (_dir, db) = open_db();
	let id = item_id(7);
	let deleted = apply_remote(
		&db,
		&origin_b(),
		1,
		ENTITY_ITEM_DELETE,
		&id,
		Hlc::new(5000, 0),
		OpBody::ItemDelete,
		5000,
	);
	assert!(deleted.applied);
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM clipboard_items WHERE item_id = '{id}' \
				 AND is_deleted = 1 AND kind = 'text' AND origin_device_id = '{}' \
				 AND sort_ts_ms = 5000 AND total_bytes = 0 AND created_hlc_ts_ms = 5000 \
				 AND delete_origin_device_id = '{}'",
				origin_b(),
				origin_b()
			)
		),
		1
	);
	assert!(db
		.run_read_tx(|tx| tx_get_item(tx, &id))
		.expect("get tombstone shell")
		.is_none());

	let late_upsert = apply_remote(
		&db,
		&origin_c(),
		1,
		ENTITY_ITEM_UPSERT,
		&id,
		Hlc::new(4000, 0),
		OpBody::ItemUpsert(upsert_body(4000, "too late", &blob_hex(8), 8)),
		5001,
	);
	assert!(late_upsert.applied);
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM clipboard_items WHERE item_id = '{id}' AND is_deleted = 1"
			)
		),
		1
	);

	let newer_delete = apply_remote(
		&db,
		&origin_c(),
		2,
		ENTITY_ITEM_DELETE,
		&id,
		Hlc::new(6000, 0),
		OpBody::ItemDelete,
		6002,
	);
	assert!(newer_delete.applied);
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM clipboard_items WHERE item_id = '{id}' \
				 AND delete_hlc_ts_ms = 6000 AND delete_origin_device_id = '{}'",
				origin_c()
			)
		),
		1
	);
}

// ---------------------------------------------------------------------------
// Remote apply: out-of-order pin then upsert
// ---------------------------------------------------------------------------

#[test]
fn pending_pinning_ops_replay_when_the_upsert_arrives() {
	let (_dir, db) = open_db();
	let id = item_id(11);
	let old_pin = apply_remote(
		&db,
		&origin_b(),
		1,
		ENTITY_ITEM_PIN,
		&id,
		Hlc::new(7000, 0),
		OpBody::ItemPin { pinned: false },
		7000,
	);
	assert!(old_pin.applied);
	let new_pin = apply_remote(
		&db,
		&origin_b(),
		2,
		ENTITY_ITEM_PIN,
		&id,
		Hlc::new(7100, 0),
		OpBody::ItemPin { pinned: true },
		7101,
	);
	assert!(new_pin.applied);
	assert!(db
		.run_read_tx(|tx| tx_get_item(tx, &id))
		.expect("item absent before upsert")
		.is_none());

	let upsert = apply_remote(
		&db,
		&origin_b(),
		3,
		ENTITY_ITEM_UPSERT,
		&id,
		Hlc::new(7200, 0),
		OpBody::ItemUpsert(upsert_body(7200, "late item", &blob_hex(21), 8)),
		7202,
	);
	assert!(upsert.applied);
	let item = db
		.run_read_tx(|tx| tx_get_item(tx, &id))
		.expect("get late item")
		.expect("late item exists");
	assert_eq!(item.kind, ItemKind::Text);
	assert_eq!(item.origin_device_id, origin_b());
	assert_eq!(item.sort_ts_ms, 7200);
	assert!(item.pinned);
	assert_eq!(item.representations.len(), 1);
	assert_eq!(item.representations[0].state, RepresentationState::Missing);
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM clipboard_items WHERE item_id = '{id}' \
				 AND pin_hlc_ts_ms = 7100 AND pin_origin_device_id = '{}'",
				origin_b()
			)
		),
		1
	);

	// Duplicate sequence with a different ciphertext must be rejected.
	let key = space_key();
	let origin_b = origin_b();
	let meta = OpAadMeta {
		space_id: SPACE,
		space_key_id: key.key_id(),
		origin_device_id: origin_b.as_str(),
		origin_seq: 3,
		hlc: Hlc::new(7200, 0),
	};
	let envelope = OpBodyEnvelope {
		entity_type: ENTITY_ITEM_PIN.to_owned(),
		entity_id: id.clone(),
		body: OpBody::ItemPin { pinned: false },
	};
	let plaintext = encode_op_body(&envelope).expect("encode duplicate body");
	let payload = encrypt_oplog_payload(&key, &meta, &plaintext).expect("encrypt duplicate");
	let duplicate = db
		.run_write_tx(move |tx| {
			let key = space_key();
			let op = RemoteOp {
				space_id: SPACE,
				space_key: &key,
				origin_device_id: origin_b.as_str(),
				origin_seq: 3,
				entity_type: ENTITY_ITEM_PIN,
				entity_id: id.as_str(),
				hlc: Hlc::new(7200, 0),
				payload_blob: payload.as_slice(),
				now_ms: 7203,
			};
			tx_apply_remote_op(tx, &op)
		})
		.expect_err("conflicting duplicate must be rejected");
	assert!(matches!(duplicate, CoreError::CorruptData { .. }));
}

// ---------------------------------------------------------------------------
// Cache eviction
// ---------------------------------------------------------------------------

#[test]
fn evict_item_cache_skips_local_shared_and_leased_blobs() {
	let (_dir, db) = open_db();
	let item = item_id(21);
	let other = item_id(22);
	let local = blob_hex(101);
	let remote = blob_hex(102);
	let shared = blob_hex(103);
	let leased = blob_hex(104);
	let origin = origin_a();
	let sql = format!(
		"INSERT INTO blobs (blake3_hex, size_bytes, origin, state, durable, ref_count, \
		 pending_gc, last_access_ms, created_ms, verified_groups) VALUES \
		 ('{local}', 10, 'local_source', 'complete', 1, 1, 0, 1, 1, NULL), \
		 ('{remote}', 20, 'remote_cache', 'complete', 1, 1, 0, 2, 2, NULL), \
		 ('{shared}', 30, 'remote_cache', 'complete', 1, 2, 0, 3, 3, NULL), \
		 ('{leased}', 40, 'remote_cache', 'complete', 1, 1, 0, 4, 4, NULL); \
		 INSERT INTO clipboard_items (item_id, space_id, kind, origin_device_id, sort_ts_ms, \
		 total_bytes, created_hlc_ts_ms, created_hlc_counter, created_ms, updated_ms) VALUES \
		 ('{item}', 'default', 'text', '{origin}', 10, 100, 1, 0, 10, 10), \
		 ('{other}', 'default', 'text', '{origin}', 11, 30, 1, 0, 11, 11); \
		 INSERT INTO item_representations (item_id, rep_index, mime, rel_name, blake3_hex, \
		 size_bytes) VALUES \
		 ('{item}', 0, 'text/plain', NULL, '{local}', 10), \
		 ('{item}', 1, 'text/plain', NULL, '{remote}', 20), \
		 ('{item}', 2, 'text/plain', NULL, '{shared}', 30), \
		 ('{item}', 3, 'text/plain', NULL, '{leased}', 40), \
		 ('{other}', 0, 'text/plain', NULL, '{shared}', 30);"
	);
	exec_sql(&db, &sql);

	let leased_hash = leased.clone();
	let target = item.clone();
	let (outcome, files) = db
		.run_write_tx(move |tx| {
			tx_evict_item_local_cache(tx, &target, |hash| hash == leased_hash.as_str())
		})
		.expect("evict item cache");
	assert_eq!(outcome.item_id, item);
	assert_eq!(outcome.evicted_blobs, 1);
	assert_eq!(outcome.skipped_local_source, 1);
	assert_eq!(outcome.skipped_shared_blobs, 1);
	assert_eq!(outcome.skipped_leased_blobs, 1);
	assert_eq!(outcome.freed_bytes, 20);
	assert_eq!(files, vec![remote.clone()]);

	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM blobs WHERE blake3_hex = '{remote}' \
				 AND state = 'missing' AND durable = 0 AND ref_count = 1"
			)
		),
		1
	);
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM blobs WHERE blake3_hex = '{local}' AND state = 'complete'"
			)
		),
		1
	);
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM blobs WHERE blake3_hex = '{shared}' \
				 AND state = 'complete' AND ref_count = 2"
			)
		),
		1
	);
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM blobs WHERE blake3_hex = '{leased}' AND state = 'complete'"
			)
		),
		1
	);

	let unknown = db
		.run_write_tx(move |tx| tx_evict_item_local_cache(tx, &item_id(999), |_| false))
		.expect_err("unknown item cannot be evicted");
	assert!(matches!(unknown, CoreError::ItemNotFound { .. }));
}

// ---------------------------------------------------------------------------
// GC: history / tombstones / cache
// ---------------------------------------------------------------------------

#[test]
fn gc_history_keeps_newest_unpinned_and_exempts_pinned() {
	let (_dir, db) = open_db();
	let clock = HlcClock::new(Hlc::new(0, 0));
	let base = 10_000i64;
	let mut ids = Vec::new();
	for index in 0..5u32 {
		let id = item_id(30 + index);
		let now = base + i64::from(index) * 10;
		let hlc = clock.send_at(now);
		let validated = validated_text(
			&format!("history gc {index}"),
			&blob_hex(200 + index),
			5,
			u64::from(index) + 1,
		);
		ingest(&db, &id, hlc, now, validated);
		ids.push(id);
	}
	let pinned_id = item_id(40);
	let pinned_now = base - 100;
	let pinned_hlc = clock.send_at(pinned_now);
	let validated = validated_text("pinned oldest item", &blob_hex(300), 5, 99);
	ingest(&db, &pinned_id, pinned_hlc, pinned_now, validated);
	let pin_hlc = clock.send_at(pinned_now + 1);
	let pin_id = pinned_id.clone();
	let (pin, _) = db
		.run_write_tx(move |tx| {
			let key = space_key();
			tx_set_item_pinned(
				tx,
				SPACE,
				&key,
				&origin_a(),
				pin_hlc,
				pinned_now + 1,
				&pin_id,
				true,
			)
		})
		.expect("pin oldest item");
	assert!(pin.changed);

	let gc_now = 20_000i64;
	let deleted = db
		.run_write_tx(move |tx| {
			let key = space_key();
			let gc_clock = HlcClock::new(Hlc::new(gc_now, 0));
			tx_gc_history(tx, SPACE, &key, &origin_a(), &gc_clock, gc_now, 2, 0)
		})
		.expect("gc history");
	assert_eq!(deleted, 3);
	assert_eq!(
		read_i64(
			&db,
			"SELECT count(*) FROM clipboard_items WHERE is_deleted = 0"
		),
		3
	);
	assert_eq!(
		read_i64(
			&db,
			"SELECT count(*) FROM clipboard_items WHERE is_deleted = 1"
		),
		3
	);
	assert!(db
		.run_read_tx(|tx| tx_get_item(tx, &ids[0]))
		.expect("get oldest")
		.is_none());
	assert!(db
		.run_read_tx(|tx| tx_get_item(tx, &ids[4]))
		.expect("get newest")
		.is_some());
	assert!(db
		.run_read_tx(|tx| tx_get_item(tx, &pinned_id))
		.expect("get pinned")
		.is_some());
	assert_eq!(
		read_i64(
			&db,
			"SELECT count(*) FROM oplog WHERE entity_type = 'item_delete'"
		),
		3
	);
}

#[test]
fn gc_history_age_removes_old_unpinned_items() {
	let (_dir, db) = open_db();
	let clock = HlcClock::new(Hlc::new(0, 0));
	let day = 86_400_000i64;
	let now = 10 * day;
	let mut ids = Vec::new();
	for (index, age) in [1i64, 5, 9].into_iter().enumerate() {
		let id = item_id(50 + index as u32);
		let sort = now - age * day;
		let hlc = clock.send_at(sort);
		let validated = validated_text(
			&format!("age {age}"),
			&blob_hex(400 + index as u32),
			5,
			index as u64 + 1,
		);
		ingest(&db, &id, hlc, sort, validated);
		ids.push(id);
	}
	let pin_hlc = clock.send_at(now + 1);
	let pin_id = ids[2].clone();
	let (pin, _) = db
		.run_write_tx(move |tx| {
			let key = space_key();
			tx_set_item_pinned(
				tx,
				SPACE,
				&key,
				&origin_a(),
				pin_hlc,
				now + 1,
				&pin_id,
				true,
			)
		})
		.expect("pin oldest age item");
	assert!(pin.changed);

	let deleted = db
		.run_write_tx(move |tx| {
			let key = space_key();
			let gc_clock = HlcClock::new(Hlc::new(now + 10, 0));
			tx_gc_history(tx, SPACE, &key, &origin_a(), &gc_clock, now, 0, 1)
		})
		.expect("gc age history");
	assert_eq!(deleted, 1);
	assert!(db
		.run_read_tx(|tx| tx_get_item(tx, &ids[0]))
		.expect("age 1 kept")
		.is_some());
	assert!(db
		.run_read_tx(|tx| tx_get_item(tx, &ids[1]))
		.expect("age 5 deleted")
		.is_none());
	assert!(db
		.run_read_tx(|tx| tx_get_item(tx, &ids[2]))
		.expect("pinned age 9 kept")
		.is_some());
}

#[test]
fn gc_tombstones_purges_only_old_retained_tombstones() {
	let (_dir, db) = open_db();
	let clock = HlcClock::new(Hlc::new(0, 0));
	let old_tombstone = item_id(61);
	let new_tombstone = item_id(62);
	let live = item_id(63);
	ingest(
		&db,
		&old_tombstone,
		clock.send_at(1000),
		1000,
		validated_text("old tombstone", &blob_hex(501), 5, 1),
	);
	ingest(
		&db,
		&new_tombstone,
		clock.send_at(2000),
		2000,
		validated_text("new tombstone", &blob_hex(502), 5, 2),
	);
	ingest(
		&db,
		&live,
		clock.send_at(3000),
		3000,
		validated_text("still live", &blob_hex(503), 5, 3),
	);
	for (id, ts) in [(&old_tombstone, 4000i64), (&new_tombstone, 9000i64)] {
		let id = id.to_owned();
		db.run_write_tx(move |tx| {
			let key = space_key();
			tx_delete_item(tx, SPACE, &key, &origin_a(), Hlc::new(ts, 0), ts, &id)
		})
		.expect("delete for tombstone gc");
	}
	let purged = db
		.run_write_tx(move |tx| tx_gc_tombstones(tx, 6000))
		.expect("gc tombstones");
	assert_eq!(purged, 1);
	assert_eq!(
		read_i64(
			&db,
			&format!("SELECT count(*) FROM clipboard_items WHERE item_id = '{old_tombstone}'")
		),
		0
	);
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM clipboard_items WHERE item_id = '{new_tombstone}' \
				 AND is_deleted = 1"
			)
		),
		1
	);
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM clipboard_items WHERE item_id = '{live}' AND is_deleted = 0"
			)
		),
		1
	);
	let purged_later = db
		.run_write_tx(move |tx| tx_gc_tombstones(tx, 10_000))
		.expect("gc tombstones later");
	assert_eq!(purged_later, 1);
	assert_eq!(
		read_i64(
			&db,
			&format!("SELECT count(*) FROM clipboard_items WHERE item_id = '{live}'")
		),
		1
	);
	assert_eq!(read_i64(&db, "SELECT count(*) FROM clipboard_items"), 1);
}

#[test]
fn gc_cache_deletes_orphans_and_evicts_lru_remote_cache() {
	let (_dir, db) = open_db();
	let orphan = blob_hex(601);
	let orphan_leased = blob_hex(602);
	let remote_leased = blob_hex(603);
	let remote_old = blob_hex(604);
	let remote_mid = blob_hex(605);
	let remote_new = blob_hex(606);
	let local = blob_hex(607);
	let sql = format!(
		"INSERT INTO blobs (blake3_hex, size_bytes, origin, state, durable, ref_count, \
		 pending_gc, last_access_ms, created_ms, verified_groups) VALUES \
		 ('{orphan}', 50, 'remote_cache', 'complete', 1, 0, 1, 1, 1, NULL), \
		 ('{orphan_leased}', 50, 'remote_cache', 'complete', 1, 0, 1, 2, 2, NULL), \
		 ('{remote_leased}', 100, 'remote_cache', 'complete', 1, 1, 0, 0, 0, NULL), \
		 ('{remote_old}', 100, 'remote_cache', 'complete', 1, 1, 0, 1, 1, NULL), \
		 ('{remote_mid}', 100, 'remote_cache', 'complete', 1, 1, 0, 2, 2, NULL), \
		 ('{remote_new}', 100, 'remote_cache', 'complete', 1, 1, 0, 3, 3, NULL), \
		 ('{local}', 500, 'local_source', 'complete', 1, 1, 0, 0, 0, NULL);"
	);
	exec_sql(&db, &sql);

	let leased = orphan_leased.clone();
	let (evicted, deleted, files) = db
		.run_write_tx(move |tx| tx_gc_cache_and_orphans(tx, 150, |hash| hash == leased.as_str()))
		.expect("gc cache");
	assert_eq!(deleted, 1);
	assert_eq!(evicted, 3);
	assert_eq!(
		files,
		vec![
			orphan.clone(),
			remote_leased.clone(),
			remote_old.clone(),
			remote_mid.clone(),
		]
	);
	assert_eq!(
		read_i64(
			&db,
			&format!("SELECT count(*) FROM blobs WHERE blake3_hex = '{orphan}'")
		),
		0
	);
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM blobs WHERE blake3_hex = '{orphan_leased}' \
				 AND ref_count = 0 AND pending_gc = 1"
			)
		),
		1
	);
	for hash in [&remote_leased, &remote_old, &remote_mid] {
		assert_eq!(
			read_i64(
				&db,
				&format!(
					"SELECT count(*) FROM blobs WHERE blake3_hex = '{hash}' \
					 AND state = 'missing' AND durable = 0 AND ref_count = 1"
				)
			),
			1
		);
	}
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM blobs WHERE blake3_hex = '{remote_new}' AND state = 'complete'"
			)
		),
		1
	);
	assert_eq!(
		read_i64(
			&db,
			&format!(
				"SELECT count(*) FROM blobs WHERE blake3_hex = '{local}' AND state = 'complete'"
			)
		),
		1
	);
}

// ---------------------------------------------------------------------------
// BlobStore lease/file helpers
// ---------------------------------------------------------------------------

#[test]
fn blob_store_leases_verify_consume_and_delete_files() {
	let dir = tempfile::tempdir().expect("temp dir");
	let profile = dir.path().join("profile");
	let health = Arc::new(HealthCounters::new(0));
	let blobs = BlobStore::new(&profile, Arc::clone(&health)).expect("open blob store");
	let data = b"hello blob store".to_vec();
	let receipt = blobs.ingest_bytes(&data).expect("ingest bytes");
	let hex = bytes_to_hex(&receipt.blake3);
	assert_eq!(receipt.size_bytes, data.len() as u64);
	assert!(blobs.is_blob_leased(&hex));
	assert!(blobs.blob_file_if_exists(&hex).is_some());
	blobs
		.verify_ingest_lease(receipt.lease_id, &hex, receipt.size_bytes)
		.expect("verify valid lease");
	let wrong_hash = blob_hex(999);
	assert!(matches!(
		blobs.verify_ingest_lease(receipt.lease_id, &wrong_hash, receipt.size_bytes),
		Err(CoreError::IngestLeaseInvalid { .. })
	));
	assert!(matches!(
		blobs.verify_ingest_lease(receipt.lease_id, &hex, receipt.size_bytes + 1),
		Err(CoreError::IngestLeaseInvalid { .. })
	));
	assert!(matches!(
		blobs.verify_ingest_lease(receipt.lease_id + 100, &hex, receipt.size_bytes),
		Err(CoreError::IngestLeaseInvalid { .. })
	));
	assert_eq!(
		blobs.delete_blob_file(&hex).expect("delete while leased"),
		0
	);
	assert!(blobs.blob_file_if_exists(&hex).is_some());
	blobs.consume_ingest_leases(&[receipt.lease_id]);
	assert!(!blobs.is_blob_leased(&hex));

	let outboard = profile
		.join("outboard")
		.join(&hex[..2])
		.join(format!("{hex}.obao"));
	fs::create_dir_all(outboard.parent().expect("outboard parent")).expect("create outboard dir");
	fs::write(&outboard, b"stale outboard").expect("write outboard");
	let before = health
		.snapshot(CorePhase::Running, "profile", 1)
		.blob_cache_bytes;
	assert_eq!(before, data.len() as u64);
	let freed = blobs.delete_blob_file(&hex).expect("delete blob file");
	assert_eq!(freed, data.len() as u64);
	assert!(blobs.blob_file_if_exists(&hex).is_none());
	assert!(!outboard.exists());
	assert_eq!(
		health
			.snapshot(CorePhase::Running, "profile", 1)
			.blob_cache_bytes,
		0
	);
	assert_eq!(blobs.delete_blob_file(&hex).expect("delete again"), 0);
}

// ---------------------------------------------------------------------------
// Export materialization
// ---------------------------------------------------------------------------

#[test]
fn export_manager_materializes_releases_and_cleans_startup_residue() {
	let dir = tempfile::tempdir().expect("temp dir");
	let profile = dir.path().join("profile");
	let stale = profile.join("exports").join("stale-export");
	fs::create_dir_all(&stale).expect("create stale export");
	fs::write(stale.join("orphan.txt"), b"stale").expect("write stale file");
	let source_a = profile.join("blobs").join("aa").join("source-a");
	let source_b = profile.join("blobs").join("bb").join("source-b");
	fs::create_dir_all(source_a.parent().expect("parent a")).expect("mkdir a");
	fs::create_dir_all(source_b.parent().expect("parent b")).expect("mkdir b");
	fs::write(&source_a, b"first file").expect("write source a");
	fs::write(&source_b, b"second file").expect("write source b");

	let manager = ExportManager::new(&profile).expect("create export manager");
	assert!(profile.join("exports").is_dir());
	assert!(
		!stale.exists(),
		"startup must clear stale export directories"
	);

	let files = vec![
		(0u32, "nested/first.txt".to_owned(), source_a.clone(), 10u64),
		(1u32, "second.txt".to_owned(), source_b.clone(), 11u64),
	];
	let lease = manager
		.materialize_export("item-export", &files)
		.expect("materialize export");
	assert_eq!(lease.item_id, "item-export");
	assert_eq!(lease.export_id.len(), 36);
	assert_eq!(lease.files.len(), 2);
	assert_eq!(lease.files[0].rel_name, "nested/first.txt");
	assert_eq!(lease.files[1].size_bytes, 11);
	for exported in &lease.files {
		assert!(Path::new(&exported.exported_path).is_file());
	}
	let export_dir = profile.join("exports").join(&lease.export_id);
	assert!(export_dir.is_dir());
	let first_exported = export_dir.join("nested").join("first.txt");
	assert_eq!(
		fs::read(&first_exported).expect("read exported first"),
		b"first file"
	);
	manager
		.release_export(&lease.export_id)
		.expect("release export");
	assert!(!export_dir.exists());
	manager
		.release_export(&lease.export_id)
		.expect("release is idempotent");

	let bad = vec![(0u32, "../escape.txt".to_owned(), source_a.clone(), 10u64)];
	let rejected = manager
		.materialize_export("bad", &bad)
		.expect_err("path traversal must be rejected");
	assert!(matches!(rejected, CoreError::InvalidArgument { .. }));
	assert_eq!(
		fs::read_dir(profile.join("exports"))
			.expect("read exports")
			.count(),
		0
	);
	let missing_source = vec![(
		0u32,
		"missing.txt".to_owned(),
		profile.join("blobs").join("missing"),
		10u64,
	)];
	let missing = manager
		.materialize_export("missing", &missing_source)
		.expect_err("missing source must fail");
	assert!(matches!(missing, CoreError::Io { .. }));

	let second = manager
		.materialize_export("item-2", &files)
		.expect("materialize second export");
	let second_dir = profile.join("exports").join(&second.export_id);
	assert!(second_dir.is_dir());
	manager.release_all();
	assert!(!second_dir.exists());
}
