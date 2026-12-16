//! 回调静默闸门：宿主回调的唯一调用点（G9）。
//!
//! 目标（Core 文档 §4.6.3）：`CoreClient::shutdown` 返回后，宿主不得再收到
//! `CoreEventSink` / `LogSinkCallback` / `KeyStoreProvider` 的任何调用；Core 也不得
//! 在仍有 in-flight 回调时释放回调对象。
//!
//! 实现：
//! - `inner: Mutex<GateInner>` 保护 sealed 标志与三组回调 `Arc`；分发在**持锁**时检查
//!   `!sealed`、递增 `in_flight` 并克隆回调 `Arc`，释放锁后调用宿主回调；
//! - 宿主回调调用由 `catch_unwind` 包裹，严禁 panic 越过跨语言边界；
//! - 每次分发由 [`InFlightGuard`] 在结束时递减 `in_flight`，归零时 `notify_all`；
//! - [`CallbackGate::seal_and_drain`] 置 `sealed` 后等待 `in_flight == 0`，再 `take()`
//!   全部回调并在锁外释放。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use cb_core::api::{
	CoreError as ApiError, CoreEventEnvelope as ApiEventEnvelope, EventSinkPort, KeyStorePort,
	LogRecord as ApiLogRecord, LogSinkPort,
};
use parking_lot::{Condvar, Mutex};

use crate::error::CoreError;
use crate::types::{CoreEventEnvelope, LogRecord};

/// 宿主 OS 密钥库回调。
///
/// 这是唯一允许 32-byte DeviceKey seed 以 `Vec<u8>` 跨 UniFFI 的地方（Core 文档 §4.5.8）；
/// 其它控制面 DTO 严禁出现 `Vec<u8>`。
#[uniffi::export(callback_interface)]
pub trait KeyStoreProvider: Send + Sync {
	/// 返回 32-byte Ed25519 seed；无条目返回 `None`。
	fn load_device_key(&self, profile_id: String) -> Result<Option<Vec<u8>>, CoreError>;

	/// 写入 32-byte DeviceKey seed。
	fn store_device_key(&self, profile_id: String, key: Vec<u8>) -> Result<(), CoreError>;

	/// 删除该 Profile 的 DeviceKey seed。
	fn delete_device_key(&self, profile_id: String) -> Result<(), CoreError>;
}

/// 宿主事件回调。
#[uniffi::export(callback_interface)]
pub trait CoreEventSink: Send + Sync {
	fn on_event(&self, envelope: CoreEventEnvelope);
}

/// 宿主结构化日志回调（每批 ≤64 条）。
#[uniffi::export(callback_interface)]
pub trait LogSinkCallback: Send + Sync {
	fn on_log_batch(&self, records: Vec<LogRecord>);
}

struct GateInner {
	sealed: bool,
	key_store: Option<Arc<dyn KeyStoreProvider>>,
	event_sink: Option<Arc<dyn CoreEventSink>>,
	log_sink: Option<Arc<dyn LogSinkCallback>>,
}

/// 回调静默闸门：三组宿主回调共用这一把锁。
pub struct CallbackGate {
	inner: Mutex<GateInner>,
	drained: Condvar,
	sealed: AtomicBool,
	in_flight: AtomicUsize,
}

impl CallbackGate {
	/// 接管三组宿主回调；在 [`Self::seal_and_drain`] 之前，它们是唯一被调用的对象。
	pub fn new(
		key_store: Box<dyn KeyStoreProvider>,
		event_sink: Box<dyn CoreEventSink>,
		log_sink: Box<dyn LogSinkCallback>,
	) -> Self {
		Self {
			inner: Mutex::new(GateInner {
				sealed: false,
				key_store: Some(Arc::from(key_store)),
				event_sink: Some(Arc::from(event_sink)),
				log_sink: Some(Arc::from(log_sink)),
			}),
			drained: Condvar::new(),
			sealed: AtomicBool::new(false),
			in_flight: AtomicUsize::new(0),
		}
	}

	/// 持锁检查 `!sealed`、递增 `in_flight` 并克隆回调 `Arc`。
	fn acquire<T: ?Sized>(
		&self,
		select: impl FnOnce(&GateInner) -> Option<Arc<T>>,
	) -> Option<(Arc<T>, InFlightGuard<'_>)> {
		if self.sealed.load(Ordering::Acquire) {
			return None;
		}
		let inner = self.inner.lock();
		if inner.sealed {
			return None;
		}
		let callback = select(&inner)?;
		self.in_flight.fetch_add(1, Ordering::AcqRel);
		Some((callback, InFlightGuard { gate: self }))
	}

	/// 分发一条事件；已封口或没有事件回调时立即返回。
	pub fn dispatch_event(&self, envelope: CoreEventEnvelope) {
		let Some((sink, guard)) = self.acquire(|inner| inner.event_sink.clone()) else {
			return;
		};
		let _ = catch_unwind(AssertUnwindSafe(|| sink.on_event(envelope)));
		// 先释放回调引用，再让 in_flight 归零（封口方据此认为宿主对象已释放）。
		drop(sink);
		drop(guard);
	}

	/// 分发一批日志；已封口或没有日志回调时立即返回。
	pub fn dispatch_log_batch(&self, records: Vec<LogRecord>) {
		let Some((sink, guard)) = self.acquire(|inner| inner.log_sink.clone()) else {
			return;
		};
		let _ = catch_unwind(AssertUnwindSafe(|| sink.on_log_batch(records)));
		drop(sink);
		drop(guard);
	}

	/// 分发 `load_device_key`；封口后返回 `ShuttingDown`，宿主 panic 归一为
	/// `KeyStoreFailure`。
	pub fn dispatch_load_key(&self, profile_id: &str) -> Result<Option<Vec<u8>>, CoreError> {
		let Some((key_store, guard)) = self.acquire(|inner| inner.key_store.clone()) else {
			return Err(CoreError::ShuttingDown);
		};
		let result = call_key_store(|| key_store.load_device_key(profile_id.to_owned()));
		drop(key_store);
		drop(guard);
		result
	}

	/// 分发 `store_device_key`；语义同 [`Self::dispatch_load_key`]。
	pub fn dispatch_store_key(&self, profile_id: &str, key: &[u8]) -> Result<(), CoreError> {
		let Some((key_store, guard)) = self.acquire(|inner| inner.key_store.clone()) else {
			return Err(CoreError::ShuttingDown);
		};
		let result =
			call_key_store(|| key_store.store_device_key(profile_id.to_owned(), key.to_vec()));
		drop(key_store);
		drop(guard);
		result
	}

	/// 分发 `delete_device_key`；语义同 [`Self::dispatch_load_key`]。
	pub fn dispatch_delete_key(&self, profile_id: &str) -> Result<(), CoreError> {
		let Some((key_store, guard)) = self.acquire(|inner| inner.key_store.clone()) else {
			return Err(CoreError::ShuttingDown);
		};
		let result = call_key_store(|| key_store.delete_device_key(profile_id.to_owned()));
		drop(key_store);
		drop(guard);
		result
	}

	/// 封口并等待所有 in-flight 回调返回，然后释放全部宿主回调对象。
	///
	/// 幂等；返回后任何 `dispatch_*` 都不会再调用宿主回调。
	pub fn seal_and_drain(&self) {
		let mut inner = self.inner.lock();
		inner.sealed = true;
		self.sealed.store(true, Ordering::Release);
		while self.in_flight.load(Ordering::Acquire) != 0 {
			self.drained.wait(&mut inner);
		}
		let key_store = inner.key_store.take();
		let event_sink = inner.event_sink.take();
		let log_sink = inner.log_sink.take();
		drop(inner);
		// 宿主回调对象的释放一律发生在锁外。
		drop(key_store);
		drop(event_sink);
		drop(log_sink);
	}
}

/// in-flight 计数守卫：递减并在归零时唤醒封口方。
struct InFlightGuard<'a> {
	gate: &'a CallbackGate,
}

impl Drop for InFlightGuard<'_> {
	fn drop(&mut self) {
		if self.gate.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
			// 持锁 notify，避免封口方在“检查 in_flight != 0”与 wait 之间丢唤醒。
			let _inner = self.gate.inner.lock();
			self.gate.drained.notify_all();
		}
	}
}

/// 调用宿主密钥库回调并吞掉 panic（统一归一为 `KeyStoreFailure`）。
fn call_key_store<T>(call: impl FnOnce() -> Result<T, CoreError>) -> Result<T, CoreError> {
	match catch_unwind(AssertUnwindSafe(call)) {
		Ok(Ok(value)) => Ok(value),
		Ok(Err(error)) => Err(error),
		Err(_) => Err(CoreError::KeyStoreFailure {
			reason: "host key store callback panicked".to_owned(),
		}),
	}
}

impl KeyStorePort for CallbackGate {
	fn load_device_key(&self, profile_id: &str) -> Result<Option<Vec<u8>>, ApiError> {
		self.dispatch_load_key(profile_id).map_err(Into::into)
	}

	fn store_device_key(&self, profile_id: &str, key: &[u8]) -> Result<(), ApiError> {
		self.dispatch_store_key(profile_id, key).map_err(Into::into)
	}

	fn delete_device_key(&self, profile_id: &str) -> Result<(), ApiError> {
		self.dispatch_delete_key(profile_id).map_err(Into::into)
	}
}

impl EventSinkPort for CallbackGate {
	fn on_event(&self, envelope: ApiEventEnvelope) {
		self.dispatch_event(envelope.into());
	}
}

impl LogSinkPort for CallbackGate {
	fn on_log_batch(&self, records: Vec<ApiLogRecord>) {
		let converted: Vec<LogRecord> = records.into_iter().map(Into::into).collect();
		self.dispatch_log_batch(converted);
	}
}

/// 仅供 `delete_profile` 顶层调用使用的一次性密钥库适配器。
///
/// 宿主回调转发仍在本文件内完成（G9：宿主回调调用点只允许出现在本文件）。
/// `delete_profile` 返回后适配器被释放，宿主回调对象随之释放。
pub struct KeyStoreDirectAdapter {
	provider: Arc<dyn KeyStoreProvider>,
}

impl KeyStoreDirectAdapter {
	/// 接管一个宿主密钥库回调。
	pub fn new(provider: Box<dyn KeyStoreProvider>) -> Self {
		Self {
			provider: Arc::from(provider),
		}
	}
}

impl KeyStorePort for KeyStoreDirectAdapter {
	fn load_device_key(&self, profile_id: &str) -> Result<Option<Vec<u8>>, ApiError> {
		call_key_store(|| self.provider.load_device_key(profile_id.to_owned())).map_err(Into::into)
	}

	fn store_device_key(&self, profile_id: &str, key: &[u8]) -> Result<(), ApiError> {
		call_key_store(|| {
			self.provider
				.store_device_key(profile_id.to_owned(), key.to_vec())
		})
		.map_err(Into::into)
	}

	fn delete_device_key(&self, profile_id: &str) -> Result<(), ApiError> {
		call_key_store(|| self.provider.delete_device_key(profile_id.to_owned()))
			.map_err(Into::into)
	}
}
