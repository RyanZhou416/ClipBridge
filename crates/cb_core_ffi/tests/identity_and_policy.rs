//! M1-A 端到端集成测试：三层密钥接线、改密、恢复与策略快照。
//!
//! 每个测试独立使用 `tempfile::tempdir()`，只通过 `cb_core_ffi` 的公开表面观察
//! 行为；异步入口在本地 Tokio 运行时上驱动。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use cb_core_ffi::callback_gate::{CoreEventSink, KeyStoreProvider, LogSinkCallback};
use cb_core_ffi::{
	generate_recovery_key, CapturePolicy, CoreAuthMode, CoreClient, CoreConfig, CoreError,
	CoreEvent, CoreEventEnvelope, CorePhase, LogRecord, NetworkPolicy, PolicyPatch, RelayConfig,
	RotatePasswordRequest,
};

const ACCOUNT_UID: &str = "alice@example.com";
const PASSWORD: &str = "correct-horse-battery-staple";
const PASSWORD_NEW: &str = "Kp9!mQ2#vX7@R4t";
const PASSWORD_FINAL: &str = "zR4$wQ8^tY2&nM6!";

/// 进程内内存密钥库；克隆共享同一份条目，用于跨重启验证 DeviceKey 稳定。
#[derive(Clone, Default)]
struct MemoryKeyStore {
	keys: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

impl MemoryKeyStore {
	fn lock(&self) -> MutexGuard<'_, HashMap<String, Vec<u8>>> {
		self.keys.lock().expect("key store lock")
	}

	fn contains(&self, profile_id: &str) -> bool {
		self.lock().contains_key(profile_id)
	}

	fn is_empty(&self) -> bool {
		self.lock().is_empty()
	}

	fn remove(&self, profile_id: &str) {
		self.lock().remove(profile_id);
	}
}

impl KeyStoreProvider for MemoryKeyStore {
	fn load_device_key(&self, profile_id: String) -> Result<Option<Vec<u8>>, CoreError> {
		Ok(self.lock().get(&profile_id).cloned())
	}

	fn store_device_key(&self, profile_id: String, key: Vec<u8>) -> Result<(), CoreError> {
		self.lock().insert(profile_id, key);
		Ok(())
	}

	fn delete_device_key(&self, profile_id: String) -> Result<(), CoreError> {
		self.lock().remove(&profile_id);
		Ok(())
	}
}

/// 记录事件的宿主回调。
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

struct CountingLogSink;

impl LogSinkCallback for CountingLogSink {
	fn on_log_batch(&self, _records: Vec<LogRecord>) {}
}

fn config(data_root: &Path, instance_id: u64, profile_id: &str, auth: CoreAuthMode) -> CoreConfig {
	CoreConfig {
		instance_id,
		data_root: data_root.to_str().expect("data root UTF-8").to_owned(),
		profile_id: profile_id.to_owned(),
		device_name: "test-device".to_owned(),
		account_uid: ACCOUNT_UID.to_owned(),
		auth,
	}
}

fn new_client(
	config: CoreConfig,
	key_store: &MemoryKeyStore,
	events: &EventLog,
) -> Result<Arc<CoreClient>, CoreError> {
	CoreClient::new(
		config,
		Box::new(key_store.clone()),
		Box::new(events.clone()),
		Box::new(CountingLogSink),
	)
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
	tokio::runtime::Builder::new_current_thread()
		.build()
		.expect("tokio runtime")
		.block_on(future)
}

fn assert_endpoint_id(endpoint: &str) {
	assert_eq!(endpoint.len(), 64);
	assert!(
		endpoint
			.chars()
			.all(|character| character.is_ascii_digit() || ('a'..='f').contains(&character)),
		"endpoint_id must be 64 lowercase hex characters: {endpoint}"
	);
}

fn create_auth(recovery_key: String) -> CoreAuthMode {
	CoreAuthMode::CreateProfile {
		account_password: PASSWORD.to_owned(),
		recovery_key,
	}
}

fn unlock_auth(password: &str) -> CoreAuthMode {
	CoreAuthMode::Unlock {
		account_password: password.to_owned(),
	}
}

#[test]
fn recovery_key_is_usable_and_weak_password_leaves_no_ready_marker() {
	let recovery = generate_recovery_key();
	assert_eq!(recovery.len(), 39);
	assert_eq!(recovery.split('-').count(), 8);
	assert!(recovery.chars().all(|character| {
		character == '-' || character.is_ascii_uppercase() || character.is_ascii_digit()
	}));

	let dir = tempfile::tempdir().expect("tempdir");
	let instance_id = 0x00C1_0B10_0000_0101u64;
	let profile_id = "identity-weak";
	let key_store = MemoryKeyStore::default();
	let events = EventLog::default();

	let error = new_client(
		config(
			dir.path(),
			instance_id,
			profile_id,
			CoreAuthMode::CreateProfile {
				account_password: "short".to_owned(),
				recovery_key: recovery.clone(),
			},
		),
		&key_store,
		&events,
	)
	.err()
	.expect("weak password must be rejected");
	assert!(
		matches!(error, CoreError::WeakPassword { .. }),
		"unexpected error: {error:?}"
	);
	let ready = dir
		.path()
		.join("profiles")
		.join(profile_id)
		.join(".profile-ready");
	assert!(
		!ready.exists(),
		"weak password must not leave .profile-ready"
	);
	assert!(
		key_store.is_empty(),
		"weak password must not store a device key"
	);

	let client = new_client(
		config(dir.path(), instance_id, profile_id, create_auth(recovery)),
		&key_store,
		&events,
	)
	.expect("create profile with generated recovery key");
	assert_endpoint_id(&client.endpoint_id());
	assert!(ready.exists());
	assert!(key_store.contains(profile_id));
	client.shutdown().expect("shutdown");
}

#[test]
fn unlock_keeps_endpoint_id_and_never_regenerates_device_key() {
	let dir = tempfile::tempdir().expect("tempdir");
	let instance_id = 0x00C1_0B10_0000_0102u64;
	let profile_id = "identity-unlock";
	let key_store = MemoryKeyStore::default();
	let events = EventLog::default();

	let client = new_client(
		config(
			dir.path(),
			instance_id,
			profile_id,
			create_auth(generate_recovery_key()),
		),
		&key_store,
		&events,
	)
	.expect("create profile");
	assert_eq!(client.health_snapshot().phase, CorePhase::Running);
	let endpoint = client.endpoint_id();
	assert_endpoint_id(&endpoint);
	client.shutdown().expect("shutdown");

	let client = new_client(
		config(dir.path(), instance_id, profile_id, unlock_auth(PASSWORD)),
		&key_store,
		&events,
	)
	.expect("unlock");
	assert_eq!(client.endpoint_id(), endpoint);
	client.shutdown().expect("shutdown");

	let error = new_client(
		config(
			dir.path(),
			instance_id,
			profile_id,
			unlock_auth("wrong-password-123"),
		),
		&key_store,
		&events,
	)
	.err()
	.expect("wrong password must be rejected");
	assert!(
		matches!(error, CoreError::InvalidCredentials),
		"unexpected error: {error:?}"
	);
	assert!(
		key_store.contains(profile_id),
		"device key must survive a failed unlock"
	);

	key_store.remove(profile_id);
	let error = new_client(
		config(dir.path(), instance_id, profile_id, unlock_auth(PASSWORD)),
		&key_store,
		&events,
	)
	.err()
	.expect("missing device key must be rejected");
	assert!(
		matches!(error, CoreError::DeviceKeyMissing { .. }),
		"unexpected error: {error:?}"
	);
	assert!(
		!key_store.contains(profile_id),
		"device key must not be silently regenerated"
	);
}

#[test]
fn rotate_password_requires_old_password_and_advances_epoch() {
	let dir = tempfile::tempdir().expect("tempdir");
	let instance_id = 0x00C1_0B10_0000_0103u64;
	let profile_id = "identity-rotate";
	let key_store = MemoryKeyStore::default();
	let events = EventLog::default();

	let client = new_client(
		config(
			dir.path(),
			instance_id,
			profile_id,
			create_auth(generate_recovery_key()),
		),
		&key_store,
		&events,
	)
	.expect("create profile");
	let endpoint = client.endpoint_id();

	let error = block_on(client.rotate_account_password(RotatePasswordRequest {
		old_password: "wrong-old-password".to_owned(),
		new_password: PASSWORD_NEW.to_owned(),
	}))
	.expect_err("wrong old password must be rejected");
	assert!(
		matches!(error, CoreError::InvalidCredentials),
		"unexpected error: {error:?}"
	);

	let error = block_on(client.rotate_account_password(RotatePasswordRequest {
		old_password: PASSWORD.to_owned(),
		new_password: "short".to_owned(),
	}))
	.expect_err("weak new password must be rejected");
	assert!(
		matches!(error, CoreError::WeakPassword { .. }),
		"unexpected error: {error:?}"
	);

	let outcome = block_on(client.rotate_account_password(RotatePasswordRequest {
		old_password: PASSWORD.to_owned(),
		new_password: PASSWORD_NEW.to_owned(),
	}))
	.expect("rotate password");
	assert_eq!(outcome.account_key_epoch, 1);
	assert_eq!(outcome.rewrapped_spaces, 1);
	assert_eq!(client.endpoint_id(), endpoint);
	assert!(
		events.snapshot().into_iter().any(|event| matches!(
			event,
			CoreEvent::AccountKeyRotated { account_key_epoch } if account_key_epoch == 1
		)),
		"AccountKeyRotated event must be emitted"
	);
	client.shutdown().expect("shutdown");

	let error = new_client(
		config(dir.path(), instance_id, profile_id, unlock_auth(PASSWORD)),
		&key_store,
		&events,
	)
	.err()
	.expect("old password must be invalid after rotation");
	assert!(
		matches!(error, CoreError::InvalidCredentials),
		"unexpected error: {error:?}"
	);

	let client = new_client(
		config(
			dir.path(),
			instance_id,
			profile_id,
			unlock_auth(PASSWORD_NEW),
		),
		&key_store,
		&events,
	)
	.expect("unlock with rotated password");
	assert_eq!(client.endpoint_id(), endpoint);
	client.shutdown().expect("shutdown");
}

#[test]
fn recover_with_key_rewraps_account_and_advances_epoch() {
	let dir = tempfile::tempdir().expect("tempdir");
	let instance_id = 0x00C1_0B10_0000_0104u64;
	let profile_id = "identity-recover";
	let key_store = MemoryKeyStore::default();
	let events = EventLog::default();
	let recovery = generate_recovery_key();

	let client = new_client(
		config(
			dir.path(),
			instance_id,
			profile_id,
			create_auth(recovery.clone()),
		),
		&key_store,
		&events,
	)
	.expect("create profile");
	let endpoint = client.endpoint_id();
	client.shutdown().expect("shutdown");

	let wrong = generate_recovery_key();
	assert_ne!(wrong, recovery);
	let error = new_client(
		config(
			dir.path(),
			instance_id,
			profile_id,
			CoreAuthMode::RecoverWithKey {
				recovery_key: wrong,
				new_account_password: PASSWORD_NEW.to_owned(),
			},
		),
		&key_store,
		&events,
	)
	.err()
	.expect("wrong recovery key must be rejected");
	assert!(
		matches!(error, CoreError::RecoveryKeyInvalid),
		"unexpected error: {error:?}"
	);

	let error = new_client(
		config(
			dir.path(),
			instance_id,
			profile_id,
			CoreAuthMode::RecoverWithKey {
				recovery_key: recovery.clone(),
				new_account_password: "short".to_owned(),
			},
		),
		&key_store,
		&events,
	)
	.err()
	.expect("weak new password must be rejected");
	assert!(
		matches!(error, CoreError::WeakPassword { .. }),
		"unexpected error: {error:?}"
	);

	// A failed recovery must leave the old password usable.
	let client = new_client(
		config(dir.path(), instance_id, profile_id, unlock_auth(PASSWORD)),
		&key_store,
		&events,
	)
	.expect("unlock after failed recovery");
	client.shutdown().expect("shutdown");

	let client = new_client(
		config(
			dir.path(),
			instance_id,
			profile_id,
			CoreAuthMode::RecoverWithKey {
				recovery_key: recovery,
				new_account_password: PASSWORD_NEW.to_owned(),
			},
		),
		&key_store,
		&events,
	)
	.expect("recover with key");
	assert_eq!(client.endpoint_id(), endpoint);
	client.shutdown().expect("shutdown");

	// The recovered password unlocks; the recovered epoch is 1, so this
	// rotation reports 2 and proves recovery advanced the epoch.
	let client = new_client(
		config(
			dir.path(),
			instance_id,
			profile_id,
			unlock_auth(PASSWORD_NEW),
		),
		&key_store,
		&events,
	)
	.expect("unlock with recovered password");
	assert_eq!(client.endpoint_id(), endpoint);
	let outcome = block_on(client.rotate_account_password(RotatePasswordRequest {
		old_password: PASSWORD_NEW.to_owned(),
		new_password: PASSWORD_FINAL.to_owned(),
	}))
	.expect("rotate after recovery");
	assert_eq!(outcome.account_key_epoch, 2);
	client.shutdown().expect("shutdown");

	let error = new_client(
		config(dir.path(), instance_id, profile_id, unlock_auth(PASSWORD)),
		&key_store,
		&events,
	)
	.err()
	.expect("old password must be invalid after recovery");
	assert!(
		matches!(error, CoreError::InvalidCredentials),
		"unexpected error: {error:?}"
	);

	let client = new_client(
		config(
			dir.path(),
			instance_id,
			profile_id,
			unlock_auth(PASSWORD_FINAL),
		),
		&key_store,
		&events,
	)
	.expect("unlock with recovered password");
	assert_eq!(client.endpoint_id(), endpoint);
	client.shutdown().expect("shutdown");
}

#[test]
fn policy_updates_are_atomic_persistent_and_emit_events() {
	let dir = tempfile::tempdir().expect("tempdir");
	let instance_id = 0x00C1_0B10_0000_0105u64;
	let profile_id = "identity-policy";
	let key_store = MemoryKeyStore::default();
	let events = EventLog::default();

	let client = new_client(
		config(
			dir.path(),
			instance_id,
			profile_id,
			create_auth(generate_recovery_key()),
		),
		&key_store,
		&events,
	)
	.expect("create profile");
	let initial = client.get_policy().expect("get initial policy");
	assert!(initial.capture.enabled);
	assert_eq!(initial.capture.max_files_per_list, 128);

	let patch = PolicyPatch {
		capture: Some(CapturePolicy {
			enabled: false,
			max_files_per_list: 32,
		}),
		..PolicyPatch::default()
	};
	let updated = block_on(client.update_policy(patch)).expect("update policy");
	assert!(!updated.capture.enabled);
	assert_eq!(updated.capture.max_files_per_list, 32);
	assert_eq!(updated.limits, initial.limits);
	assert_eq!(updated.transfer, initial.transfer);
	assert_eq!(client.get_policy().expect("get updated policy"), updated);
	assert!(
		events.snapshot().into_iter().any(|event| matches!(
			event,
			CoreEvent::PolicyUpdated { policy } if policy == updated
		)),
		"PolicyUpdated event must carry the committed snapshot"
	);
	client.shutdown().expect("shutdown");

	// The committed policy survives a restart.
	let client = new_client(
		config(dir.path(), instance_id, profile_id, unlock_auth(PASSWORD)),
		&key_store,
		&events,
	)
	.expect("unlock");
	let before = client.get_policy().expect("get persisted policy");
	assert_eq!(before, updated);

	// One invalid section rejects the whole patch and leaves memory unchanged.
	let invalid = PolicyPatch {
		capture: Some(CapturePolicy {
			enabled: true,
			max_files_per_list: 8,
		}),
		network: Some(NetworkPolicy {
			mdns_enabled: false,
			relay: RelayConfig::Custom {
				urls: vec!["https://user@relay.example".to_owned()],
			},
		}),
		..PolicyPatch::default()
	};
	let error = block_on(client.update_policy(invalid)).expect_err("invalid patch");
	assert!(
		matches!(error, CoreError::InvalidArgument { .. }),
		"unexpected error: {error:?}"
	);
	assert_eq!(
		client
			.get_policy()
			.expect("get policy after rejected patch"),
		before
	);
	client.shutdown().expect("shutdown");

	// ... and the on-disk value is still the last committed policy.
	let client = new_client(
		config(dir.path(), instance_id, profile_id, unlock_auth(PASSWORD)),
		&key_store,
		&events,
	)
	.expect("unlock after rejected patch");
	let reloaded = client.get_policy().expect("get reloaded policy");
	assert_eq!(reloaded.capture.max_files_per_list, 32);
	assert_eq!(reloaded, before);
	client.shutdown().expect("shutdown");
}
