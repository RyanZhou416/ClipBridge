//! Integration coverage for the peer trust state machine (`domain::peers`) and
//! the deterministic SpaceKey convergence / OpLog sync engine (`sync::engine`).

use std::collections::BTreeMap;

use cb_core::api::clipboard_types::{ClipboardMeta, HistoryQuery, ItemKind, LocalRepresentation};
use cb_core::api::error::CoreError;
use cb_core::api::types::{PeerAddrs, PeerPage, PeerPolicyPatch, PeerQuery, TrustState};
use cb_core::domain::clipboard::{validate_clipboard_meta, ValidatedIngest};
use cb_core::domain::peers::{
	tx_approve_peer, tx_get_peer, tx_list_peers, tx_list_peers_page, tx_record_authenticated_peer,
	tx_revoke_peer, tx_set_peer_policy, PeerAuthOutcome, PeerRow,
};
use cb_core::identity::account::AccountRootKey;
use cb_core::identity::recovery::derive_recovery_keypair;
use cb_core::identity::space::{
	unwrap_with_account, wrap_with_account, wrap_with_recovery, SpaceKey, SpaceWrapMeta,
};
use cb_core::policy::ProfilePolicy;
use cb_core::store::clipboard_read::tx_list_history;
use cb_core::store::clipboard_write::{tx_delete_item, tx_ingest_local_item};
use cb_core::store::db::{AccountMeta, SpaceRow, StateDb};
use cb_core::sync::engine::{
	tx_apply_oplog_batch, tx_converge_space_key, tx_is_clipboard_blob_authorized,
	tx_load_oplog_vector, tx_load_space_offer, tx_mark_representation_blob_ready,
	tx_read_missing_oplog_batch, BatchApplyOutcome, SpaceConvergeOutcome, SyncVectorHead,
};
use cb_core::sync::oplog::{decrypt_oplog_payload, OpAadMeta};
use cb_core::util::hash::{bytes_to_hex, hex_to_fixed};
use cb_core::util::hlc::Hlc;

const SPACE: &str = "default";

fn repeat_char(character: char) -> String {
	character.to_string().repeat(64)
}
fn item_id(serial: u32) -> String {
	format!("0190b6a2-0000-7000-8000-{serial:012}")
}
fn blob_hex(serial: u32) -> String {
	format!("{serial:064x}")
}
fn addrs(observed_ms: i64) -> PeerAddrs {
	PeerAddrs {
		relay_url: Some("https://relay.example".to_owned()),
		direct_addrs: vec!["192.168.1.20:4433".to_owned()],
		observed_ms,
	}
}

/// A minimal profile with dummy wraps for tests that never unwrap the space.
fn open_db(space_key_id: [u8; 16]) -> (tempfile::TempDir, StateDb) {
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
		space_key_id,
		wrapped_by_account: [2u8; 73],
		wrapped_by_recovery: [3u8; 105],
		created_ms: 1,
		updated_ms: 1,
	};
	db.bootstrap_profile(&meta, &space, &[], 1)
		.expect("bootstrap profile");
	(dir, db)
}

/// A profile whose wraps are genuinely created for `key` at `created_ms`.
fn bootstrap_device(
	key: &SpaceKey,
	created_ms: i64,
	ark: &AccountRootKey,
	recovery_pub: &[u8; 32],
) -> (tempfile::TempDir, StateDb) {
	let dir = tempfile::tempdir().expect("create temp dir");
	let db = StateDb::open(&dir.path().join("state.db")).expect("open state db");
	let meta = AccountMeta {
		account_uid: "acct-test".to_owned(),
		key_epoch: 1,
		ark_version: 1,
		created_ms: 1,
		recovery_pub_key_hex: bytes_to_hex(recovery_pub),
	};
	let wrap_meta = SpaceWrapMeta {
		space_id: SPACE,
		space_epoch: 0,
		created_ms,
		space_key_id: key.key_id(),
	};
	let wrapped_by_account = wrap_with_account(ark, key, &wrap_meta).expect("wrap account side");
	let wrapped_by_recovery =
		wrap_with_recovery(recovery_pub, key, &wrap_meta).expect("wrap recovery side");
	let space = SpaceRow {
		space_id: SPACE.to_owned(),
		name: "Default".to_owned(),
		space_epoch: 0,
		space_key_id: key.key_id(),
		wrapped_by_account,
		wrapped_by_recovery,
		created_ms,
		updated_ms: created_ms,
	};
	db.bootstrap_profile(&meta, &space, &[], 1)
		.expect("bootstrap profile");
	(dir, db)
}

fn validated_text(text: &str, hex: &str, size: u64) -> ValidatedIngest {
	let meta = ClipboardMeta {
		kind: ItemKind::Text,
		representations: vec![LocalRepresentation {
			rep_index: 0,
			mime: "text/plain".to_owned(),
			rel_name: None,
			blake3_hex: hex.to_owned(),
			size_bytes: size,
			ingest_lease_id: 1,
		}],
		preview_text: Some(text.to_owned()),
		search_text: Some(text.to_owned()),
		acknowledge_over_soft: false,
	};
	validate_clipboard_meta(meta, &ProfilePolicy::default()).expect("validate clipboard meta")
}

fn ingest_item(
	db: &StateDb,
	key: &SpaceKey,
	origin: &str,
	item: &str,
	text: &str,
	blob: &str,
	hlc_ms: i64,
) {
	let key_bytes = *key.as_bytes();
	let origin = origin.to_owned();
	let item = item.to_owned();
	let validated = validated_text(text, blob, text.len() as u64);
	db.run_write_tx(move |tx| {
		let key = SpaceKey::from_bytes(key_bytes);
		tx_ingest_local_item(
			tx,
			SPACE,
			&key,
			&origin,
			Hlc::new(hlc_ms, 0),
			hlc_ms,
			&item,
			&validated,
		)
	})
	.expect("ingest clipboard item");
}

fn history_map(db: &StateDb) -> BTreeMap<String, Option<String>> {
	let space_id = SPACE.to_owned();
	db.run_read_tx(move |tx| {
		let query = HistoryQuery {
			space_id: Some(space_id),
			..HistoryQuery::default()
		};
		let page = tx_list_history(tx, &query)?;
		Ok(page
			.items
			.into_iter()
			.map(|item| (item.item_id, item.preview_text))
			.collect())
	})
	.expect("list history")
}

fn decrypted_ops(db: &StateDb, key: &SpaceKey) -> BTreeMap<([u8; 32], u64), Vec<u8>> {
	let ops = db
		.run_read_tx(|tx| tx_read_missing_oplog_batch(tx, SPACE, &[], 128, 1 << 20))
		.expect("read all ops");
	let mut out = BTreeMap::new();
	for op in ops {
		let origin = bytes_to_hex(&op.origin_id);
		let meta = OpAadMeta {
			space_id: SPACE,
			space_key_id: key.key_id(),
			origin_device_id: &origin,
			origin_seq: op.seq,
			hlc: Hlc::new(op.hlc_ts_ms, op.hlc_counter),
		};
		let plaintext = decrypt_oplog_payload(key, &meta, &op.ciphertext).expect("decrypt op");
		out.insert((op.origin_id, op.seq), plaintext);
	}
	out
}

fn assert_applied(outcome: &BatchApplyOutcome, expected: u32) {
	match outcome {
		BatchApplyOutcome::Applied {
			applied_count,
			outcomes,
			..
		} => {
			assert_eq!(*applied_count, expected);
			assert_eq!(outcomes.len(), expected as usize);
			assert!(outcomes.iter().all(|entry| entry.applied));
		}
		other => panic!("expected Applied, got {other:?}"),
	}
}

fn record(
	db: &StateDb,
	endpoint_id: &str,
	device_name: &str,
	observed: Option<PeerAddrs>,
	auto: bool,
	re_pair: bool,
	now_ms: i64,
) -> PeerAuthOutcome {
	let endpoint_id = endpoint_id.to_owned();
	let device_name = device_name.to_owned();
	db.run_write_tx(move |tx| {
		tx_record_authenticated_peer(
			tx,
			&endpoint_id,
			&device_name,
			observed.as_ref(),
			auto,
			re_pair,
			true,
			true,
			now_ms,
		)
	})
	.expect("record authenticated peer")
}

fn peer_row(db: &StateDb, endpoint_id: &str) -> Option<PeerRow> {
	let endpoint_id = endpoint_id.to_owned();
	db.run_read_tx(move |tx| tx_get_peer(tx, &endpoint_id))
		.expect("get peer")
}

fn approve(db: &StateDb, endpoint_id: &str, observed: Option<PeerAddrs>, now_ms: i64) -> PeerRow {
	let endpoint_id = endpoint_id.to_owned();
	db.run_write_tx(move |tx| {
		tx_approve_peer(
			tx,
			&endpoint_id,
			"Approved Device",
			observed.as_ref(),
			true,
			true,
			now_ms,
		)
	})
	.expect("approve peer")
}

fn revoke(db: &StateDb, endpoint_id: &str, now_ms: i64) -> PeerRow {
	let endpoint_id = endpoint_id.to_owned();
	db.run_write_tx(move |tx| tx_revoke_peer(tx, &endpoint_id, now_ms))
		.expect("revoke peer")
}

fn set_policy(
	db: &StateDb,
	endpoint_id: &str,
	patch: PeerPolicyPatch,
	now_ms: i64,
) -> Result<PeerRow, CoreError> {
	let endpoint_id = endpoint_id.to_owned();
	db.run_write_tx(move |tx| tx_set_peer_policy(tx, &endpoint_id, &patch, now_ms))
}

fn peer_page(db: &StateDb, query: PeerQuery) -> PeerPage {
	db.run_read_tx(move |tx| {
		tx_list_peers_page(
			tx,
			&query,
			|_endpoint: &str| -> (bool, u64, Option<String>) { (false, 0, None) },
		)
	})
	.expect("peer page")
}

fn peer_ids(page: &PeerPage) -> Vec<String> {
	page.peers
		.iter()
		.map(|peer| peer.endpoint_id.clone())
		.collect()
}

fn authorize(db: &StateDb, item: &str, blob: &str) -> Option<u64> {
	let item = item.to_owned();
	let blob = blob.to_owned();
	db.run_read_tx(move |tx| tx_is_clipboard_blob_authorized(tx, &item, &blob))
		.expect("authorize clipboard blob")
}

#[test]
fn peer_trust_state_machine_ordering_and_pagination() {
	let key = SpaceKey::from_bytes([7u8; 32]);
	let (_dir, db) = open_db(key.key_id());
	let pending = repeat_char('a');
	let auto = repeat_char('c');
	let pending_second = repeat_char('d');
	let trusted_second = repeat_char('e');
	let revoked_peer = repeat_char('f');
	let missing = repeat_char('0');

	// Unknown -> PendingTrust (manual policy).
	match record(
		&db,
		&pending,
		"Pending Device",
		Some(addrs(1_000)),
		false,
		false,
		1_000,
	) {
		PeerAuthOutcome::PendingTrust(row) => {
			assert_eq!(row.trust_state, TrustState::PendingTrust);
			assert!(row.share_to && row.accept_from);
			assert!(row.last_addrs.is_some());
		}
		other => panic!("expected PendingTrust, got {other:?}"),
	}
	// PendingTrust -> Trusted via same-account auto-trust.
	match record(
		&db,
		&pending,
		"Pending Device Renamed",
		Some(addrs(2_000)),
		true,
		false,
		2_000,
	) {
		PeerAuthOutcome::Trusted(row) => {
			assert_eq!(row.trust_state, TrustState::Trusted);
			assert_eq!(row.device_name, "Pending Device Renamed");
		}
		other => panic!("expected Trusted, got {other:?}"),
	}
	let promoted = peer_row(&db, &pending).expect("promoted row");
	assert_eq!(promoted.trust_state, TrustState::Trusted);
	assert_eq!(promoted.created_ms, 1_000);
	assert_eq!(promoted.updated_ms, 2_000);
	// Unknown + auto-trust same account -> Trusted immediately.
	match record(
		&db,
		&auto,
		"Auto Device",
		Some(addrs(3_000)),
		true,
		false,
		3_000,
	) {
		PeerAuthOutcome::Trusted(row) => {
			assert_eq!(row.trust_state, TrustState::Trusted);
			assert_eq!(row.updated_ms, 3_000);
		}
		other => panic!("expected auto Trusted, got {other:?}"),
	}
	// Trusted -> Revoked clears the address book but keeps the refusal fact.
	let revoked_row = revoke(&db, &pending, 4_000);
	assert_eq!(revoked_row.trust_state, TrustState::Revoked);
	assert!(revoked_row.last_addrs.is_none());
	assert_eq!(revoked_row.revoked_ms, Some(4_000));
	let stored = peer_row(&db, &pending).expect("revoked row");
	assert_eq!(stored.trust_state, TrustState::Revoked);
	assert!(stored.last_addrs.is_none());
	let info = stored.to_peer_info(false, 0, None);
	assert_eq!(info.endpoint_id, pending);
	assert_eq!(info.trust_state, TrustState::Revoked);
	assert!(info.pending_sas.is_none());
	// Revoked refuses automatic trust.
	match record(
		&db,
		&pending,
		"Revoked Device",
		Some(addrs(5_000)),
		true,
		false,
		5_000,
	) {
		PeerAuthOutcome::RevokedBlocked(row) => assert_eq!(row.trust_state, TrustState::Revoked),
		other => panic!("expected RevokedBlocked, got {other:?}"),
	}
	assert_eq!(
		peer_row(&db, &pending).expect("blocked row").trust_state,
		TrustState::Revoked
	);
	// Explicit re-pairing keeps the DB row Revoked until approve_peer.
	match record(
		&db,
		&pending,
		"Revoked Device",
		Some(addrs(6_000)),
		true,
		true,
		6_000,
	) {
		PeerAuthOutcome::RevokedRePairing(row) => assert_eq!(row.trust_state, TrustState::Revoked),
		other => panic!("expected RevokedRePairing, got {other:?}"),
	}
	let during = peer_row(&db, &pending).expect("re-pairing row");
	assert_eq!(during.trust_state, TrustState::Revoked);
	assert!(during.last_addrs.is_none());

	let approved = approve(&db, &pending, Some(addrs(6_000)), 6_500);
	assert_eq!(approved.trust_state, TrustState::Trusted);
	assert!(approved.revoked_ms.is_none());
	assert_eq!(approved.updated_ms, 6_500);
	assert_eq!(approved.last_addrs, Some(addrs(6_000)));
	let patched = set_policy(
		&db,
		&pending,
		PeerPolicyPatch {
			share_to: Some(false),
			accept_from: None,
		},
		7_000,
	)
	.expect("patch policy");
	assert!(!patched.share_to);
	assert!(patched.accept_from);
	assert_eq!(patched.updated_ms, 7_000);

	// Ordering/pagination fixtures at controlled `updated_ms` values.
	match record(
		&db,
		&pending_second,
		"Second Pending",
		None,
		false,
		false,
		8_000,
	) {
		PeerAuthOutcome::PendingTrust(_) => {}
		other => panic!("expected PendingTrust, got {other:?}"),
	}
	match record(
		&db,
		&trusted_second,
		"Second Trusted",
		None,
		true,
		false,
		8_500,
	) {
		PeerAuthOutcome::Trusted(_) => {}
		other => panic!("expected Trusted, got {other:?}"),
	}
	match record(&db, &revoked_peer, "Soon Revoked", None, true, false, 9_000) {
		PeerAuthOutcome::Trusted(_) => {}
		other => panic!("expected Trusted, got {other:?}"),
	}
	let _ = revoke(&db, &revoked_peer, 9_000);

	// set_peer_policy rejects Revoked and missing rows.
	let revoked_error = set_policy(
		&db,
		&revoked_peer,
		PeerPolicyPatch {
			share_to: Some(true),
			accept_from: None,
		},
		9_000,
	)
	.expect_err("policy on revoked peer");
	assert!(matches!(revoked_error, CoreError::PeerRevoked { .. }));
	let missing_error = set_policy(&db, &missing, PeerPolicyPatch::default(), 9_000)
		.expect_err("policy on missing peer");
	assert!(matches!(missing_error, CoreError::PeerNotTrusted { .. }));
	let revoke_error = db
		.run_write_tx({
			let missing = missing.clone();
			move |tx| tx_revoke_peer(tx, &missing, 9_000)
		})
		.expect_err("revoke missing peer");
	assert!(matches!(revoke_error, CoreError::PeerNotTrusted { .. }));

	// Pending first, then Trusted, then Revoked; same state newest first.
	let all = db
		.run_read_tx(|tx| {
			tx_list_peers(
				tx,
				&PeerQuery {
					include_revoked: true,
					..PeerQuery::default()
				},
			)
		})
		.expect("list peers");
	let ids: Vec<String> = all.iter().map(|row| row.endpoint_id.clone()).collect();
	assert_eq!(
		ids,
		vec![
			pending_second.clone(),
			trusted_second.clone(),
			pending.clone(),
			auto.clone(),
			revoked_peer.clone()
		]
	);
	let visible = db
		.run_read_tx(|tx| tx_list_peers(tx, &PeerQuery::default()))
		.expect("list visible peers");
	let visible_ids: Vec<String> = visible.iter().map(|row| row.endpoint_id.clone()).collect();
	assert_eq!(
		visible_ids,
		vec![
			pending_second.clone(),
			trusted_second.clone(),
			pending.clone(),
			auto.clone()
		]
	);

	let page_one = peer_page(
		&db,
		PeerQuery {
			include_revoked: true,
			after_cursor: None,
			limit: Some(2),
		},
	);
	assert_eq!(
		peer_ids(&page_one),
		vec![pending_second.clone(), trusted_second.clone()]
	);
	let cursor_one = page_one.next_cursor.clone().expect("page one cursor");
	let page_two = peer_page(
		&db,
		PeerQuery {
			include_revoked: true,
			after_cursor: Some(cursor_one),
			limit: Some(2),
		},
	);
	assert_eq!(peer_ids(&page_two), vec![pending.clone(), auto.clone()]);
	let cursor_two = page_two.next_cursor.clone().expect("page two cursor");
	let page_three = peer_page(
		&db,
		PeerQuery {
			include_revoked: true,
			after_cursor: Some(cursor_two),
			limit: Some(2),
		},
	);
	assert_eq!(peer_ids(&page_three), vec![revoked_peer.clone()]);
	assert!(page_three.next_cursor.is_none());
}

#[test]
fn space_key_convergence_and_bidirectional_oplog_sync() {
	const UID: &str = "alice@example.com";
	const PASSWORD: &str = "correct horse battery staple";
	let ark = AccountRootKey::derive(UID, PASSWORD).expect("derive ark");
	let recovery = derive_recovery_keypair(&[7u8; 20]);
	let recovery_pub = *recovery.public_key();
	let key_a = SpaceKey::generate();
	let key_b = SpaceKey::generate();
	let (_dir_a, db_a) = bootstrap_device(&key_a, 1_000, &ark, &recovery_pub);
	let (_dir_b, db_b) = bootstrap_device(&key_b, 2_000, &ark, &recovery_pub);
	let origin_a = repeat_char('1');
	let origin_b = repeat_char('2');
	let item_a = item_id(1);
	let item_b = item_id(2);
	ingest_item(
		&db_a,
		&key_a,
		&origin_a,
		&item_a,
		"alpha",
		&blob_hex(1),
		1_700_000_000_000,
	);
	ingest_item(
		&db_b,
		&key_b,
		&origin_b,
		&item_b,
		"beta",
		&blob_hex(2),
		1_700_000_000_001,
	);

	let offer_a = db_a
		.run_read_tx(|tx| tx_load_space_offer(tx, SPACE))
		.expect("load space offer");
	assert_eq!(offer_a.space_key_id, key_a.key_id());
	assert_eq!(offer_a.created_ms, 1_000);
	assert_eq!(offer_a.wrapped_by_account.len(), 73);

	// Device B (loser: later created_ms) adopts A's strictly better key.
	let key_b_bytes = *key_b.as_bytes();
	let offer_for_b = offer_a.clone();
	let uid = UID.to_owned();
	let password = PASSWORD.to_owned();
	let outcome = db_b
		.run_write_tx(move |tx| {
			let ark = AccountRootKey::derive(&uid, &password).expect("derive ark");
			let current = SpaceKey::from_bytes(key_b_bytes);
			tx_converge_space_key(tx, &offer_for_b, &current, &ark, &recovery_pub, 5_000)
		})
		.expect("converge space key");
	match outcome {
		SpaceConvergeOutcome::Adopted {
			new_space_key,
			space_info,
			rewrapped_ops,
		} => {
			assert_eq!(new_space_key.key_id(), key_a.key_id());
			assert_eq!(space_info.space_key_id_hex, bytes_to_hex(&key_a.key_id()));
			assert_eq!(space_info.space_epoch, 0);
			assert_eq!(space_info.created_ms, 1_000);
			assert_eq!(rewrapped_ops, 1);
		}
		other => panic!("expected Adopted, got {other:?}"),
	}

	let b_offer = db_b
		.run_read_tx(|tx| tx_load_space_offer(tx, SPACE))
		.expect("load converged offer");
	assert_eq!(b_offer.space_key_id, key_a.key_id());
	assert_eq!(b_offer.created_ms, 1_000);
	let created = i64::try_from(b_offer.created_ms).expect("created_ms");
	let wrap_meta = SpaceWrapMeta {
		space_id: SPACE,
		space_epoch: b_offer.space_epoch,
		created_ms: created,
		space_key_id: b_offer.space_key_id,
	};
	let unwrapped = unwrap_with_account(&ark, &b_offer.wrapped_by_account, &wrap_meta)
		.expect("unwrap new wrap");
	assert_eq!(unwrapped.key_id(), key_a.key_id());

	// B's local oplog row was re-encrypted in place under the winner key.
	let ops_b = db_b
		.run_read_tx(|tx| tx_read_missing_oplog_batch(tx, SPACE, &[], 128, 1 << 20))
		.expect("read b ops");
	assert_eq!(ops_b.len(), 1);
	let rewrapped = &ops_b[0];
	assert_eq!(
		rewrapped.origin_id,
		hex_to_fixed::<32>(&origin_b).expect("origin b")
	);
	let hlc = Hlc::new(rewrapped.hlc_ts_ms, rewrapped.hlc_counter);
	let meta_new = OpAadMeta {
		space_id: SPACE,
		space_key_id: key_a.key_id(),
		origin_device_id: &origin_b,
		origin_seq: rewrapped.seq,
		hlc,
	};
	assert!(
		!decrypt_oplog_payload(&key_a, &meta_new, &rewrapped.ciphertext)
			.expect("decrypt with winner key")
			.is_empty()
	);
	let meta_old = OpAadMeta {
		space_id: SPACE,
		space_key_id: key_b.key_id(),
		origin_device_id: &origin_b,
		origin_seq: rewrapped.seq,
		hlc,
	};
	assert!(decrypt_oplog_payload(&key_b, &meta_old, &rewrapped.ciphertext).is_err());

	let heads_a = db_a
		.run_read_tx(|tx| tx_load_oplog_vector(tx, SPACE))
		.expect("heads a");
	let heads_b = db_b
		.run_read_tx(|tx| tx_load_oplog_vector(tx, SPACE))
		.expect("heads b");
	assert_eq!(
		heads_a,
		vec![SyncVectorHead {
			origin_id: hex_to_fixed::<32>(&origin_a).expect("origin a"),
			max_seq: 1
		}]
	);
	assert_eq!(heads_b.len(), 1);
	assert_eq!(
		heads_b[0].origin_id,
		hex_to_fixed::<32>(&origin_b).expect("origin b")
	);
	assert_eq!(heads_b[0].max_seq, 1);

	// B -> A.
	let batch_for_a = db_b
		.run_read_tx(|tx| tx_read_missing_oplog_batch(tx, SPACE, &heads_a, 128, 256 * 1024))
		.expect("batch for a");
	assert_eq!(batch_for_a.len(), 1);
	assert_eq!(
		batch_for_a[0].origin_id,
		hex_to_fixed::<32>(&origin_b).expect("origin b")
	);
	assert_eq!(batch_for_a[0].seq, 1);
	let key_a_bytes = *key_a.as_bytes();
	let outcome_a = db_a
		.run_write_tx(move |tx| {
			let key = SpaceKey::from_bytes(key_a_bytes);
			tx_apply_oplog_batch(tx, SPACE, &key, &batch_for_a, 6_000)
		})
		.expect("apply batch on a");
	assert_applied(&outcome_a, 1);

	// A -> B.
	let batch_for_b = db_a
		.run_read_tx(|tx| tx_read_missing_oplog_batch(tx, SPACE, &heads_b, 128, 256 * 1024))
		.expect("batch for b");
	assert_eq!(batch_for_b.len(), 1);
	assert_eq!(
		batch_for_b[0].origin_id,
		hex_to_fixed::<32>(&origin_a).expect("origin a")
	);
	let outcome_b = db_b
		.run_write_tx(move |tx| {
			let key = SpaceKey::from_bytes(key_a_bytes);
			tx_apply_oplog_batch(tx, SPACE, &key, &batch_for_b, 6_001)
		})
		.expect("apply batch on b");
	assert_applied(&outcome_b, 1);

	// Both devices converge to the same history and the same decrypted oplog.
	let history_a = history_map(&db_a);
	let history_b = history_map(&db_b);
	assert_eq!(history_a, history_b);
	assert_eq!(history_a.len(), 2);
	assert_eq!(history_a.get(&item_a), Some(&Some("alpha".to_owned())));
	assert_eq!(history_a.get(&item_b), Some(&Some("beta".to_owned())));
	let plaintext_a = decrypted_ops(&db_a, &key_a);
	let plaintext_b = decrypted_ops(&db_b, &key_a);
	assert_eq!(plaintext_a, plaintext_b);
	assert_eq!(plaintext_a.len(), 2);
	let final_a = db_a
		.run_read_tx(|tx| tx_load_oplog_vector(tx, SPACE))
		.expect("final heads a");
	let final_b = db_b
		.run_read_tx(|tx| tx_load_oplog_vector(tx, SPACE))
		.expect("final heads b");
	assert_eq!(final_a, final_b);
	assert_eq!(final_a.len(), 2);
}

#[test]
fn oplog_batch_gap_tamper_and_blob_authorization() {
	let key = SpaceKey::from_bytes([7u8; 32]);
	let (_dir_source, source) = open_db(key.key_id());
	let origin = repeat_char('3');
	let item_one = item_id(1);
	let item_two = item_id(2);
	let blob_one = blob_hex(1);
	let blob_two = blob_hex(2);
	ingest_item(
		&source,
		&key,
		&origin,
		&item_one,
		"gamma",
		&blob_one,
		1_700_000_000_000,
	);
	ingest_item(
		&source,
		&key,
		&origin,
		&item_two,
		"delta",
		&blob_two,
		1_700_000_000_001,
	);
	let source_ops = source
		.run_read_tx(|tx| tx_read_missing_oplog_batch(tx, SPACE, &[], 128, 1 << 20))
		.expect("source ops");
	assert_eq!(source_ops.len(), 2);
	assert_eq!(source_ops[0].seq, 1);
	assert_eq!(source_ops[1].seq, 2);

	// Blob authorization: only live, referenced hashes are exposed.
	assert_eq!(
		authorize(&source, &item_one, &blob_one),
		Some("gamma".len() as u64)
	);
	assert_eq!(authorize(&source, &item_one, &blob_hex(99)), None);
	let marked = {
		let blob = blob_two.clone();
		source
			.run_write_tx(move |tx| {
				tx_mark_representation_blob_ready(tx, &blob, 5, 1_700_000_000_200)
			})
			.expect("mark blob ready")
	};
	assert_eq!(marked, vec![(item_two.clone(), 0)]);

	let (_dir_receiver, receiver) = open_db(key.key_id());
	// Missing seq 1: the batch starts at seq 2 -> Gap with nothing applied.
	let gap_batch = vec![source_ops[1].clone()];
	let key_bytes = *key.as_bytes();
	let gap = receiver
		.run_write_tx(move |tx| {
			let key = SpaceKey::from_bytes(key_bytes);
			tx_apply_oplog_batch(tx, SPACE, &key, &gap_batch, 7_000)
		})
		.expect("apply gap batch");
	match gap {
		BatchApplyOutcome::Gap { heads } => assert!(heads.is_empty()),
		other => panic!("expected Gap, got {other:?}"),
	}
	// Tampered ciphertext is rejected before any write.
	let mut tampered = source_ops[0].clone();
	let last = tampered.ciphertext.len() - 1;
	tampered.ciphertext[last] ^= 0x01;
	let tampered_result = receiver
		.run_write_tx(move |tx| {
			let key = SpaceKey::from_bytes(key_bytes);
			tx_apply_oplog_batch(tx, SPACE, &key, &[tampered], 7_001)
		})
		.expect("apply tampered batch");
	match tampered_result {
		BatchApplyOutcome::DecryptFailed { heads } => assert!(heads.is_empty()),
		other => panic!("expected DecryptFailed, got {other:?}"),
	}
	assert!(history_map(&receiver).is_empty());

	// Soft-deleting the item removes its blob authorization.
	let origin_clone = origin.clone();
	let item_clone = item_one.clone();
	let deletion = source
		.run_write_tx(move |tx| {
			let key = SpaceKey::from_bytes(key_bytes);
			tx_delete_item(
				tx,
				SPACE,
				&key,
				&origin_clone,
				Hlc::new(1_700_000_000_100, 0),
				1_700_000_000_100,
				&item_clone,
			)
		})
		.expect("delete item");
	assert!(!deletion.already_deleted);
	assert_eq!(authorize(&source, &item_one, &blob_one), None);
}
