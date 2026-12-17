//! Dual-node real `iroh` QUIC end-to-end integration tests for M1-D.
//!
//! Every test runs with `RelayConfig::Disabled` + `mdns_enabled: false` over
//! real loopback QUIC, covering:
//! 1. Directed multi-file transfer (`ManualApprove`, 42 KiB across 3 `bao-tree`
//!    groups + 0-byte file, byte-for-byte verification).
//! 2. `Reject`, `Pause`/`Resume`, and non-blocking `HostSignal` (`SystemSleep`/
//!    `SystemWake` must not wake user-paused tasks).
//! 3. Encrypted data backup export, wrong-passphrase pre-shutdown rejection,
//!    restore swap + clean shutdown + `Unlock` reopen.
//! 4. Encrypted `CBID` identity bundle export/import preserving `endpoint_id`
//!    and clipboard history across a fresh Profile.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use cb_core::api::{
	generate_recovery_key, BlobOpenKind, ClipboardMeta, Core, CoreAuthMode, CoreConfig, CoreError,
	CoreEvent, CoreEventEnvelope, CorePhase, CreateTransferTaskRequest, EventSinkPort,
	ExportBackupRequest, ExportIdentityRequest, HistoryItem, HistoryQuery, HostSignal,
	ImportIdentityRequest, ItemKind, KeyStorePort, LocalRepresentation, LogRecord, LogSinkPort,
	PairTicket, PeerInfo, PeerQuery, RestoreBackupRequest, TaskErrorCode, TransferControlAction,
	TransferDirection, TransferSource, TransferTask, TransferTaskQuery, TransferTaskState,
	TrustState,
};
use cb_core::policy::{
	NetworkPolicy, PolicyPatch, RelayConfig, TransferAcceptPolicy, TrustPolicy, TrustPolicyMode,
};
use cb_core::util::hash::bytes_to_hex;

const ACCOUNT_UID: &str = "alice@example.com";
const PASSWORD: &str = "correct horse battery staple";
const BACKUP_PASS: &str = "backup-passphrase-2026!";
const BUNDLE_PASS: &str = "Xk9!mQ2#vL7@pR4&";
const WAIT_MS: u64 = 30_000;
const TRANSFER_WAIT_MS: u64 = 90_000;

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
	data_root: &Path,
	profile_id: &str,
	device_name: &str,
	instance_id: u64,
	keys: &Arc<MemoryKeyStore>,
) -> (Arc<Core>, Arc<Recorder>) {
	let config = CoreConfig {
		instance_id,
		data_root: data_root.to_string_lossy().into_owned(),
		profile_id: profile_id.to_owned(),
		device_name: device_name.to_owned(),
		account_uid: ACCOUNT_UID.to_owned(),
		auth: CoreAuthMode::CreateProfile {
			account_password: PASSWORD.to_owned(),
			recovery_key: generate_recovery_key(),
		},
	};
	open_node(config, keys)
}

fn unlock_node(
	data_root: &Path,
	profile_id: &str,
	device_name: &str,
	instance_id: u64,
	keys: &Arc<MemoryKeyStore>,
) -> (Arc<Core>, Arc<Recorder>) {
	let config = CoreConfig {
		instance_id,
		data_root: data_root.to_string_lossy().into_owned(),
		profile_id: profile_id.to_owned(),
		device_name: device_name.to_owned(),
		account_uid: ACCOUNT_UID.to_owned(),
		auth: CoreAuthMode::Unlock {
			account_password: PASSWORD.to_owned(),
		},
	};
	open_node(config, keys)
}

fn open_node(config: CoreConfig, keys: &Arc<MemoryKeyStore>) -> (Arc<Core>, Arc<Recorder>) {
	let recorder = Arc::new(Recorder::new());
	let events: Arc<dyn EventSinkPort> = recorder.clone();
	let logs: Arc<dyn LogSinkPort> = recorder.clone();
	let core = Core::new(config, keys.clone(), events, logs).expect("create core");
	(core, recorder)
}

fn configure_loopback(runtime: &tokio::runtime::Runtime, core: &Arc<Core>) {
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
	std::thread::sleep(Duration::from_millis(500));
}

fn enable_auto_trust(runtime: &tokio::runtime::Runtime, core: &Arc<Core>) {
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

fn configure_receiver_policy(
	runtime: &tokio::runtime::Runtime,
	core: &Arc<Core>,
	download_dir: &Path,
	accept_policy: TransferAcceptPolicy,
) {
	let mut transfer = core.get_policy().expect("get policy").transfer;
	transfer.download_dir = download_dir.to_string_lossy().into_owned();
	transfer.accept_policy = accept_policy;
	let updated = runtime
		.block_on(core.update_policy(PolicyPatch {
			transfer: Some(transfer),
			..PolicyPatch::default()
		}))
		.expect("update transfer policy");
	assert_eq!(updated.transfer.accept_policy, accept_policy);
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

fn wait_trusted_online(
	runtime: &tokio::runtime::Runtime,
	core: &Arc<Core>,
	recorder: &Recorder,
	endpoint_id: &str,
	timeout_ms: u64,
) {
	let deadline = Instant::now() + Duration::from_millis(timeout_ms);
	loop {
		if let Some(p) = peer(runtime, core, endpoint_id) {
			if p.trust_state == TrustState::Trusted && p.online {
				return;
			}
		}
		if Instant::now() >= deadline {
			panic!(
				"peer {endpoint_id} never reached Trusted+online; {}",
				recorder.describe()
			);
		}
		std::thread::sleep(Duration::from_millis(100));
	}
}

fn pair_two_nodes(
	runtime: &tokio::runtime::Runtime,
	node_a: &Arc<Core>,
	rec_a: &Recorder,
	node_b: &Arc<Core>,
	rec_b: &Recorder,
) {
	enable_auto_trust(runtime, node_a);
	enable_auto_trust(runtime, node_b);
	let endpoint_a = node_a.endpoint_id().to_owned();
	let endpoint_b = node_b.endpoint_id().to_owned();
	let ticket = export_ticket(runtime, node_a, rec_a);
	runtime
		.block_on(node_b.import_pair_ticket(ticket.uri))
		.expect("import pair ticket");
	wait_trusted_online(runtime, node_a, rec_a, &endpoint_b, WAIT_MS);
	wait_trusted_online(runtime, node_b, rec_b, &endpoint_a, WAIT_MS);
}

fn find_task(
	runtime: &tokio::runtime::Runtime,
	core: &Arc<Core>,
	task_id: &str,
) -> Option<TransferTask> {
	runtime
		.block_on(core.list_transfer_tasks(TransferTaskQuery::default()))
		.expect("list transfer tasks")
		.tasks
		.into_iter()
		.find(|t| t.task_id == task_id)
}

fn wait_task_state(
	runtime: &tokio::runtime::Runtime,
	core: &Arc<Core>,
	recorder: &Recorder,
	task_id: &str,
	expected: TransferTaskState,
	timeout_ms: u64,
) -> TransferTask {
	let deadline = Instant::now() + Duration::from_millis(timeout_ms);
	loop {
		if let Some(task) = find_task(runtime, core, task_id) {
			if task.state == expected {
				return task;
			}
		}
		if Instant::now() >= deadline {
			let current = find_task(runtime, core, task_id);
			panic!(
				"task {task_id} never reached {expected:?}; current={current:?}; {}",
				recorder.describe()
			);
		}
		std::thread::sleep(Duration::from_millis(100));
	}
}

fn wait_awaiting_accept(recorder: &Recorder, task_id: &str, timeout_ms: u64) {
	let found = recorder.wait_event(timeout_ms, |event| {
		matches!(
			event,
			CoreEvent::TaskUpdated {
				task_id: id,
				state: TransferTaskState::Queued,
				reason,
				..
			} if id == task_id && reason.as_deref() == Some("awaiting_accept")
		)
	});
	assert!(
		found.is_some(),
		"receiver never saw awaiting_accept for {task_id}; {}",
		recorder.describe()
	);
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
		preview_text: Some(text.to_owned()),
		search_text: Some(text.to_owned()),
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

fn pattern_bytes(len: usize) -> Vec<u8> {
	(0..len)
		.map(|i| ((i.wrapping_mul(31).wrapping_add(17)) & 0xff) as u8)
		.collect()
}

// ---------------------------------------------------------------------------
// Scenario 1: Directed multi-file transfer (ManualApprove + 42 KiB + 0-byte)
// ---------------------------------------------------------------------------

#[test]
fn two_node_directed_file_transfer_manual_approve_and_zero_byte_file() {
	let runtime = tokio_runtime();
	let root = tempfile::tempdir().expect("create data root");
	let source_dir = tempfile::tempdir().expect("create source dir");
	let download_dir = tempfile::tempdir().expect("create download dir");
	let keys = Arc::new(MemoryKeyStore::default());

	let (node_a, rec_a) = create_node(root.path(), "tx-a", "Node A", 1, &keys);
	configure_loopback(&runtime, &node_a);
	let (node_b, rec_b) = create_node(root.path(), "tx-b", "Node B", 2, &keys);
	configure_loopback(&runtime, &node_b);
	configure_receiver_policy(
		&runtime,
		&node_b,
		download_dir.path(),
		TransferAcceptPolicy::ManualApprove,
	);
	pair_two_nodes(&runtime, &node_a, &rec_a, &node_b, &rec_b);

	// 42 KiB crosses three 16 KiB bao-tree groups, plus a 0-byte edge-case file.
	let payload = pattern_bytes(42 * 1024);
	let file_big = source_dir.path().join("payload.bin");
	let file_empty = source_dir.path().join("empty.txt");
	fs::write(&file_big, &payload).expect("write payload.bin");
	fs::write(&file_empty, b"").expect("write empty.txt");

	let req = CreateTransferTaskRequest {
		endpoint_id: node_b.endpoint_id().to_owned(),
		sources: vec![
			TransferSource {
				path: file_big.to_string_lossy().into_owned(),
				rel_name: Some("payload.bin".to_owned()),
			},
			TransferSource {
				path: file_empty.to_string_lossy().into_owned(),
				rel_name: Some("empty.txt".to_owned()),
			},
		],
	};
	let task_id = runtime
		.block_on(node_a.create_transfer_task(req))
		.expect("create transfer task");

	wait_awaiting_accept(&rec_b, &task_id, WAIT_MS);
	let incoming_page = runtime
		.block_on(node_b.list_transfer_tasks(TransferTaskQuery {
			direction: Some(TransferDirection::Incoming),
			..TransferTaskQuery::default()
		}))
		.expect("list incoming tasks");
	assert_eq!(incoming_page.tasks.len(), 1);
	assert_eq!(incoming_page.tasks[0].task_id, task_id);
	assert_eq!(incoming_page.tasks[0].files_total, 2);
	assert_eq!(incoming_page.tasks[0].bytes_total, payload.len() as u64);

	let accepted = runtime
		.block_on(node_b.control_transfer_task(task_id.clone(), TransferControlAction::Accept))
		.expect("accept transfer task");
	assert_eq!(accepted.task_id, task_id);

	let done_b = wait_task_state(
		&runtime,
		&node_b,
		&rec_b,
		&task_id,
		TransferTaskState::Completed,
		TRANSFER_WAIT_MS,
	);
	let done_a = wait_task_state(
		&runtime,
		&node_a,
		&rec_a,
		&task_id,
		TransferTaskState::Completed,
		TRANSFER_WAIT_MS,
	);

	for task in [&done_a, &done_b] {
		assert_eq!(task.files_total, 2);
		assert_eq!(task.files_done, 2);
		assert_eq!(task.files_failed, 0);
		assert_eq!(task.bytes_total, payload.len() as u64);
		assert_eq!(task.bytes_done, payload.len() as u64);
	}

	let got_big = fs::read(download_dir.path().join("payload.bin")).expect("read payload.bin");
	let got_empty = fs::read(download_dir.path().join("empty.txt")).expect("read empty.txt");
	assert_eq!(got_big, payload);
	assert!(got_empty.is_empty());

	let _ = node_a.shutdown();
	let _ = node_b.shutdown();
}

// ---------------------------------------------------------------------------
// Scenario 2: Reject, Pause/Resume, and HostSignal (SystemSleep/SystemWake)
// ---------------------------------------------------------------------------

#[test]
fn transfer_reject_pause_resume_and_host_signal_sleep_wake() {
	let runtime = tokio_runtime();
	let root = tempfile::tempdir().expect("create data root");
	let source_dir = tempfile::tempdir().expect("create source dir");
	let download_dir = tempfile::tempdir().expect("create download dir");
	let keys = Arc::new(MemoryKeyStore::default());

	let (node_a, rec_a) = create_node(root.path(), "sig-a", "Node A", 1, &keys);
	configure_loopback(&runtime, &node_a);
	let (node_b, rec_b) = create_node(root.path(), "sig-b", "Node B", 2, &keys);
	configure_loopback(&runtime, &node_b);
	configure_receiver_policy(
		&runtime,
		&node_b,
		download_dir.path(),
		TransferAcceptPolicy::ManualApprove,
	);
	pair_two_nodes(&runtime, &node_a, &rec_a, &node_b, &rec_b);

	// Part 1: Reject terminates both sides (receiver Cancelled, sender Failed(TaskDenied)).
	let reject_src = source_dir.path().join("reject.bin");
	fs::write(&reject_src, pattern_bytes(4 * 1024)).expect("write reject.bin");
	let task_reject = runtime
		.block_on(node_a.create_transfer_task(CreateTransferTaskRequest {
			endpoint_id: node_b.endpoint_id().to_owned(),
			sources: vec![TransferSource {
				path: reject_src.to_string_lossy().into_owned(),
				rel_name: Some("reject.bin".to_owned()),
			}],
		}))
		.expect("create reject task");

	wait_awaiting_accept(&rec_b, &task_reject, WAIT_MS);
	let rejected_b = runtime
		.block_on(node_b.control_transfer_task(task_reject.clone(), TransferControlAction::Reject))
		.expect("reject task");
	assert_eq!(rejected_b.state, TransferTaskState::Cancelled);

	let failed_a = wait_task_state(
		&runtime,
		&node_a,
		&rec_a,
		&task_reject,
		TransferTaskState::Failed,
		WAIT_MS,
	);
	assert_eq!(failed_a.last_error_code, Some(TaskErrorCode::TaskDenied));

	// Part 2: User-paused task survives SystemSleep/SystemWake without being auto-resumed.
	let pause_src = source_dir.path().join("pause.bin");
	fs::write(&pause_src, pattern_bytes(8 * 1024)).expect("write pause.bin");
	let task_pause = runtime
		.block_on(node_a.create_transfer_task(CreateTransferTaskRequest {
			endpoint_id: node_b.endpoint_id().to_owned(),
			sources: vec![TransferSource {
				path: pause_src.to_string_lossy().into_owned(),
				rel_name: Some("pause.bin".to_owned()),
			}],
		}))
		.expect("create pause task");

	wait_awaiting_accept(&rec_b, &task_pause, WAIT_MS);
	let paused = runtime
		.block_on(node_b.control_transfer_task(task_pause.clone(), TransferControlAction::Pause))
		.expect("pause task");
	assert_eq!(paused.state, TransferTaskState::Paused);
	assert_eq!(paused.reason.as_deref(), Some("user"));

	let signal_start = Instant::now();
	node_b
		.on_host_signal(HostSignal::SystemSleep)
		.expect("SystemSleep");
	node_b
		.on_host_signal(HostSignal::SystemWake)
		.expect("SystemWake");
	node_a
		.on_host_signal(HostSignal::NetworkChanged)
		.expect("NetworkChanged");
	assert!(
		signal_start.elapsed() < Duration::from_secs(1),
		"on_host_signal must remain non-blocking"
	);

	std::thread::sleep(Duration::from_millis(300));
	let still_paused = find_task(&runtime, &node_b, &task_pause).expect("paused task row");
	assert_eq!(still_paused.state, TransferTaskState::Paused);
	assert_eq!(still_paused.reason.as_deref(), Some("user"));

	let resumed = runtime
		.block_on(node_b.control_transfer_task(task_pause.clone(), TransferControlAction::Resume))
		.expect("resume task");
	assert_eq!(resumed.state, TransferTaskState::Queued);
	assert_eq!(resumed.reason.as_deref(), Some("resumed"));

	let cancelled = runtime
		.block_on(node_b.control_transfer_task(task_pause, TransferControlAction::Cancel))
		.expect("cancel task");
	assert_eq!(cancelled.state, TransferTaskState::Cancelled);

	let _ = node_a.shutdown();
	let _ = node_b.shutdown();
}

// ---------------------------------------------------------------------------
// Scenario 3: Data backup export + wrong passphrase rejection + clean restore
// ---------------------------------------------------------------------------

#[test]
fn data_backup_export_and_restore_roundtrip_restarts_cleanly() {
	let runtime = tokio_runtime();
	let root = tempfile::tempdir().expect("create data root");
	let backup_parent = tempfile::tempdir().expect("create backup parent");
	let backup_dir = backup_parent.path().join("snapshot");
	let keys = Arc::new(MemoryKeyStore::default());

	let (node, rec) = create_node(root.path(), "backup-prof", "Backup Node", 1, &keys);
	configure_loopback(&runtime, &node);

	let original_text = "backup roundtrip payload 2026";
	let (item_id_1, blake3_1, size_1) = ingest_text(&runtime, &node, original_text);
	assert_eq!(history_items(&runtime, &node).len(), 1);

	let backup_receipt = runtime
		.block_on(node.export_data_backup(ExportBackupRequest {
			destination_dir: backup_dir.to_string_lossy().into_owned(),
			include_blobs: true,
			passphrase: Some(BACKUP_PASS.to_owned()),
		}))
		.expect("export data backup");
	assert!(backup_receipt.files_written >= 2);
	assert!(backup_receipt.blobs_included >= 1);
	assert_eq!(backup_receipt.manifest_blake3_hex.len(), 64);

	// Mutate live state after backup so restore proves rollback to the snapshot.
	let (_item_id_2, _, _) = ingest_text(&runtime, &node, "ephemeral post-backup item");
	assert_eq!(history_items(&runtime, &node).len(), 2);

	// Wrong passphrase must fail with BackupInvalid BEFORE shutdown; Core stays alive.
	let bad_restore = runtime
		.block_on(node.restore_data_backup(RestoreBackupRequest {
			source_dir: backup_dir.to_string_lossy().into_owned(),
			passphrase: Some("wrong-passphrase-2026!".to_owned()),
		}))
		.expect_err("wrong passphrase must fail");
	assert!(
		matches!(bad_restore, CoreError::BackupInvalid { .. }),
		"unexpected error: {bad_restore:?}"
	);
	assert_ne!(node.health_snapshot().phase, CorePhase::Stopped);
	assert_eq!(history_items(&runtime, &node).len(), 2);

	// Correct passphrase swaps data and cleanly stops Core.
	let restored = runtime
		.block_on(node.restore_data_backup(RestoreBackupRequest {
			source_dir: backup_dir.to_string_lossy().into_owned(),
			passphrase: Some(BACKUP_PASS.to_owned()),
		}))
		.expect("restore data backup");
	assert_eq!(restored.profile_id, "backup-prof");
	assert!(restored.restart_required);
	assert_eq!(node.health_snapshot().phase, CorePhase::Stopped);
	assert!(rec
		.wait_event(1_000, |e| matches!(
			e,
			CoreEvent::PhaseChanged {
				phase: CorePhase::Stopped,
				..
			}
		))
		.is_some());

	// Re-open the same Profile directory with Unlock and verify restored state.
	let (reopened, _rec2) = unlock_node(root.path(), "backup-prof", "Backup Node", 2, &keys);
	let items = history_items(&runtime, &reopened);
	assert_eq!(items.len(), 1);
	assert_eq!(items[0].item_id, item_id_1);

	let lease = reopened
		.open_blob_path(blake3_1, BlobOpenKind::Default)
		.expect("open restored blob");
	let (blob_path, blob_size) = reopened
		.read_lease_path(lease.lease_id)
		.expect("read lease path");
	assert_eq!(blob_size, size_1);
	assert_eq!(
		fs::read(blob_path).expect("read blob bytes"),
		original_text.as_bytes()
	);
	assert!(reopened.release_lease(lease.lease_id));

	let _ = reopened.shutdown();
}

// ---------------------------------------------------------------------------
// Scenario 4: Encrypted CBID identity bundle export/import preserves identity
// ---------------------------------------------------------------------------

#[test]
fn identity_bundle_export_and_import_preserves_endpoint_id() {
	let runtime = tokio_runtime();
	let root_a = tempfile::tempdir().expect("create root A");
	let root_b = tempfile::tempdir().expect("create root B");
	let bundle_dir = tempfile::tempdir().expect("create bundle dir");
	let bundle_file = bundle_dir.path().join("node-a.cbid");

	let keys_a = Arc::new(MemoryKeyStore::default());
	let (node_a, _rec_a) = create_node(root_a.path(), "id-prof-a", "Node A", 1, &keys_a);
	configure_loopback(&runtime, &node_a);
	let endpoint_id_a = node_a.endpoint_id().to_owned();

	let migrated_text = "migrated identity history item 2026";
	let (item_id_a, blake3_a, size_a) = ingest_text(&runtime, &node_a, migrated_text);
	assert_eq!(history_items(&runtime, &node_a).len(), 1);

	let bundle_receipt = runtime
		.block_on(node_a.export_identity_bundle(ExportIdentityRequest {
			destination_file: bundle_file.to_string_lossy().into_owned(),
			passphrase: BUNDLE_PASS.to_owned(),
		}))
		.expect("export identity bundle");
	assert!(bundle_receipt.bytes_written > 0);
	assert!(bundle_receipt.blobs_included >= 1);
	assert_eq!(bundle_receipt.manifest_blake3_hex.len(), 64);
	let _ = node_a.shutdown();

	// Create a brand-new Profile B with a distinct endpoint_id and empty history.
	let keys_b = Arc::new(MemoryKeyStore::default());
	let (node_b, _rec_b) = create_node(root_b.path(), "id-prof-b", "Node B", 2, &keys_b);
	configure_loopback(&runtime, &node_b);
	let endpoint_id_b = node_b.endpoint_id().to_owned();
	assert_ne!(endpoint_id_b, endpoint_id_a);
	assert!(history_items(&runtime, &node_b).is_empty());

	// Wrong passphrase fails pre-shutdown without touching DeviceKey or stopping Core.
	let bad_import = runtime
		.block_on(node_b.import_identity_bundle(ImportIdentityRequest {
			source_file: bundle_file.to_string_lossy().into_owned(),
			passphrase: "WrongPassphrase!9876".to_owned(),
		}))
		.expect_err("wrong bundle passphrase must fail");
	assert!(
		matches!(bad_import, CoreError::IdentityBundleInvalid { .. }),
		"unexpected error: {bad_import:?}"
	);
	assert_ne!(node_b.health_snapshot().phase, CorePhase::Stopped);

	// Valid import swaps data + OS key store DeviceKey and stops Core cleanly.
	let imported = runtime
		.block_on(node_b.import_identity_bundle(ImportIdentityRequest {
			source_file: bundle_file.to_string_lossy().into_owned(),
			passphrase: BUNDLE_PASS.to_owned(),
		}))
		.expect("import identity bundle");
	assert_eq!(imported.profile_id, "id-prof-b");
	assert!(imported.restart_required);
	assert_eq!(node_b.health_snapshot().phase, CorePhase::Stopped);

	// Re-open Profile B with Unlock: endpoint_id strictly equals A and history is intact.
	let (reopened_b, _rec_b2) = unlock_node(root_b.path(), "id-prof-b", "Node B", 3, &keys_b);
	assert_eq!(reopened_b.endpoint_id(), endpoint_id_a);

	let items_b = history_items(&runtime, &reopened_b);
	assert_eq!(items_b.len(), 1);
	assert_eq!(items_b[0].item_id, item_id_a);

	let lease = reopened_b
		.open_blob_path(blake3_a, BlobOpenKind::Default)
		.expect("open migrated blob");
	let (blob_path, blob_size) = reopened_b
		.read_lease_path(lease.lease_id)
		.expect("read migrated lease path");
	assert_eq!(blob_size, size_a);
	assert_eq!(
		fs::read(blob_path).expect("read migrated blob"),
		migrated_text.as_bytes()
	);
	assert!(reopened_b.release_lease(lease.lease_id));

	let _ = reopened_b.shutdown();
}
