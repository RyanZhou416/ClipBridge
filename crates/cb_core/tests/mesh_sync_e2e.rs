//! Dual-node real `iroh 1.7.0` QUIC end-to-end tests for M1-C.
//!
//! Every test uses `RelayConfig::Disabled` + `mdns_enabled: false` with real
//! loopback `iroh::Endpoint`s and `cb-pair://` tickets, so there is zero
//! internet dependency. The mesh runs on the Core-owned runtime; these tests
//! only drive the public `Core` API and observe delivered events.

use std::collections::HashMap;
use std::fs;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use cb_core::api::{
	generate_recovery_key, BlobOpenKind, ClipboardMeta, Core, CoreAuthMode, CoreConfig, CoreError,
	CoreEvent, CoreEventEnvelope, EventSinkPort, FetchRequest, HistoryItem, HistoryQuery, ItemKind,
	KeyStorePort, LocalRepresentation, LogRecord, LogSinkPort, PairImportState, PairTicket,
	PeerInfo, PeerPolicyPatch, PeerQuery, RepresentationState, TrustState,
};
use cb_core::policy::{NetworkPolicy, PolicyPatch, RelayConfig, TrustPolicy, TrustPolicyMode};
use cb_core::util::hash::bytes_to_hex;

const ACCOUNT_UID: &str = "alice@example.com";
const PASSWORD: &str = "correct horse battery staple";
const OTHER_PASSWORD: &str = "Kp9!mQ2#vX7@";
const WAIT_MS: u64 = 30_000;
const FETCH_WAIT_MS: u64 = 90_000;

// ---------------------------------------------------------------------------
// Test doubles
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MemoryKeyStore {
	keys: Mutex<HashMap<String, Vec<u8>>>,
}

impl KeyStorePort for MemoryKeyStore {
	fn load_device_key(&self, profile_id: &str) -> Result<Option<Vec<u8>>, CoreError> {
		Ok(self
			.keys
			.lock()
			.expect("key store lock")
			.get(profile_id)
			.cloned())
	}

	fn store_device_key(&self, profile_id: &str, key: &[u8]) -> Result<(), CoreError> {
		self.keys
			.lock()
			.expect("key store lock")
			.insert(profile_id.to_owned(), key.to_vec());
		Ok(())
	}

	fn delete_device_key(&self, profile_id: &str) -> Result<(), CoreError> {
		self.keys.lock().expect("key store lock").remove(profile_id);
		Ok(())
	}
}

struct Recorder {
	events: Mutex<Vec<CoreEventEnvelope>>,
	logs: Mutex<Vec<LogRecord>>,
	wake: Condvar,
}

impl Recorder {
	fn new() -> Self {
		Self {
			events: Mutex::new(Vec::new()),
			logs: Mutex::new(Vec::new()),
			wake: Condvar::new(),
		}
	}

	fn wait_event<F>(&self, timeout_ms: u64, predicate: F) -> Option<CoreEventEnvelope>
	where
		F: Fn(&CoreEvent) -> bool,
	{
		let deadline = Instant::now() + Duration::from_millis(timeout_ms);
		let mut guard = self.events.lock().expect("event lock");
		loop {
			if let Some(found) = guard.iter().find(|envelope| predicate(&envelope.event)) {
				return Some(found.clone());
			}
			let now = Instant::now();
			if now >= deadline {
				return None;
			}
			let (next, _) = self
				.wake
				.wait_timeout(guard, deadline - now)
				.expect("event wait");
			guard = next;
		}
	}

	fn terminal_events(&self, fetch_id: &str) -> usize {
		self.events
			.lock()
			.expect("event lock")
			.iter()
			.filter(|envelope| match &envelope.event {
				CoreEvent::RepresentationReady { fetch_id: id, .. } => id == fetch_id,
				CoreEvent::FetchFailed { fetch_id: id, .. } => id == fetch_id,
				_ => false,
			})
			.count()
	}

	fn describe(&self) -> String {
		let events: Vec<String> = self
			.events
			.lock()
			.expect("event lock")
			.iter()
			.map(|envelope| format!("{:?}", envelope.event))
			.collect();
		let logs: Vec<String> = self
			.logs
			.lock()
			.expect("log lock")
			.iter()
			.map(|record| format!("{}: {}", record.module, record.message))
			.collect();
		format!("events={events:?} logs={logs:?}")
	}
}

impl EventSinkPort for Recorder {
	fn on_event(&self, envelope: CoreEventEnvelope) {
		self.events.lock().expect("event lock").push(envelope);
		self.wake.notify_all();
	}
}

impl LogSinkPort for Recorder {
	fn on_log_batch(&self, records: Vec<LogRecord>) {
		self.logs.lock().expect("log lock").extend(records);
		self.wake.notify_all();
	}
}

// ---------------------------------------------------------------------------
// Harness helpers
// ---------------------------------------------------------------------------

fn tokio_runtime() -> tokio::runtime::Runtime {
	tokio::runtime::Builder::new_multi_thread()
		.worker_threads(2)
		.enable_all()
		.build()
		.expect("build test runtime")
}

fn create_node(
	data_root: &std::path::Path,
	profile_id: &str,
	device_name: &str,
	instance_id: u64,
	password: &str,
	keys: &Arc<MemoryKeyStore>,
) -> (Arc<Core>, Arc<Recorder>) {
	let config = CoreConfig {
		instance_id,
		data_root: data_root.to_string_lossy().into_owned(),
		profile_id: profile_id.to_owned(),
		device_name: device_name.to_owned(),
		account_uid: ACCOUNT_UID.to_owned(),
		auth: CoreAuthMode::CreateProfile {
			account_password: password.to_owned(),
			recovery_key: generate_recovery_key(),
		},
	};
	open_node(config, keys)
}

fn unlock_node(
	data_root: &std::path::Path,
	profile_id: &str,
	device_name: &str,
	instance_id: u64,
	password: &str,
	keys: &Arc<MemoryKeyStore>,
) -> (Arc<Core>, Arc<Recorder>) {
	let config = CoreConfig {
		instance_id,
		data_root: data_root.to_string_lossy().into_owned(),
		profile_id: profile_id.to_owned(),
		device_name: device_name.to_owned(),
		account_uid: ACCOUNT_UID.to_owned(),
		auth: CoreAuthMode::Unlock {
			account_password: password.to_owned(),
		},
	};
	open_node(config, keys)
}

fn open_node(config: CoreConfig, keys: &Arc<MemoryKeyStore>) -> (Arc<Core>, Arc<Recorder>) {
	let recorder = Arc::new(Recorder::new());
	let events: Arc<dyn EventSinkPort> = recorder.clone();
	let logs: Arc<dyn LogSinkPort> = recorder.clone();
	let core = Core::new(config, keys.as_ref(), events, logs).expect("create core");
	(core, recorder)
}

fn loopback(runtime: &tokio::runtime::Runtime, core: &Arc<Core>) {
	let patch = PolicyPatch {
		network: Some(NetworkPolicy {
			mdns_enabled: false,
			relay: RelayConfig::Disabled,
		}),
		..PolicyPatch::default()
	};
	let updated = runtime
		.block_on(core.update_policy(patch))
		.expect("switch to loopback-only network");
	assert_eq!(updated.network.relay, RelayConfig::Disabled);
	assert!(!updated.network.mdns_enabled);
	// Let the reconfigured Endpoint finish binding before a ticket is exported.
	std::thread::sleep(Duration::from_millis(500));
}

fn auto_trust(runtime: &tokio::runtime::Runtime, core: &Arc<Core>) {
	let patch = PolicyPatch {
		trust: Some(TrustPolicy {
			policy: TrustPolicyMode::AutoTrustSameAccount,
		}),
		..PolicyPatch::default()
	};
	let updated = runtime
		.block_on(core.update_policy(patch))
		.expect("enable AutoTrustSameAccount");
	assert_eq!(updated.trust.policy, TrustPolicyMode::AutoTrustSameAccount);
}

fn export_ticket(
	runtime: &tokio::runtime::Runtime,
	core: &Arc<Core>,
	recorder: &Recorder,
) -> PairTicket {
	for _ in 0..150 {
		match runtime.block_on(core.export_pair_ticket(None)) {
			Ok(ticket) => return ticket,
			Err(CoreError::NetworkUnavailable) => {
				std::thread::sleep(Duration::from_millis(100));
			}
			Err(error) => panic!(
				"export_pair_ticket failed: {error:?}; {}",
				recorder.describe()
			),
		}
	}
	panic!(
		"export_pair_ticket stayed unavailable; {}",
		recorder.describe()
	);
}

fn wait_pending(recorder: &Recorder, timeout_ms: u64) -> (String, String) {
	let envelope = recorder
		.wait_event(timeout_ms, |event| {
			matches!(event, CoreEvent::PendingPeerApproval { .. })
		})
		.unwrap_or_else(|| {
			panic!(
				"no PendingPeerApproval within {timeout_ms} ms; {}",
				recorder.describe()
			)
		});
	match envelope.event {
		CoreEvent::PendingPeerApproval {
			endpoint_id, sas, ..
		} => (endpoint_id, sas),
		other => panic!("unexpected event: {other:?}"),
	}
}

fn peer(
	runtime: &tokio::runtime::Runtime,
	core: &Arc<Core>,
	endpoint_id: &str,
) -> Option<PeerInfo> {
	let page = runtime
		.block_on(core.list_peers(PeerQuery {
			include_revoked: true,
			..PeerQuery::default()
		}))
		.expect("list peers");
	page.peers
		.into_iter()
		.find(|candidate| candidate.endpoint_id == endpoint_id)
}

fn wait_peer_state(
	runtime: &tokio::runtime::Runtime,
	core: &Arc<Core>,
	recorder: &Recorder,
	endpoint_id: &str,
	state: TrustState,
	timeout_ms: u64,
) -> PeerInfo {
	let deadline = Instant::now() + Duration::from_millis(timeout_ms);
	loop {
		let reached =
			peer(runtime, core, endpoint_id).filter(|candidate| candidate.trust_state == state);
		if let Some(candidate) = reached {
			return candidate;
		}
		if Instant::now() >= deadline {
			panic!(
				"peer {endpoint_id} never reached {state:?}; {}",
				recorder.describe()
			);
		}
		std::thread::sleep(Duration::from_millis(100));
	}
}

fn payload_text(bytes: usize) -> String {
	let mut text = String::with_capacity(bytes + 32);
	let mut block = 0u32;
	while text.len() < bytes {
		text.push_str(&format!("clipbridge-e2e-block-{block:04}-payload-"));
		block = block.wrapping_add(1);
	}
	text.truncate(bytes);
	text
}

fn ingest_text(
	runtime: &tokio::runtime::Runtime,
	core: &Arc<Core>,
	text: &str,
) -> (String, [u8; 32], u64) {
	let payload = text.as_bytes();
	let receipt = core.ingest_bytes(payload).expect("ingest bytes");
	let meta = ClipboardMeta {
		kind: ItemKind::Text,
		representations: vec![LocalRepresentation {
			rep_index: 0,
			mime: "text/plain".to_owned(),
			rel_name: None,
			blake3_hex: bytes_to_hex(&receipt.blake3),
			size_bytes: payload.len() as u64,
			ingest_lease_id: receipt.lease_id,
		}],
		preview_text: Some("clipbridge mesh e2e".to_owned()),
		search_text: Some("clipbridge mesh e2e".to_owned()),
		acknowledge_over_soft: false,
	};
	let outcome = runtime
		.block_on(core.ingest_clipboard_meta(meta))
		.expect("ingest clipboard meta");
	(outcome.item_id, receipt.blake3, payload.len() as u64)
}

fn history_items(runtime: &tokio::runtime::Runtime, core: &Arc<Core>) -> Vec<HistoryItem> {
	runtime
		.block_on(core.list_history(HistoryQuery::default()))
		.expect("list history")
		.items
}

fn wait_item_added(recorder: &Recorder, item_id: &str, timeout_ms: u64) -> CoreEvent {
	recorder
		.wait_event(
			timeout_ms,
			|event| matches!(event, CoreEvent::ItemAdded { item } if item.item_id == item_id),
		)
		.unwrap_or_else(|| {
			panic!(
				"no ItemAdded for {item_id} within {timeout_ms} ms; {}",
				recorder.describe()
			)
		})
		.event
}

fn wait_terminal_fetch(recorder: &Recorder, fetch_id: &str, timeout_ms: u64) -> CoreEvent {
	recorder
		.wait_event(timeout_ms, |event| match event {
			CoreEvent::RepresentationReady { fetch_id: id, .. }
			| CoreEvent::FetchFailed { fetch_id: id, .. } => id == fetch_id,
			_ => false,
		})
		.unwrap_or_else(|| {
			panic!(
				"no terminal fetch event for {fetch_id}; {}",
				recorder.describe()
			)
		})
		.event
}

// ---------------------------------------------------------------------------
// Scenario 1: pairing, SAS approval, SpaceKey convergence, Lazy Fetch
// ---------------------------------------------------------------------------

#[test]
fn pair_ticket_sas_approval_space_convergence_and_lazy_fetch() {
	let runtime = tokio_runtime();
	let root = tempfile::tempdir().expect("create data root");
	let keys = Arc::new(MemoryKeyStore::default());
	let (node_a, rec_a) = create_node(root.path(), "node-a", "Node A", 1, PASSWORD, &keys);
	loopback(&runtime, &node_a);
	let (node_b, rec_b) = create_node(root.path(), "node-b", "Node B", 2, PASSWORD, &keys);
	loopback(&runtime, &node_b);
	let endpoint_a = node_a.endpoint_id().to_owned();
	let endpoint_b = node_b.endpoint_id().to_owned();
	assert_ne!(endpoint_a, endpoint_b);

	// A writes a 40 KiB item offline: three 16 KiB bao-tree verification groups.
	let payload = payload_text(40 * 1024);
	let (item_id, blake3, size_bytes) = ingest_text(&runtime, &node_a, &payload);
	assert_eq!(size_bytes, 40 * 1024);
	assert_eq!(history_items(&runtime, &node_a).len(), 1);

	// Pair through a real cb-pair:// ticket and loopback QUIC.
	let ticket = export_ticket(&runtime, &node_a, &rec_a);
	assert_eq!(ticket.endpoint_id, endpoint_a);
	let outcome = runtime
		.block_on(node_b.import_pair_ticket(ticket.uri))
		.expect("import ticket");
	assert_eq!(outcome.endpoint_id, endpoint_a);
	assert_eq!(outcome.state, PairImportState::Dialing);

	let (pending_on_a, sas_a) = wait_pending(&rec_a, WAIT_MS);
	let (pending_on_b, sas_b) = wait_pending(&rec_b, WAIT_MS);
	assert_eq!(pending_on_a, endpoint_b);
	assert_eq!(pending_on_b, endpoint_a);
	assert_eq!(sas_a, sas_b, "both ends must derive the same SAS");
	assert_eq!(sas_a.len(), 6);
	assert!(sas_a.chars().all(|c| c.is_ascii_digit()));

	// Nothing is exchanged while the peer is only PendingTrust.
	assert!(history_items(&runtime, &node_b).is_empty());
	let pending_peer = wait_peer_state(
		&runtime,
		&node_b,
		&rec_b,
		&endpoint_a,
		TrustState::PendingTrust,
		5_000,
	);
	assert_eq!(pending_peer.pending_sas.as_deref(), Some(sas_b.as_str()));

	// A mismatched SAS is rejected and does not trust the peer.
	let wrong_sas = if sas_b == "000000" {
		"000001"
	} else {
		"000000"
	};
	let error = runtime
		.block_on(node_b.approve_peer(endpoint_a.clone(), wrong_sas.to_owned()))
		.expect_err("wrong SAS must be rejected");
	assert!(
		matches!(&error, CoreError::SasMismatch),
		"unexpected: {error:?}"
	);
	assert_eq!(
		peer(&runtime, &node_b, &endpoint_a)
			.expect("pending row")
			.trust_state,
		TrustState::PendingTrust
	);

	// Both sides approve with the matching SAS.
	let approved_b = runtime
		.block_on(node_b.approve_peer(endpoint_a.clone(), sas_b))
		.expect("B approves A");
	assert_eq!(approved_b.trust_state, TrustState::Trusted);
	let approved_a = runtime
		.block_on(node_a.approve_peer(endpoint_b.clone(), sas_a))
		.expect("A approves B");
	assert_eq!(approved_a.trust_state, TrustState::Trusted);

	// SpaceKey convergence + OpLog sync deliver the item metadata to B.
	let added = wait_item_added(&rec_b, &item_id, WAIT_MS);
	match added {
		CoreEvent::ItemAdded { item } => assert_eq!(item.total_bytes, size_bytes),
		other => panic!("unexpected event: {other:?}"),
	}
	let history_b = history_items(&runtime, &node_b);
	assert_eq!(history_b.len(), 1);
	let remote_item = &history_b[0];
	assert_eq!(remote_item.item_id, item_id);
	assert_eq!(remote_item.origin_device_id, endpoint_a);
	assert_eq!(remote_item.representations.len(), 1);
	assert_eq!(
		remote_item.representations[0].blake3_hex,
		bytes_to_hex(&blake3)
	);
	assert_eq!(
		remote_item.representations[0].state,
		RepresentationState::Missing
	);

	// Both nodes agree on the converged SpaceKey.
	let spaces_a = runtime.block_on(node_a.list_spaces()).expect("A spaces");
	let spaces_b = runtime.block_on(node_b.list_spaces()).expect("B spaces");
	assert_eq!(spaces_a.len(), 1);
	assert_eq!(spaces_b.len(), 1);
	assert_eq!(spaces_a[0].space_key_id_hex, spaces_b[0].space_key_id_hex);

	// B runs the real cb/blob/1 Lazy Fetch for the 40 KiB representation.
	let handle = runtime
		.block_on(node_b.ensure_representation_ready(FetchRequest {
			item_id: item_id.clone(),
			rep_index: 0,
		}))
		.expect("ensure representation");
	assert!(!handle.already_ready);
	assert_eq!(handle.blake3_hex, bytes_to_hex(&blake3));
	assert_eq!(handle.size_bytes, size_bytes);
	let terminal = wait_terminal_fetch(&rec_b, &handle.fetch_id, FETCH_WAIT_MS);
	match terminal {
		CoreEvent::RepresentationReady {
			item_id: ready_item,
			rep_index,
			size_bytes: ready_size,
			durable,
			..
		} => {
			assert_eq!(ready_item, item_id);
			assert_eq!(rep_index, 0);
			assert_eq!(ready_size, size_bytes);
			assert!(durable);
		}
		CoreEvent::FetchFailed {
			reason, message, ..
		} => {
			panic!("lazy fetch failed: {reason:?} {message:?}")
		}
		other => panic!("unexpected terminal event: {other:?}"),
	}
	std::thread::sleep(Duration::from_millis(500));
	assert_eq!(
		rec_b.terminal_events(&handle.fetch_id),
		1,
		"exactly one terminal event per fetch_id"
	);

	// The fetched blob is byte-identical to node A's payload.
	let lease = node_b
		.open_blob_path(blake3, BlobOpenKind::Default)
		.expect("open fetched blob");
	let (blob_path, blob_size) = node_b.read_lease_path(lease.lease_id).expect("lease path");
	assert_eq!(blob_size, size_bytes);
	let bytes = fs::read(&blob_path).expect("read fetched blob");
	assert_eq!(bytes.len(), 40 * 1024);
	assert_eq!(bytes.as_slice(), payload.as_bytes());
	assert!(node_b.release_lease(lease.lease_id));
	let history_after = history_items(&runtime, &node_b);
	assert_eq!(
		history_after[0].representations[0].state,
		RepresentationState::Ready
	);

	let _ = node_a.shutdown();
	let _ = node_b.shutdown();
}

// ---------------------------------------------------------------------------
// Scenario 2: a consumed pair ticket cannot be replayed
// ---------------------------------------------------------------------------

#[test]
fn pair_ticket_single_use_replay_rejected() {
	let runtime = tokio_runtime();
	let root = tempfile::tempdir().expect("create data root");
	let keys = Arc::new(MemoryKeyStore::default());
	let (node_a, rec_a) = create_node(root.path(), "node-a", "Node A", 1, PASSWORD, &keys);
	loopback(&runtime, &node_a);
	let (node_b, rec_b) = create_node(root.path(), "node-b", "Node B", 2, PASSWORD, &keys);
	loopback(&runtime, &node_b);
	let (node_c, rec_c) = create_node(root.path(), "node-c", "Node C", 3, PASSWORD, &keys);
	loopback(&runtime, &node_c);
	let endpoint_a = node_a.endpoint_id().to_owned();
	let endpoint_b = node_b.endpoint_id().to_owned();
	let endpoint_c = node_c.endpoint_id().to_owned();

	let ticket = export_ticket(&runtime, &node_a, &rec_a);
	let uri = ticket.uri.clone();
	let first = runtime
		.block_on(node_b.import_pair_ticket(uri.clone()))
		.expect("first import");
	assert_eq!(first.endpoint_id, endpoint_a);
	assert_eq!(first.state, PairImportState::Dialing);

	let (_, sas_a) = wait_pending(&rec_a, WAIT_MS);
	let (_, sas_b) = wait_pending(&rec_b, WAIT_MS);
	assert_eq!(sas_a, sas_b);
	runtime
		.block_on(node_b.approve_peer(endpoint_a.clone(), sas_b))
		.expect("B approves A");
	runtime
		.block_on(node_a.approve_peer(endpoint_b.clone(), sas_a))
		.expect("A approves B");
	wait_peer_state(
		&runtime,
		&node_a,
		&rec_a,
		&endpoint_b,
		TrustState::Trusted,
		WAIT_MS,
	);
	wait_peer_state(
		&runtime,
		&node_b,
		&rec_b,
		&endpoint_a,
		TrustState::Trusted,
		WAIT_MS,
	);

	// Re-importing on the already-trusted device is a no-op by state.
	let again = runtime
		.block_on(node_b.import_pair_ticket(uri.clone()))
		.expect("re-import");
	assert_eq!(again.endpoint_id, endpoint_a);
	assert_eq!(again.state, PairImportState::AlreadyTrusted);

	// The consumed ticket fails for a third device: no pending handshake, no row.
	let replay = runtime
		.block_on(node_c.import_pair_ticket(uri))
		.expect("replay import");
	assert_eq!(replay.endpoint_id, endpoint_a);
	assert_eq!(replay.state, PairImportState::Dialing);
	let replayed_pending = rec_c.wait_event(8_000, |event| {
		matches!(event, CoreEvent::PendingPeerApproval { .. })
	});
	assert!(
		replayed_pending.is_none(),
		"a consumed ticket must not produce a pending handshake; {}",
		rec_c.describe()
	);
	assert!(
		peer(&runtime, &node_c, &endpoint_a).is_none(),
		"replay must not create a peer row on the dialing device"
	);
	assert!(
		peer(&runtime, &node_a, &endpoint_c).is_none(),
		"replay must not create a peer row on the issuer"
	);
	assert_eq!(
		peer(&runtime, &node_a, &endpoint_b)
			.expect("original peer")
			.trust_state,
		TrustState::Trusted
	);

	let _ = node_a.shutdown();
	let _ = node_b.shutdown();
	let _ = node_c.shutdown();
}

// ---------------------------------------------------------------------------
// Scenario 3: wrong account password fails OPAQUE closed
// ---------------------------------------------------------------------------

#[test]
fn wrong_password_fails_opaque_closed() {
	let runtime = tokio_runtime();
	let root = tempfile::tempdir().expect("create data root");
	let keys = Arc::new(MemoryKeyStore::default());
	let (node_a, rec_a) = create_node(root.path(), "node-a", "Node A", 1, PASSWORD, &keys);
	loopback(&runtime, &node_a);
	let (node_b, rec_b) = create_node(root.path(), "node-b", "Node B", 2, OTHER_PASSWORD, &keys);
	loopback(&runtime, &node_b);
	let endpoint_a = node_a.endpoint_id().to_owned();
	let endpoint_b = node_b.endpoint_id().to_owned();

	let ticket = export_ticket(&runtime, &node_a, &rec_a);
	let outcome = runtime
		.block_on(node_b.import_pair_ticket(ticket.uri))
		.expect("import ticket");
	assert_eq!(outcome.endpoint_id, endpoint_a);
	assert_eq!(outcome.state, PairImportState::Dialing);

	// Give the dialing node a fair chance to complete a handshake that must fail.
	std::thread::sleep(Duration::from_secs(8));
	assert!(
		rec_a
			.wait_event(0, |event| matches!(
				event,
				CoreEvent::PendingPeerApproval { .. }
			))
			.is_none(),
		"issuer must not emit PendingPeerApproval on OPAQUE failure; {}",
		rec_a.describe()
	);
	assert!(
		rec_b
			.wait_event(0, |event| matches!(
				event,
				CoreEvent::PendingPeerApproval { .. }
			))
			.is_none(),
		"dialer must not emit PendingPeerApproval on OPAQUE failure; {}",
		rec_b.describe()
	);
	assert!(peer(&runtime, &node_a, &endpoint_b).is_none());
	assert!(peer(&runtime, &node_b, &endpoint_a).is_none());

	// Both nodes keep working locally.
	let (item_id, _, _) = ingest_text(&runtime, &node_a, "local item after failed pairing");
	let history_a = history_items(&runtime, &node_a);
	assert_eq!(history_a.len(), 1);
	assert_eq!(history_a[0].item_id, item_id);
	assert!(history_items(&runtime, &node_b).is_empty());

	let _ = node_a.shutdown();
	let _ = node_b.shutdown();
}

// ---------------------------------------------------------------------------
// Scenario 4: AutoTrustSameAccount, revoke, and no auto-recovery after restart
// ---------------------------------------------------------------------------

#[test]
fn auto_trust_same_account_and_revoke_stops_sync() {
	let runtime = tokio_runtime();
	let root = tempfile::tempdir().expect("create data root");
	let keys = Arc::new(MemoryKeyStore::default());
	let (node_a, rec_a) = create_node(root.path(), "node-a", "Node A", 1, PASSWORD, &keys);
	loopback(&runtime, &node_a);
	auto_trust(&runtime, &node_a);
	let (node_b, rec_b) = create_node(root.path(), "node-b", "Node B", 2, PASSWORD, &keys);
	loopback(&runtime, &node_b);
	auto_trust(&runtime, &node_b);
	let endpoint_a = node_a.endpoint_id().to_owned();
	let endpoint_b = node_b.endpoint_id().to_owned();

	let (item_one, _, _) = ingest_text(&runtime, &node_a, "first synced item");
	let ticket = export_ticket(&runtime, &node_a, &rec_a);
	let outcome = runtime
		.block_on(node_b.import_pair_ticket(ticket.uri))
		.expect("import ticket");
	assert_eq!(outcome.endpoint_id, endpoint_a);

	// AutoTrustSameAccount promotes both ends to Trusted without SAS approval.
	wait_peer_state(
		&runtime,
		&node_a,
		&rec_a,
		&endpoint_b,
		TrustState::Trusted,
		WAIT_MS,
	);
	wait_peer_state(
		&runtime,
		&node_b,
		&rec_b,
		&endpoint_a,
		TrustState::Trusted,
		WAIT_MS,
	);
	assert!(rec_a
		.wait_event(0, |event| matches!(
			event,
			CoreEvent::PendingPeerApproval { .. }
		))
		.is_none());
	assert!(rec_b
		.wait_event(0, |event| matches!(
			event,
			CoreEvent::PendingPeerApproval { .. }
		))
		.is_none());
	let _ = wait_item_added(&rec_b, &item_one, WAIT_MS);

	// Revoke on A: the session closes, the peer goes offline, and the row stays.
	let revoked = runtime
		.block_on(node_a.revoke_peer(endpoint_b.clone()))
		.expect("revoke peer");
	assert_eq!(revoked.trust_state, TrustState::Revoked);
	let offline = rec_a.wait_event(10_000, |event| {
		matches!(
			event,
			CoreEvent::PeerPresenceChanged {
				endpoint_id,
				online: false,
				..
			} if endpoint_id == &endpoint_b
		)
	});
	assert!(
		offline.is_some(),
		"revoke must take the peer offline; {}",
		rec_a.describe()
	);
	assert!(
		!peer(&runtime, &node_a, &endpoint_b)
			.expect("revoked row")
			.online
	);

	// New items no longer reach the revoked peer.
	let (item_two, _, _) = ingest_text(&runtime, &node_a, "second item after revoke");
	std::thread::sleep(Duration::from_millis(2_000));
	let history_b = history_items(&runtime, &node_b);
	assert_eq!(history_b.len(), 1);
	assert_eq!(history_b[0].item_id, item_one);
	assert!(history_b.iter().all(|item| item.item_id != item_two));

	// Restart A: the Revoked row survives reload and stays out of the default list.
	let _ = node_a.shutdown();
	let (restarted_a, rec_a2) = unlock_node(root.path(), "node-a", "Node A", 4, PASSWORD, &keys);
	let revoked_after = wait_peer_state(
		&runtime,
		&restarted_a,
		&rec_a2,
		&endpoint_b,
		TrustState::Revoked,
		10_000,
	);
	assert_eq!(revoked_after.trust_state, TrustState::Revoked);
	let default_page = runtime
		.block_on(restarted_a.list_peers(PeerQuery::default()))
		.expect("default peer page");
	assert!(default_page
		.peers
		.iter()
		.all(|candidate| candidate.endpoint_id != endpoint_b));

	// Even an explicit re-pairing ticket does not auto-recover the Revoked row.
	let b_ticket = export_ticket(&runtime, &node_b, &rec_b);
	let re_pairing = runtime
		.block_on(restarted_a.import_pair_ticket(b_ticket.uri))
		.expect("import re-pairing ticket");
	assert_eq!(re_pairing.endpoint_id, endpoint_b);
	assert_eq!(re_pairing.state, PairImportState::RePairingRevoked);
	let (pending_endpoint, _) = wait_pending(&rec_a2, WAIT_MS);
	assert_eq!(pending_endpoint, endpoint_b);
	let still_revoked = peer(&runtime, &restarted_a, &endpoint_b).expect("revoked row");
	assert_eq!(still_revoked.trust_state, TrustState::Revoked);
	assert!(still_revoked.pending_sas.is_some());
	assert!(
		rec_a2
			.wait_event(0, |event| match event {
				CoreEvent::PeerUpdated { peer } => {
					peer.endpoint_id == endpoint_b && peer.trust_state == TrustState::Trusted
				}
				_ => false,
			})
			.is_none(),
		"AutoTrustSameAccount must never promote a Revoked peer; {}",
		rec_a2.describe()
	);

	let _ = restarted_a.shutdown();
	let _ = node_b.shutdown();
}

// ---------------------------------------------------------------------------
// Scenario 5: share_to / accept_from hard gates
// ---------------------------------------------------------------------------

#[test]
fn share_to_and_accept_from_gates_enforced() {
	let runtime = tokio_runtime();
	let root = tempfile::tempdir().expect("create data root");
	let keys = Arc::new(MemoryKeyStore::default());
	let (node_a, rec_a) = create_node(root.path(), "node-a", "Node A", 1, PASSWORD, &keys);
	loopback(&runtime, &node_a);
	auto_trust(&runtime, &node_a);
	let (node_b, rec_b) = create_node(root.path(), "node-b", "Node B", 2, PASSWORD, &keys);
	loopback(&runtime, &node_b);
	auto_trust(&runtime, &node_b);
	let endpoint_a = node_a.endpoint_id().to_owned();
	let endpoint_b = node_b.endpoint_id().to_owned();

	let payload = payload_text(32 * 1024);
	let (item_one, blob_one, _) = ingest_text(&runtime, &node_a, &payload);
	let ticket = export_ticket(&runtime, &node_a, &rec_a);
	runtime
		.block_on(node_b.import_pair_ticket(ticket.uri))
		.expect("import ticket");
	wait_peer_state(
		&runtime,
		&node_a,
		&rec_a,
		&endpoint_b,
		TrustState::Trusted,
		WAIT_MS,
	);
	wait_peer_state(
		&runtime,
		&node_b,
		&rec_b,
		&endpoint_a,
		TrustState::Trusted,
		WAIT_MS,
	);
	let _ = wait_item_added(&rec_b, &item_one, WAIT_MS);
	let history_b = history_items(&runtime, &node_b);
	assert_eq!(history_b.len(), 1);
	assert_eq!(
		history_b[0].representations[0].state,
		RepresentationState::Missing
	);

	// Close A's send direction for B: B may no longer pull the missing Blob.
	let patched = runtime
		.block_on(node_a.set_peer_policy(
			endpoint_b.clone(),
			PeerPolicyPatch {
				share_to: Some(false),
				accept_from: None,
			},
		))
		.expect("disable share_to");
	assert!(!patched.share_to);
	assert!(patched.accept_from);
	let handle = runtime
		.block_on(node_b.ensure_representation_ready(FetchRequest {
			item_id: item_one.clone(),
			rep_index: 0,
		}))
		.expect("ensure representation");
	assert!(!handle.already_ready);
	let terminal = wait_terminal_fetch(&rec_b, &handle.fetch_id, FETCH_WAIT_MS);
	assert!(
		matches!(&terminal, CoreEvent::FetchFailed { .. }),
		"share_to=false must deny the cb/blob/1 fetch, got {terminal:?}"
	);
	assert!(
		node_b
			.open_blob_path(blob_one, BlobOpenKind::Default)
			.is_err(),
		"a denied fetch must not materialize a Blob"
	);

	// New local items are not pushed while share_to is closed.
	let (item_two, _, _) = ingest_text(&runtime, &node_a, "second item while share_to is off");
	std::thread::sleep(Duration::from_millis(2_000));
	let history_b = history_items(&runtime, &node_b);
	assert_eq!(history_b.len(), 1);
	assert_eq!(history_b[0].item_id, item_one);
	assert!(history_b.iter().all(|item| item.item_id != item_two));

	// Close B's receive direction, reopen A's send direction: still nothing flows.
	let closed_b = runtime
		.block_on(node_b.set_peer_policy(
			endpoint_a.clone(),
			PeerPolicyPatch {
				share_to: None,
				accept_from: Some(false),
			},
		))
		.expect("disable accept_from");
	assert!(!closed_b.accept_from);
	let reopened_a = runtime
		.block_on(node_a.set_peer_policy(
			endpoint_b.clone(),
			PeerPolicyPatch {
				share_to: Some(true),
				accept_from: None,
			},
		))
		.expect("re-enable share_to");
	assert!(reopened_a.share_to);
	let (item_three, _, _) = ingest_text(&runtime, &node_a, "third item while accept_from is off");
	std::thread::sleep(Duration::from_millis(2_000));
	let history_b = history_items(&runtime, &node_b);
	assert_eq!(history_b.len(), 1);
	assert_eq!(history_b[0].item_id, item_one);
	assert!(history_b.iter().all(|item| item.item_id != item_two));
	assert!(history_b.iter().all(|item| item.item_id != item_three));

	// The receiver gate also stops B from initiating a fetch locally.
	let handle = runtime
		.block_on(node_b.ensure_representation_ready(FetchRequest {
			item_id: item_one.clone(),
			rep_index: 0,
		}))
		.expect("ensure representation");
	assert!(!handle.already_ready);
	let terminal = wait_terminal_fetch(&rec_b, &handle.fetch_id, FETCH_WAIT_MS);
	assert!(
		matches!(&terminal, CoreEvent::FetchFailed { .. }),
		"accept_from=false must stop the fetch, got {terminal:?}"
	);

	let _ = node_a.shutdown();
	let _ = node_b.shutdown();
}
