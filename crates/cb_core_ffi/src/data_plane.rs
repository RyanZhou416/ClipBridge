//! `cb_data_*` C 数据面（唯一包含 `unsafe` 的文件），恰好 5 个原语，与
//! `include/cb_data.h` 逐字段对齐（Core 文档 §4.6.2）；不承载控制语义、不触发宿主
//! 回调，大载荷不经过 UniFFI/JSON/Base64。
//!
//! - `instance_id` 在 [`InstanceRegistry`] 中以 `Arc<DataPlaneEntry>` 保活；
//!   [`unregister_instance`] 置 `shutting_down` 后等 `in_flight` 归零再移出注册表；
//! - `CbBlobLease.path_utf8` / `CbSlice.ptr` 分别由 `ActiveLease.path_cstr` /
//!   `ActiveLease.slice_buffers` 持有，在 `cb_data_release_lease` 前保持有效；
//! - 所有 `extern "C"` 入口由 `catch_unwind` 包裹，panic 归一为 `CB_DATA_E_INTERNAL`。

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::raw::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};

use cb_core::api::{BlobOpenKind, BlobReceipt, Core, CoreError as ApiError};
use cb_core::runtime::budget::{
	CB_DATA_MAX_INGEST_BYTES, CB_DATA_MAX_PATH_BYTES, CB_DATA_MAX_SLICE_MAP_BYTES,
};

use crate::error::CoreError;

/// 数据面 ABI 版本（与 `CB_DATA_ABI_VERSION` 一致）。
pub const CB_DATA_ABI_VERSION: u32 = 1;

/// 状态码（与 `cb_data.h` 的 `CB_DATA_*` 逐项一致）。
pub const CB_DATA_OK: i32 = 0;
pub const CB_DATA_E_INVALID_ARGUMENT: i32 = 1;
pub const CB_DATA_E_INVALID_INSTANCE: i32 = 2;
pub const CB_DATA_E_NOT_READY: i32 = 3;
pub const CB_DATA_E_NOT_FOUND: i32 = 4;
pub const CB_DATA_E_SHUTDOWN: i32 = 5;
pub const CB_DATA_E_BUSY: i32 = 6;
pub const CB_DATA_E_TOO_LARGE: i32 = 7;
pub const CB_DATA_E_INVALID_LEASE: i32 = 8;
pub const CB_DATA_E_IO: i32 = 9;
pub const CB_DATA_E_INTERNAL: i32 = 10;
pub const CB_DATA_E_UNSUPPORTED: i32 = 11;
pub const CB_DATA_E_SLICE_TOO_LARGE: i32 = 12;

/// `cb_data_open_blob_path` flags。
pub const CB_DATA_OPEN_DEFAULT: u32 = 0;
pub const CB_DATA_OPEN_PREVIEW: u32 = 0x0000_0001;

/// 摄入回执：`lease_id` 仅在返回 `CB_DATA_OK` 时有效。
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CbBlobReceipt {
	pub lease_id: u64,
	pub blake3: [u8; 32],
	pub size_bytes: u64,
	pub durable: u8,
	pub reserved: [u8; 7],
}

/// 只读路径租约：`path_utf8` 在 release 前有效，NUL 结尾，`path_len` 不含 NUL。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CbBlobLease {
	pub lease_id: u64,
	pub path_utf8: *const c_char,
	pub path_len: u64,
	pub size_bytes: u64,
	pub flags: u32,
	pub reserved: u32,
}

impl Default for CbBlobLease {
	fn default() -> Self {
		Self {
			lease_id: 0,
			path_utf8: std::ptr::null(),
			path_len: 0,
			size_bytes: 0,
			flags: 0,
			reserved: 0,
		}
	}
}

/// 只读切片：`ptr` 由 Core 持有，在对应 lease 释放前有效且只读。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CbSlice {
	pub ptr: *const u8,
	pub len: u64,
}

impl Default for CbSlice {
	fn default() -> Self {
		Self {
			ptr: std::ptr::null(),
			len: 0,
		}
	}
}

type InstanceMap = HashMap<u64, Arc<DataPlaneEntry>>;

/// 一个已注册实例的数据面状态。
pub struct DataPlaneEntry {
	core: Arc<Core>,
	shutting_down: AtomicBool,
	in_flight: AtomicUsize,
	done_cv: Condvar,
	done_lock: Mutex<()>,
	active_leases: Mutex<HashMap<u64, ActiveLease>>,
}

struct ActiveLease {
	path: PathBuf,
	path_cstr: CString,
	size_bytes: u64,
	slice_buffers: Vec<Box<[u8]>>,
}

impl DataPlaneEntry {
	fn new(core: Arc<Core>) -> Self {
		Self {
			core,
			shutting_down: AtomicBool::new(false),
			in_flight: AtomicUsize::new(0),
			done_cv: Condvar::new(),
			done_lock: Mutex::new(()),
			active_leases: Mutex::new(HashMap::new()),
		}
	}
}

/// 进程全局实例注册表（按 `CoreConfig.instance_id` 寻址）。
pub struct InstanceRegistry;

impl InstanceRegistry {
	fn instances() -> &'static Mutex<InstanceMap> {
		static INSTANCES: LazyLock<Mutex<InstanceMap>> =
			LazyLock::new(|| Mutex::new(HashMap::new()));
		&INSTANCES
	}

	fn reservations() -> &'static Mutex<HashSet<u64>> {
		static RESERVATIONS: LazyLock<Mutex<HashSet<u64>>> =
			LazyLock::new(|| Mutex::new(HashSet::new()));
		&RESERVATIONS
	}
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
	mutex
		.lock()
		.unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 为即将构造的 `Core` 预占 `instance_id`；重复（已注册或已预占）→
/// `InvalidArgument`。
pub(crate) fn reserve_instance(instance_id: u64) -> Result<(), CoreError> {
	let reservations = InstanceRegistry::reservations();
	let mut reservations = lock(reservations);
	{
		let instances = lock(InstanceRegistry::instances());
		if instances.contains_key(&instance_id) {
			return Err(CoreError::InvalidArgument {
				reason: format!("instance_id {instance_id} is already registered"),
			});
		}
	}
	if !reservations.insert(instance_id) {
		return Err(CoreError::InvalidArgument {
			reason: format!("instance_id {instance_id} is already being created"),
		});
	}
	Ok(())
}

/// 撤回尚未注册的预占（`CoreClient::new` 失败路径）。
pub(crate) fn cancel_reservation(instance_id: u64) {
	lock(InstanceRegistry::reservations()).remove(&instance_id);
}

/// 注册一个已成功构造的 `Core`；重复 id 返回 `InvalidArgument`。
pub fn register_instance(instance_id: u64, core: Arc<Core>) -> Result<(), CoreError> {
	let reservations = InstanceRegistry::reservations();
	let mut reservations = lock(reservations);
	let mut instances = lock(InstanceRegistry::instances());
	if instances.contains_key(&instance_id) {
		return Err(CoreError::InvalidArgument {
			reason: format!("instance_id {instance_id} is already registered"),
		});
	}
	reservations.remove(&instance_id);
	instances.insert(instance_id, Arc::new(DataPlaneEntry::new(core)));
	Ok(())
}

/// 有界关闭：置 `shutting_down` → 等 `in_flight == 0` → 移出注册表并释放全部租约。
pub fn unregister_instance(instance_id: u64) {
	let entry = {
		let instances = lock(InstanceRegistry::instances());
		instances.get(&instance_id).cloned()
	};
	let Some(entry) = entry else {
		return;
	};
	entry.shutting_down.store(true, Ordering::Release);
	{
		let mut ready = lock(&entry.done_lock);
		while entry.in_flight.load(Ordering::Acquire) != 0 {
			ready = entry
				.done_cv
				.wait(ready)
				.unwrap_or_else(|poisoned| poisoned.into_inner());
		}
	}
	{
		let mut instances = lock(InstanceRegistry::instances());
		instances.remove(&instance_id);
	}
	let leases = {
		let mut active = lock(&entry.active_leases);
		std::mem::take(&mut *active)
	};
	// 宿主在 release/shutdown 之后不得再使用 path/slice 指针；此处统一释放。
	drop(leases);
}

/// 一次数据面调用的在途凭证：`Drop` 时递减 `in_flight` 并在归零时唤醒关闭方。
struct InFlightEntry {
	entry: Arc<DataPlaneEntry>,
}

impl Drop for InFlightEntry {
	fn drop(&mut self) {
		if self.entry.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
			let _ready = lock(&self.entry.done_lock);
			self.entry.done_cv.notify_all();
		}
	}
}

fn enter(instance_id: u64) -> Result<InFlightEntry, i32> {
	let instances = lock(InstanceRegistry::instances());
	let Some(entry) = instances.get(&instance_id).cloned() else {
		return Err(CB_DATA_E_INVALID_INSTANCE);
	};
	if entry.shutting_down.load(Ordering::Acquire) {
		return Err(CB_DATA_E_SHUTDOWN);
	}
	entry.in_flight.fetch_add(1, Ordering::AcqRel);
	drop(instances);
	Ok(InFlightEntry { entry })
}

/// `CoreError` → C 状态码的唯一投影（经 `CoreError::code()` 的 29 个稳定错误码）。
fn status_from_api_error(error: &ApiError) -> i32 {
	use cb_core::api::CoreErrorCode as ApiCode;
	match error.code() {
		ApiCode::InvalidArgument => CB_DATA_E_INVALID_ARGUMENT,
		ApiCode::NotFound | ApiCode::ProfileNotFound => CB_DATA_E_NOT_FOUND,
		ApiCode::ProfileAlreadyExists => CB_DATA_E_INVALID_ARGUMENT,
		ApiCode::ProfileLocked | ApiCode::Busy => CB_DATA_E_BUSY,
		ApiCode::InvalidCredentials | ApiCode::WeakPassword => CB_DATA_E_INVALID_ARGUMENT,
		ApiCode::RecoveryKeyRequired | ApiCode::RecoveryKeyInvalid => CB_DATA_E_INVALID_ARGUMENT,
		ApiCode::KeyStoreFailure => CB_DATA_E_IO,
		ApiCode::DeviceKeyInvalid | ApiCode::DeviceKeyMissing => CB_DATA_E_INVALID_ARGUMENT,
		ApiCode::ItemNotFound | ApiCode::RepresentationNotFound => CB_DATA_E_NOT_FOUND,
		ApiCode::BlobNotFound => CB_DATA_E_NOT_FOUND,
		ApiCode::IngestLeaseInvalid => CB_DATA_E_INVALID_LEASE,
		ApiCode::NotReady | ApiCode::BlobIncomplete => CB_DATA_E_NOT_READY,
		ApiCode::TooLarge | ApiCode::SoftLimitExceeded => CB_DATA_E_TOO_LARGE,
		ApiCode::PolicyDenied => CB_DATA_E_INVALID_ARGUMENT,
		ApiCode::ShuttingDown => CB_DATA_E_SHUTDOWN,
		ApiCode::CorruptData => CB_DATA_E_INTERNAL,
		ApiCode::Io => CB_DATA_E_IO,
		ApiCode::Internal => CB_DATA_E_INTERNAL,
		ApiCode::Unsupported | ApiCode::VersionIncompatible => CB_DATA_E_UNSUPPORTED,
		ApiCode::InvalidPairTicket => CB_DATA_E_INVALID_ARGUMENT,
	}
}

impl CbBlobReceipt {
	fn from_receipt(receipt: BlobReceipt) -> Self {
		Self {
			lease_id: receipt.lease_id,
			blake3: receipt.blake3,
			size_bytes: receipt.size_bytes,
			durable: u8::from(receipt.durable),
			reserved: [0; 7],
		}
	}
}

fn ffi_guard(run: impl FnOnce() -> i32) -> i32 {
	catch_unwind(AssertUnwindSafe(run)).unwrap_or(CB_DATA_E_INTERNAL)
}

/// 读取 `[offset, offset + len)` 到稳定的堆缓冲区；`len == 0` 返回空切片。
fn read_range(path: &Path, offset: u64, len: u64) -> Result<Box<[u8]>, i32> {
	if len == 0 {
		return Ok(Box::default());
	}
	let len_usize = usize::try_from(len).map_err(|_| CB_DATA_E_SLICE_TOO_LARGE)?;
	let mut buffer: Vec<u8> = Vec::new();
	if buffer.try_reserve_exact(len_usize).is_err() {
		return Err(CB_DATA_E_SLICE_TOO_LARGE);
	}
	buffer.resize(len_usize, 0);
	let mut file = File::open(path).map_err(|_| CB_DATA_E_IO)?;
	file.seek(SeekFrom::Start(offset))
		.map_err(|_| CB_DATA_E_IO)?;
	file.read_exact(&mut buffer).map_err(|_| CB_DATA_E_IO)?;
	Ok(buffer.into_boxed_slice())
}

/// # Safety
///
/// `data` 必须在调用期间指向 `len` 个可读字节（`len == 0` 时可为空）；`out` 必须指向
/// 一个可写的 `CbBlobReceipt` 或被约定为 `NULL`。
unsafe fn ingest_bytes_inner(
	instance_id: u64,
	data: *const u8,
	len: u64,
	flags: u32,
	out: *mut CbBlobReceipt,
) -> i32 {
	if out.is_null() || flags != 0 || (data.is_null() && len > 0) {
		return CB_DATA_E_INVALID_ARGUMENT;
	}
	if len > CB_DATA_MAX_INGEST_BYTES {
		return CB_DATA_E_TOO_LARGE;
	}
	let Ok(len_usize) = usize::try_from(len) else {
		return CB_DATA_E_TOO_LARGE;
	};
	let payload: &[u8] = if len_usize == 0 {
		&[]
	} else {
		// SAFETY: 宿主保证 data 在调用期间有效（§4.6.2）。
		unsafe { std::slice::from_raw_parts(data, len_usize) }
	};
	let flight = match enter(instance_id) {
		Ok(flight) => flight,
		Err(status) => return status,
	};
	let receipt = match flight.entry.core.ingest_bytes(payload) {
		Ok(receipt) => receipt,
		Err(error) => return status_from_api_error(&error),
	};
	// SAFETY: out 已判非空，且由调用方提供对齐的 CbBlobReceipt。
	unsafe { out.write(CbBlobReceipt::from_receipt(receipt)) };
	CB_DATA_OK
}

/// # Safety
///
/// `path_utf8` 必须在调用期间指向 `path_len` 个 UTF-8 字节；`out` 为 `NULL` 或
/// 可写的 `CbBlobReceipt`。
unsafe fn ingest_file_inner(
	instance_id: u64,
	path_utf8: *const c_char,
	path_len: u64,
	flags: u32,
	out: *mut CbBlobReceipt,
) -> i32 {
	if out.is_null() || path_utf8.is_null() || flags != 0 || path_len == 0 {
		return CB_DATA_E_INVALID_ARGUMENT;
	}
	if path_len > CB_DATA_MAX_PATH_BYTES {
		return CB_DATA_E_INVALID_ARGUMENT;
	}
	let Ok(path_len_usize) = usize::try_from(path_len) else {
		return CB_DATA_E_INVALID_ARGUMENT;
	};
	// SAFETY: 宿主保证 path_utf8 在调用期间有效且可读 path_len 字节。
	let bytes = unsafe { std::slice::from_raw_parts(path_utf8.cast::<u8>(), path_len_usize) };
	let Ok(path_str) = std::str::from_utf8(bytes) else {
		return CB_DATA_E_INVALID_ARGUMENT;
	};
	let path = Path::new(path_str);
	let flight = match enter(instance_id) {
		Ok(flight) => flight,
		Err(status) => return status,
	};
	let receipt = match flight.entry.core.ingest_file(path) {
		Ok(receipt) => receipt,
		Err(error) => return status_from_api_error(&error),
	};
	// SAFETY: out 已判非空，且由调用方提供对齐的 CbBlobReceipt。
	unsafe { out.write(CbBlobReceipt::from_receipt(receipt)) };
	CB_DATA_OK
}

/// # Safety
///
/// `blake3` 必须在调用期间指向 32 个字节；`out` 为 `NULL` 或可写的 `CbBlobLease`。
unsafe fn open_blob_path_inner(
	instance_id: u64,
	blake3: *const u8,
	flags: u32,
	out: *mut CbBlobLease,
) -> i32 {
	if out.is_null() || blake3.is_null() {
		return CB_DATA_E_INVALID_ARGUMENT;
	}
	let kind = match flags {
		CB_DATA_OPEN_DEFAULT => BlobOpenKind::Default,
		CB_DATA_OPEN_PREVIEW => BlobOpenKind::Preview,
		_ => return CB_DATA_E_INVALID_ARGUMENT,
	};
	let mut hash = [0u8; 32];
	// SAFETY: 宿主保证 blake3 在调用期间指向 32 个可读字节。
	unsafe { std::ptr::copy_nonoverlapping(blake3, hash.as_mut_ptr(), hash.len()) };
	let flight = match enter(instance_id) {
		Ok(flight) => flight,
		Err(status) => return status,
	};
	let info = match flight.entry.core.open_blob_path(hash, kind) {
		Ok(info) => info,
		Err(error) => return status_from_api_error(&error),
	};
	let Some(path_str) = info.path.to_str() else {
		flight.entry.core.release_lease(info.lease_id);
		return CB_DATA_E_INTERNAL;
	};
	let Ok(path_cstr) = CString::new(path_str) else {
		flight.entry.core.release_lease(info.lease_id);
		return CB_DATA_E_INVALID_ARGUMENT;
	};
	let Ok(path_len) = u64::try_from(path_str.len()) else {
		flight.entry.core.release_lease(info.lease_id);
		return CB_DATA_E_TOO_LARGE;
	};
	let lease = ActiveLease {
		path: info.path.clone(),
		path_cstr,
		size_bytes: info.size_bytes,
		slice_buffers: Vec::new(),
	};
	let path_ptr = lease.path_cstr.as_ptr();
	let mut active = lock(&flight.entry.active_leases);
	if active.contains_key(&info.lease_id) {
		drop(active);
		flight.entry.core.release_lease(info.lease_id);
		return CB_DATA_E_INTERNAL;
	}
	active.insert(info.lease_id, lease);
	drop(active);
	// SAFETY: out 已判非空，且由调用方提供对齐的 CbBlobLease。
	unsafe {
		out.write(CbBlobLease {
			lease_id: info.lease_id,
			path_utf8: path_ptr,
			path_len,
			size_bytes: info.size_bytes,
			flags: 0,
			reserved: 0,
		})
	};
	CB_DATA_OK
}

/// # Safety
///
/// `out` 为 `NULL` 或可写的 `CbSlice`；`lease_id` 必须来自同一实例的
/// `cb_data_open_blob_path`。
unsafe fn read_slice_inner(
	instance_id: u64,
	lease_id: u64,
	offset: u64,
	len: u64,
	out: *mut CbSlice,
) -> i32 {
	if out.is_null() {
		return CB_DATA_E_INVALID_ARGUMENT;
	}
	if len > CB_DATA_MAX_SLICE_MAP_BYTES {
		return CB_DATA_E_SLICE_TOO_LARGE;
	}
	let Some(end) = offset.checked_add(len) else {
		return CB_DATA_E_INVALID_ARGUMENT;
	};
	let flight = match enter(instance_id) {
		Ok(flight) => flight,
		Err(status) => return status,
	};
	let mut active = lock(&flight.entry.active_leases);
	let Some(lease) = active.get_mut(&lease_id) else {
		return CB_DATA_E_INVALID_LEASE;
	};
	if end > lease.size_bytes {
		return CB_DATA_E_INVALID_ARGUMENT;
	}
	let buffer = match read_range(&lease.path, offset, len) {
		Ok(buffer) => buffer,
		Err(status) => return status,
	};
	let ptr = buffer.as_ptr();
	lease.slice_buffers.push(buffer);
	drop(active);
	// SAFETY: out 已判非空，且由调用方提供对齐的 CbSlice。
	unsafe {
		out.write(CbSlice { ptr, len });
	}
	CB_DATA_OK
}

/// 释放读取或摄入租约；幂等，未知租约返回 `CB_DATA_OK`。
fn release_lease_inner(instance_id: u64, lease_id: u64) -> i32 {
	let flight = match enter(instance_id) {
		Ok(flight) => flight,
		Err(status) => return status,
	};
	let removed = {
		let mut active = lock(&flight.entry.active_leases);
		active.remove(&lease_id)
	};
	// 先失效本侧的 path/slice 指针，再让 Core 回收租约。
	drop(removed);
	flight.entry.core.release_lease(lease_id);
	CB_DATA_OK
}

/// 摄入一段原始字节到 Core CAS，返回摄入租约回执。
///
/// # Safety
///
/// 调用方保证 `data` 在调用期间有效且 `out` 非空、对齐（契约见 `cb_data.h`）。
#[no_mangle]
pub unsafe extern "C" fn cb_data_ingest_bytes(
	instance_id: u64,
	data: *const u8,
	len: u64,
	flags: u32,
	out: *mut CbBlobReceipt,
) -> i32 {
	ffi_guard(|| unsafe { ingest_bytes_inner(instance_id, data, len, flags, out) })
}

/// 摄入一个本地常规文件到 Core CAS，返回摄入租约回执。
///
/// # Safety
///
/// 调用方保证 `path_utf8` 在调用期间有效且 `out` 非空、对齐（契约见 `cb_data.h`）。
#[no_mangle]
pub unsafe extern "C" fn cb_data_ingest_file(
	instance_id: u64,
	path_utf8: *const c_char,
	path_len: u64,
	flags: u32,
	out: *mut CbBlobReceipt,
) -> i32 {
	ffi_guard(|| unsafe { ingest_file_inner(instance_id, path_utf8, path_len, flags, out) })
}

/// 为已就绪 Blob（或 `CB_DATA_OPEN_PREVIEW` 缩略图）打开只读路径租约。
///
/// # Safety
///
/// 调用方保证 `blake3` 指向 32 字节且 `out` 非空、对齐（契约见 `cb_data.h`）。
#[no_mangle]
pub unsafe extern "C" fn cb_data_open_blob_path(
	instance_id: u64,
	blake3: *const u8,
	flags: u32,
	out: *mut CbBlobLease,
) -> i32 {
	ffi_guard(|| unsafe { open_blob_path_inner(instance_id, blake3, flags, out) })
}

/// 在读取租约内返回 `[offset, offset + len)` 的只读切片。
///
/// # Safety
///
/// 调用方保证 `out` 非空、对齐，且 `lease_id` 来自同一实例的 open 调用。
#[no_mangle]
pub unsafe extern "C" fn cb_data_read_slice(
	instance_id: u64,
	lease_id: u64,
	offset: u64,
	len: u64,
	out: *mut CbSlice,
) -> i32 {
	ffi_guard(|| unsafe { read_slice_inner(instance_id, lease_id, offset, len, out) })
}

/// 释放读取或摄入租约；幂等。
#[no_mangle]
pub extern "C" fn cb_data_release_lease(instance_id: u64, lease_id: u64) -> i32 {
	ffi_guard(|| release_lease_inner(instance_id, lease_id))
}
