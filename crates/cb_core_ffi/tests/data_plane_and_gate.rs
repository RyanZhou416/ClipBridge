//! 端到端集成测试：`cb_data_*` 五个数据面原语与回调静默闸门。
//!
//! 每个测试独立使用 `tempfile::tempdir()` 作为 `data_root`，不触碰真实用户目录。
//! 测试只通过 `cb_core_ffi` 的公开表面（UniFFI 类型/回调 trait/C 数据面）观察行为。

use std::collections::HashMap;
use std::ffi::CStr;
use std::fs;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use cb_core::runtime::budget::{
	CB_DATA_MAX_INGEST_BYTES, CB_DATA_MAX_PATH_BYTES, CB_DATA_MAX_SLICE_MAP_BYTES,
};
use cb_core_ffi::callback_gate::{CallbackGate, CoreEventSink, KeyStoreProvider, LogSinkCallback};
use cb_core_ffi::data_plane::{
	cb_data_ingest_bytes, cb_data_ingest_file, cb_data_open_blob_path, cb_data_read_slice,
	cb_data_release_lease, CbBlobLease, CbBlobReceipt, CbSlice, CB_DATA_E_INVALID_ARGUMENT,
	CB_DATA_E_INVALID_INSTANCE, CB_DATA_E_INVALID_LEASE, CB_DATA_E_IO, CB_DATA_E_NOT_FOUND,
	CB_DATA_E_SLICE_TOO_LARGE, CB_DATA_E_TOO_LARGE, CB_DATA_OK, CB_DATA_OPEN_DEFAULT,
	CB_DATA_OPEN_PREVIEW,
};
use cb_core_ffi::{
	CoreAuthMode, CoreClient, CoreConfig, CoreError, CoreEvent, CoreEventEnvelope, CorePhase,
	LogLevel, LogRecord, LogSource,
};

const ACCOUNT_PASSWORD: &str = "correct-horse-battery-staple";
const RECOVERY_KEY: &str = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// 事件回调计数（宿主对象存活期间被闸门持有）。
struct CountingEventSink(AtomicUsize);

impl CoreEventSink for CountingEventSink {
	fn on_event(&self, _envelope: CoreEventEnvelope) {
		self.0.fetch_add(1, Ordering::SeqCst);
	}
}

/// 日志回调计数。
struct CountingLogSink(AtomicUsize);

impl LogSinkCallback for CountingLogSink {
	fn on_log_batch(&self, records: Vec<LogRecord>) {
		self.0.fetch_add(records.len(), Ordering::SeqCst);
	}
}

/// 进程内内存密钥库；克隆共享同一份条目，用于跨重启验证 DeviceKey 稳定。
#[derive(Clone, Default)]
struct MemoryKeyStore {
	keys: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

impl MemoryKeyStore {
	fn lock(&self) -> MutexGuard<'_, HashMap<String, Vec<u8>>> {
		self.keys
			.lock()
			.unwrap_or_else(|poisoned| poisoned.into_inner())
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

fn new_client(data_root: &Path, instance_id: u64, profile_id: &str) -> Arc<CoreClient> {
	let config = CoreConfig {
		instance_id,
		data_root: data_root.to_str().expect("temp dir UTF-8").to_owned(),
		profile_id: profile_id.to_owned(),
		device_name: "test-device".to_owned(),
		account_uid: "test-account".to_owned(),
		auth: CoreAuthMode::CreateProfile {
			account_password: ACCOUNT_PASSWORD.to_owned(),
			recovery_key: RECOVERY_KEY.to_owned(),
		},
	};
	CoreClient::new(
		config,
		Box::new(MemoryKeyStore::default()),
		Box::new(CountingEventSink(AtomicUsize::new(0))),
		Box::new(CountingLogSink(AtomicUsize::new(0))),
	)
	.expect("CoreClient::new")
}

fn ingest_status(instance_id: u64, data: *const u8, len: u64, flags: u32) -> i32 {
	let mut receipt = CbBlobReceipt::default();
	unsafe { cb_data_ingest_bytes(instance_id, data, len, flags, &mut receipt) }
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

fn ingest_file_raw(instance_id: u64, path: *const u8, len: u64, flags: u32) -> i32 {
	let mut receipt = CbBlobReceipt::default();
	unsafe { cb_data_ingest_file(instance_id, path.cast(), len, flags, &mut receipt) }
}

fn ingest_file_status(instance_id: u64, path: &str, flags: u32) -> i32 {
	ingest_file_raw(instance_id, path.as_ptr(), path.len() as u64, flags)
}

fn ingest_file_receipt(instance_id: u64, path: &Path) -> CbBlobReceipt {
	let path = path.to_str().expect("ingest path is UTF-8");
	let mut receipt = CbBlobReceipt::default();
	let status = unsafe {
		cb_data_ingest_file(
			instance_id,
			path.as_ptr().cast(),
			path.len() as u64,
			0,
			&mut receipt,
		)
	};
	assert_eq!(status, CB_DATA_OK, "cb_data_ingest_file");
	receipt
}

fn open_raw(instance_id: u64, hash: *const u8, flags: u32) -> i32 {
	let mut lease = CbBlobLease::default();
	unsafe { cb_data_open_blob_path(instance_id, hash, flags, &mut lease) }
}

fn open_status(instance_id: u64, hash: &[u8; 32], flags: u32) -> i32 {
	open_raw(instance_id, hash.as_ptr(), flags)
}

fn open_default(instance_id: u64, hash: &[u8; 32]) -> CbBlobLease {
	let mut lease = CbBlobLease::default();
	let status = unsafe {
		cb_data_open_blob_path(instance_id, hash.as_ptr(), CB_DATA_OPEN_DEFAULT, &mut lease)
	};
	assert_eq!(status, CB_DATA_OK, "cb_data_open_blob_path");
	lease
}

fn read_status(instance_id: u64, lease_id: u64, offset: u64, len: u64) -> i32 {
	let mut slice = CbSlice::default();
	unsafe { cb_data_read_slice(instance_id, lease_id, offset, len, &mut slice) }
}

fn read_slice_bytes(instance_id: u64, lease_id: u64, offset: u64, len: u64) -> Vec<u8> {
	let mut slice = CbSlice::default();
	let status = unsafe { cb_data_read_slice(instance_id, lease_id, offset, len, &mut slice) };
	assert_eq!(status, CB_DATA_OK, "cb_data_read_slice({offset}, {len})");
	assert_eq!(slice.len, len);
	if len == 0 {
		return Vec::new();
	}
	assert!(!slice.ptr.is_null());
	let len_usize = usize::try_from(len).expect("slice length fits usize");
	unsafe { std::slice::from_raw_parts(slice.ptr, len_usize) }.to_vec()
}

fn lease_path(lease: &CbBlobLease) -> String {
	assert!(!lease.path_utf8.is_null());
	let bytes = unsafe { CStr::from_ptr(lease.path_utf8) }.to_bytes();
	assert_eq!(bytes.len() as u64, lease.path_len);
	String::from_utf8(bytes.to_vec()).expect("lease path is UTF-8")
}

#[test]
fn data_plane_roundtrip_bytes_and_file() {
	let dir = tempfile::tempdir().expect("tempdir");
	let instance_id = 0x00C1_0B10_0000_0001u64;
	let client = new_client(dir.path(), instance_id, "profile-roundtrip");
	assert_eq!(client.health_snapshot().instance_id, instance_id);

	// 空摄入：len == 0 且 data 可为 NULL。
	let mut empty = CbBlobReceipt::default();
	let status = unsafe { cb_data_ingest_bytes(instance_id, ptr::null(), 0, 0, &mut empty) };
	assert_eq!(status, CB_DATA_OK, "empty ingest");
	assert_ne!(empty.lease_id, 0);
	assert_eq!(empty.size_bytes, 0);
	assert_eq!(empty.durable, 1);
	assert_eq!(empty.reserved, [0u8; 7]);

	// 正常字节摄入。
	let payload = b"clipbridge-cb-data-roundtrip-payload".repeat(24);
	let bytes_receipt = ingest_bytes(instance_id, &payload);
	assert_ne!(bytes_receipt.lease_id, 0);
	assert_ne!(bytes_receipt.lease_id, empty.lease_id);
	assert_eq!(bytes_receipt.size_bytes, payload.len() as u64);
	assert_eq!(bytes_receipt.durable, 1);

	// 文件摄入：与字节摄入同内容 → 相同 blake3、独立租约。
	let payload_path = dir.path().join("payload.bin");
	fs::write(&payload_path, &payload).expect("write payload file");
	let file_receipt = ingest_file_receipt(instance_id, &payload_path);
	assert_eq!(file_receipt.blake3, bytes_receipt.blake3);
	assert_eq!(file_receipt.size_bytes, payload.len() as u64);
	assert_ne!(file_receipt.lease_id, bytes_receipt.lease_id);

	// 仅存在于文件的独立载荷。
	let other_payload = b"file-only-blob-content-0123456789";
	let other_path = dir.path().join("other.bin");
	fs::write(&other_path, other_payload).expect("write other file");
	let other_receipt = ingest_file_receipt(instance_id, &other_path);
	assert_eq!(other_receipt.size_bytes, other_payload.len() as u64);
	assert_ne!(other_receipt.blake3, bytes_receipt.blake3);

	// 打开只读路径租约：路径、内容与切片读取逐字节一致。
	let lease = open_default(instance_id, &bytes_receipt.blake3);
	assert_ne!(lease.lease_id, 0);
	assert_eq!(lease.size_bytes, payload.len() as u64);
	assert_eq!(lease.flags, 0);
	assert_eq!(lease.reserved, 0);
	let path = lease_path(&lease);
	assert_eq!(fs::read(&path).expect("read leased path"), payload);
	assert_eq!(
		read_slice_bytes(instance_id, lease.lease_id, 0, payload.len() as u64),
		payload
	);
	assert_eq!(
		read_slice_bytes(instance_id, lease.lease_id, 13, 41),
		&payload[13..54]
	);
	assert!(read_slice_bytes(instance_id, lease.lease_id, payload.len() as u64, 0).is_empty());

	let other_lease = open_default(instance_id, &other_receipt.blake3);
	let other_leased_path = lease_path(&other_lease);
	assert_eq!(
		fs::read(&other_leased_path).expect("read other leased path"),
		other_payload
	);

	// 重复释放幂等；释放后的租约不再可用于 read_slice。
	assert_eq!(
		cb_data_release_lease(instance_id, lease.lease_id),
		CB_DATA_OK
	);
	assert_eq!(
		cb_data_release_lease(instance_id, lease.lease_id),
		CB_DATA_OK
	);
	assert_eq!(
		read_status(instance_id, lease.lease_id, 0, 1),
		CB_DATA_E_INVALID_LEASE
	);

	assert_eq!(
		cb_data_release_lease(instance_id, other_lease.lease_id),
		CB_DATA_OK
	);
	assert_eq!(
		cb_data_release_lease(instance_id, empty.lease_id),
		CB_DATA_OK
	);
	assert_eq!(
		cb_data_release_lease(instance_id, bytes_receipt.lease_id),
		CB_DATA_OK
	);
	assert_eq!(
		cb_data_release_lease(instance_id, file_receipt.lease_id),
		CB_DATA_OK
	);
	assert_eq!(
		cb_data_release_lease(instance_id, other_receipt.lease_id),
		CB_DATA_OK
	);

	// shutdown 后实例已注销：所有数据面调用返回 INVALID_INSTANCE。
	let report = client.shutdown().expect("shutdown");
	assert_eq!(report.phase, CorePhase::Stopped);
	assert!(report.clean);
	assert_eq!(
		ingest_status(instance_id, ptr::null(), 0, 0),
		CB_DATA_E_INVALID_INSTANCE
	);
	assert_eq!(
		open_status(instance_id, &bytes_receipt.blake3, 0),
		CB_DATA_E_INVALID_INSTANCE
	);
	assert_eq!(
		read_status(instance_id, lease.lease_id, 0, 0),
		CB_DATA_E_INVALID_INSTANCE
	);
	assert_eq!(
		cb_data_release_lease(instance_id, lease.lease_id),
		CB_DATA_E_INVALID_INSTANCE
	);
}

#[test]
fn data_plane_invalid_args_and_bounds() {
	let dir = tempfile::tempdir().expect("tempdir");
	let instance_id = 0x00C1_0B10_0000_0002u64;
	let client = new_client(dir.path(), instance_id, "profile-bounds");
	let payload = b"bounds-check-payload-0123456789abcdef";
	let receipt = ingest_bytes(instance_id, payload);
	let data = payload.as_ptr();
	let data_len = payload.len() as u64;
	let size = data_len;

	// ingest_bytes：非法 flags、空 data+len>0、空 out、超过硬上限。
	assert_eq!(
		ingest_status(instance_id, data, data_len, 1),
		CB_DATA_E_INVALID_ARGUMENT
	);
	assert_eq!(
		ingest_status(instance_id, ptr::null(), 1, 0),
		CB_DATA_E_INVALID_ARGUMENT
	);
	assert_eq!(
		unsafe { cb_data_ingest_bytes(instance_id, data, data_len, 0, ptr::null_mut()) },
		CB_DATA_E_INVALID_ARGUMENT
	);
	let too_huge = CB_DATA_MAX_INGEST_BYTES + 1;
	assert_eq!(
		ingest_status(instance_id, data, too_huge, 0),
		CB_DATA_E_TOO_LARGE
	);

	// ingest_file：空指针、零长度、超长路径、非 UTF-8、非法 flags、不存在、目录。
	let missing_path = dir.path().join("not-there.bin");
	let missing = missing_path.to_str().expect("path UTF-8");
	let missing_ptr = missing.as_ptr();
	let too_long = CB_DATA_MAX_PATH_BYTES + 1;
	assert_eq!(
		ingest_file_raw(instance_id, ptr::null(), 0, 0),
		CB_DATA_E_INVALID_ARGUMENT
	);
	assert_eq!(
		ingest_file_raw(instance_id, missing_ptr, 0, 0),
		CB_DATA_E_INVALID_ARGUMENT
	);
	assert_eq!(
		ingest_file_raw(instance_id, missing_ptr, too_long, 0),
		CB_DATA_E_INVALID_ARGUMENT
	);
	let bad_utf8 = [0xFFu8, 0xFE, 0xFD];
	let bad_ptr = bad_utf8.as_ptr();
	let bad_len = bad_utf8.len() as u64;
	assert_eq!(
		ingest_file_raw(instance_id, bad_ptr, bad_len, 0),
		CB_DATA_E_INVALID_ARGUMENT
	);
	assert_eq!(
		ingest_file_status(instance_id, missing, 1),
		CB_DATA_E_INVALID_ARGUMENT
	);
	assert_eq!(ingest_file_status(instance_id, missing, 0), CB_DATA_E_IO);
	let dir_text = dir.path().to_str().expect("dir path UTF-8");
	assert_eq!(
		ingest_file_status(instance_id, dir_text, 0),
		CB_DATA_E_INVALID_ARGUMENT
	);

	// open_blob_path：非法 flags、未知 hash、不存在的 preview、空 out。
	let unknown = [0xABu8; 32];
	let preview = CB_DATA_OPEN_PREVIEW;
	assert_eq!(
		open_status(instance_id, &receipt.blake3, 0x10),
		CB_DATA_E_INVALID_ARGUMENT
	);
	assert_eq!(open_status(instance_id, &unknown, 0), CB_DATA_E_NOT_FOUND);
	assert_eq!(
		open_status(instance_id, &receipt.blake3, preview),
		CB_DATA_E_NOT_FOUND
	);
	assert_eq!(
		unsafe { cb_data_open_blob_path(instance_id, receipt.blake3.as_ptr(), 0, ptr::null_mut()) },
		CB_DATA_E_INVALID_ARGUMENT
	);
	assert_eq!(
		open_raw(instance_id, ptr::null(), 0),
		CB_DATA_E_INVALID_ARGUMENT
	);

	// read_slice：空 out、未知/摄入租约、越界、溢出、超过切片映射上限。
	let lease = open_default(instance_id, &receipt.blake3);
	assert_eq!(lease.size_bytes, size);
	let too_wide = CB_DATA_MAX_SLICE_MAP_BYTES + 1;
	assert_eq!(
		unsafe { cb_data_read_slice(instance_id, lease.lease_id, 0, 0, ptr::null_mut()) },
		CB_DATA_E_INVALID_ARGUMENT
	);
	assert_eq!(
		read_status(instance_id, lease.lease_id + 1000, 0, 1),
		CB_DATA_E_INVALID_LEASE
	);
	assert_eq!(
		read_status(instance_id, receipt.lease_id, 0, 1),
		CB_DATA_E_INVALID_LEASE
	);
	assert_eq!(
		read_status(instance_id, lease.lease_id, size, 1),
		CB_DATA_E_INVALID_ARGUMENT
	);
	assert_eq!(
		read_status(instance_id, lease.lease_id, u64::MAX, 1),
		CB_DATA_E_INVALID_ARGUMENT
	);
	assert_eq!(
		read_status(instance_id, lease.lease_id, 0, too_wide),
		CB_DATA_E_SLICE_TOO_LARGE
	);
	assert_eq!(
		read_slice_bytes(instance_id, lease.lease_id, size - 4, 4),
		&payload[payload.len() - 4..]
	);

	// 释放：未知租约幂等；释放后读取拒绝。
	assert_eq!(cb_data_release_lease(instance_id, 9_999_999), CB_DATA_OK);
	assert_eq!(
		cb_data_release_lease(instance_id, lease.lease_id),
		CB_DATA_OK
	);
	assert_eq!(
		cb_data_release_lease(instance_id, lease.lease_id),
		CB_DATA_OK
	);
	assert_eq!(
		read_status(instance_id, lease.lease_id, 0, 1),
		CB_DATA_E_INVALID_LEASE
	);
	assert_eq!(
		cb_data_release_lease(instance_id, receipt.lease_id),
		CB_DATA_OK
	);

	let report = client.shutdown().expect("shutdown");
	assert!(report.clean);
	assert_eq!(
		cb_data_release_lease(instance_id, 42),
		CB_DATA_E_INVALID_INSTANCE
	);
}

#[test]
fn callback_gate_zero_callbacks_after_shutdown_under_10k_stress() {
	const THREADS: usize = 8;
	const ITERATIONS: usize = 10_000;
	const SEAL_AFTER_PROGRESS: usize = 20_000;

	#[derive(Default)]
	struct StressCounters {
		events: AtomicUsize,
		logs: AtomicUsize,
		key_calls: AtomicUsize,
		after_seal: AtomicUsize,
		seal_returned: AtomicBool,
	}

	struct StressEventSink(Arc<StressCounters>);

	impl CoreEventSink for StressEventSink {
		fn on_event(&self, _envelope: CoreEventEnvelope) {
			if self.0.seal_returned.load(Ordering::SeqCst) {
				self.0.after_seal.fetch_add(1, Ordering::SeqCst);
			}
			self.0.events.fetch_add(1, Ordering::SeqCst);
		}
	}

	struct StressLogSink(Arc<StressCounters>);

	impl LogSinkCallback for StressLogSink {
		fn on_log_batch(&self, records: Vec<LogRecord>) {
			if self.0.seal_returned.load(Ordering::SeqCst) {
				self.0.after_seal.fetch_add(1, Ordering::SeqCst);
			}
			self.0.logs.fetch_add(records.len(), Ordering::SeqCst);
		}
	}

	struct StressKeyStore(Arc<StressCounters>);

	impl KeyStoreProvider for StressKeyStore {
		fn load_device_key(&self, _profile_id: String) -> Result<Option<Vec<u8>>, CoreError> {
			self.0.key_calls.fetch_add(1, Ordering::SeqCst);
			Ok(None)
		}

		fn store_device_key(&self, _profile_id: String, _key: Vec<u8>) -> Result<(), CoreError> {
			self.0.key_calls.fetch_add(1, Ordering::SeqCst);
			Ok(())
		}

		fn delete_device_key(&self, _profile_id: String) -> Result<(), CoreError> {
			self.0.key_calls.fetch_add(1, Ordering::SeqCst);
			Ok(())
		}
	}

	let counters = Arc::new(StressCounters::default());
	let gate = Arc::new(CallbackGate::new(
		Box::new(StressKeyStore(Arc::clone(&counters))),
		Box::new(StressEventSink(Arc::clone(&counters))),
		Box::new(StressLogSink(Arc::clone(&counters))),
	));
	let envelope = CoreEventEnvelope {
		seq: 1,
		ts_ms: 0,
		event: CoreEvent::StreamGap { dropped_count: 0 },
	};
	let batch = vec![LogRecord {
		ts_ms: 0,
		level: LogLevel::Info,
		source: LogSource::Core,
		module: "stress".to_owned(),
		trace_id: None,
		profile_id: None,
		message: "stress".to_owned(),
		fields_json: None,
	}];

	let progress = Arc::new(AtomicUsize::new(0));
	let mut workers = Vec::with_capacity(THREADS);
	for _ in 0..THREADS {
		let gate = Arc::clone(&gate);
		let envelope = envelope.clone();
		let batch = batch.clone();
		let progress = Arc::clone(&progress);
		workers.push(thread::spawn(move || {
			for iteration in 0..ITERATIONS {
				gate.dispatch_event(envelope.clone());
				gate.dispatch_log_batch(batch.clone());
				progress.fetch_add(1, Ordering::Relaxed);
				if iteration == 0 {
					thread::yield_now();
				}
			}
		}));
	}

	let sealer = {
		let gate = Arc::clone(&gate);
		let counters = Arc::clone(&counters);
		let progress = Arc::clone(&progress);
		thread::spawn(move || {
			while progress.load(Ordering::Acquire) < SEAL_AFTER_PROGRESS {
				thread::sleep(Duration::from_millis(1));
			}
			gate.seal_and_drain();
			counters.seal_returned.store(true, Ordering::SeqCst);
			(
				counters.events.load(Ordering::SeqCst),
				counters.logs.load(Ordering::SeqCst),
				counters.key_calls.load(Ordering::SeqCst),
			)
		})
	};

	let snapshot = sealer.join().expect("sealer join");
	for worker in workers {
		worker.join().expect("worker join");
	}

	// 封口后继续狂发：事件、日志与密钥库调用都不得到达宿主回调。
	for _ in 0..ITERATIONS {
		gate.dispatch_event(envelope.clone());
		gate.dispatch_log_batch(batch.clone());
	}
	assert_eq!(gate.dispatch_load_key("p"), Err(CoreError::ShuttingDown));
	assert_eq!(
		gate.dispatch_store_key("p", &[0u8; 32]),
		Err(CoreError::ShuttingDown)
	);
	assert_eq!(gate.dispatch_delete_key("p"), Err(CoreError::ShuttingDown));

	assert_eq!(
		counters.after_seal.load(Ordering::SeqCst),
		0,
		"after-seal callback"
	);
	assert_eq!(
		counters.events.load(Ordering::SeqCst),
		snapshot.0,
		"events after seal"
	);
	assert_eq!(
		counters.logs.load(Ordering::SeqCst),
		snapshot.1,
		"logs after seal"
	);
	assert_eq!(
		counters.key_calls.load(Ordering::SeqCst),
		snapshot.2,
		"keys after seal"
	);
	assert!(snapshot.0 > 0, "no event delivered before seal");
	assert!(snapshot.1 > 0, "no log batch delivered before seal");
	assert!(snapshot.0 <= THREADS * ITERATIONS);
	assert!(snapshot.1 <= THREADS * ITERATIONS);
}

#[test]
fn core_client_lifecycle_50_cycles_no_leak() {
	let dir = tempfile::tempdir().expect("tempdir");
	let instance_id = 0x00C1_0B10_0000_0004u64;
	let profile_id = "profile-lifecycle";
	let data_root = dir.path().to_str().expect("temp dir UTF-8").to_owned();
	let key_store = MemoryKeyStore::default();

	for cycle in 0..50 {
		let auth = if cycle == 0 {
			CoreAuthMode::CreateProfile {
				account_password: ACCOUNT_PASSWORD.to_owned(),
				recovery_key: RECOVERY_KEY.to_owned(),
			}
		} else {
			CoreAuthMode::Unlock {
				account_password: ACCOUNT_PASSWORD.to_owned(),
			}
		};
		let config = CoreConfig {
			instance_id,
			data_root: data_root.clone(),
			profile_id: profile_id.to_owned(),
			device_name: "test-device".to_owned(),
			account_uid: "test-account".to_owned(),
			auth,
		};
		let client = CoreClient::new(
			config,
			Box::new(key_store.clone()),
			Box::new(CountingEventSink(AtomicUsize::new(0))),
			Box::new(CountingLogSink(AtomicUsize::new(0))),
		)
		.unwrap_or_else(|error| panic!("cycle {cycle}: CoreClient::new failed: {error:?}"));

		let health = client.health_snapshot();
		assert_eq!(health.instance_id, instance_id, "cycle {cycle}");
		assert_eq!(health.profile_id, profile_id, "cycle {cycle}");
		assert_eq!(health.phase, CorePhase::Running, "cycle {cycle}");
		assert!(!health.core_version.is_empty(), "cycle {cycle}");

		let report = client.shutdown().expect("shutdown");
		assert_eq!(report.phase, CorePhase::Stopped, "cycle {cycle}");
		assert!(report.clean, "cycle {cycle}");

		// 关闭后 instance_id 已从注册表移除：同一个 id 可以立即复用。
		assert_eq!(
			ingest_status(instance_id, ptr::null(), 0, 0),
			CB_DATA_E_INVALID_INSTANCE,
			"cycle {cycle}"
		);
	}

	let profiles = cb_core_ffi::list_profiles(data_root).expect("list_profiles");
	let listed = profiles
		.iter()
		.find(|profile| profile.profile_id == profile_id)
		.expect("profile listed");
	assert!(listed.is_active);
}
