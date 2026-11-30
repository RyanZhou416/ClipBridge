//! 世代句柄表（§4.8.4）：把 C ABI 句柄从“导出的堆指针地址”换成**不透明整数**。
//!
//! # 编码
//!
//! `handle = (index << 32) | generation`（[`Handle`] / C 侧 `cb_handle`），其中
//! `generation` 从 1 开始，因此 **`CB_HANDLE_INVALID = 0` 永不由 [`register`] 产生**。
//!
//! # 为什么不会再 UB
//!
//! 1. **槽位释放时 `generation += 1`**，于是所有旧句柄（含 double-free 场景）自动失效：
//!    任何入口拿到旧句柄都只会命中 `CORE_SHUTTING_DOWN`，**不解引用任何内存**；
//! 2. 槽位里的核心实例由 `Arc` 持有：入口先 `Arc::clone` 再离开读锁，因此即使另一个
//!    线程同时 `cb_shutdown`，本次调用持有的内存依然存活（生命周期由 `Arc` 决定，
//!    不是由 C 侧指针决定）；
//! 3. 表本身是进程级 `OnceLock<RwLock<..>>`；同一句柄可被多线程并发调用（§4.8.2），
//!    不再有“单线程串行调用”的隐式契约，也不再需要 `busy` 重入标记。
//!
//! 旧的“`Box::into_raw` + 故意泄漏换安全”实现已删除：本模块**没有**任何
//! `Box::from_raw` / `Box::into_raw`，句柄不再与堆地址产生关系。
//!
//! # 与 `cb_core` 的关系
//!
//! 本模块只做“生命周期 + 身份”封装，不持有业务状态。`instance_id` / `event_seq`
//! 是 §4.8.1 要求的**实例身份**，属于 C ABI 边界职责（每次 `cb_init` 都不同）。

use cb_core::api::{Core, CoreEventSink};
use std::collections::hash_map::RandomState;
use std::ffi::CString;
use std::hash::{BuildHasher, Hasher};
use std::os::raw::{c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

/// 世代句柄：`(index << 32) | generation`（§4.8.4）。
pub type Handle = u64;

/// C ABI 侧的名字，对应头文件 `typedef uint64_t cb_handle;`。
///
/// 刻意保留 C 的命名风格：审计时可以逐行比对 `platforms/*/include/clipbridge_core.h`。
#[allow(non_camel_case_types)]
pub type cb_handle = Handle;

/// 恒非法的句柄：任何入口收到它都返回 `CORE_SHUTTING_DOWN` 的 envelope。
pub const CB_HANDLE_INVALID: cb_handle = 0;

/// `generation` 占低 32 bit，`index` 占高 32 bit。
const INDEX_SHIFT: u32 = 32;

/// 低 32 bit 掩码。
const GENERATION_MASK: cb_handle = (1 << INDEX_SHIFT) - 1;

/// 拆/装句柄编码。
#[inline]
fn pack(index: u32, generation: u32) -> cb_handle {
	(cb_handle::from(index) << INDEX_SHIFT) | cb_handle::from(generation)
}

/// 拆分句柄编码为 `(index, generation)`。
#[inline]
fn unpack(h: cb_handle) -> (usize, u32) {
	((h >> INDEX_SHIFT) as usize, (h & GENERATION_MASK) as u32)
}

/// 一个槽位存活期间的核心实例 + 实例身份。
///
/// `alive` 只在 [`take`] 内（持有写锁时）置 `false`，因此 [`resolve`] 读到的
/// `true` 意味着“本次调用至少能安全拿到 `Arc`”。
pub(crate) struct CoreHandle {
	core: Core,
	/// 本次 `cb_init` 的实例标识（§4.8.1）：外壳持久化它，不一致就丢弃本地投影。
	instance_id: String,
	/// 事件序号水位：与 [`FfiSink`] 共享，记录已转发给外壳的事件条数。
	event_seq: Arc<AtomicU64>,
	alive: AtomicBool,
}

impl CoreHandle {
	/// 核心实例；只在 [`enter`] / [`resolve`] 成功之后调用。
	pub(crate) fn core(&self) -> &Core {
		&self.core
	}

	/// 本次实例的 `instance_id`（UUIDv4 文本）。
	pub(crate) fn instance_id(&self) -> &str {
		&self.instance_id
	}

	/// 已转发事件条数（单调递增）。
	pub(crate) fn event_seq(&self) -> u64 {
		self.event_seq.load(Ordering::Acquire)
	}
}

/// 世代句柄表的一个槽位。`entry == None` 表示空闲，但 `generation` 必须保留：
/// 丢弃它会让“索引复用 + 世代归零”重新打开 ABA 窗口。
struct Slot {
	generation: u32,
	entry: Option<Arc<CoreHandle>>,
}

struct HandleTable {
	slots: RwLock<Vec<Slot>>,
}

/// 进程级句柄表。`cb_init` 分配、`cb_shutdown` 释放，二者都只经由本模块。
static TABLE: OnceLock<HandleTable> = OnceLock::new();

fn table() -> &'static HandleTable {
	TABLE.get_or_init(|| HandleTable {
		slots: RwLock::new(Vec::new()),
	})
}

/// 锁中毒时继续使用内部数据而不是 panic：C ABI 边界不允许 panic（§4.8.4 规则 3）。
fn read_slots() -> std::sync::RwLockReadGuard<'static, Vec<Slot>> {
	table().slots.read().unwrap_or_else(|e| e.into_inner())
}

fn write_slots() -> std::sync::RwLockWriteGuard<'static, Vec<Slot>> {
	table().slots.write().unwrap_or_else(|e| e.into_inner())
}

/// 为一次 `cb_init` 分配句柄（§4.8.4 规则 1）。
///
/// 优先复用空闲槽位（`generation` 已经是新值），否则追加新槽位（`generation = 1`）。
/// 同时返回本次实例的 `instance_id`（§4.8.1），供 `cb_init` 的 envelope 直接使用。
pub(crate) fn register(
	core: Core,
	event_seq: Arc<AtomicU64>,
) -> anyhow::Result<(cb_handle, String)> {
	let instance_id = new_instance_id();
	let entry = Arc::new(CoreHandle {
		core,
		instance_id: instance_id.clone(),
		event_seq,
		alive: AtomicBool::new(true),
	});

	let mut slots = write_slots();
	let index = if let Some(free) = slots.iter().position(|s| s.entry.is_none()) {
		free
	} else {
		slots.push(Slot {
			generation: 1,
			entry: None,
		});
		slots.len() - 1
	};
	if index > u32::MAX as usize {
		anyhow::bail!("core handle table exhausted");
	}
	let index_u32 = index as u32;
	let generation = slots[index].generation;
	slots[index].entry = Some(entry);
	Ok((pack(index_u32, generation), instance_id))
}

/// 解析句柄并**保活**：成功返回的 `Arc` 保证调用期间核心实例不被释放。
fn resolve(h: cb_handle) -> Option<Arc<CoreHandle>> {
	if h == CB_HANDLE_INVALID {
		return None;
	}
	let (index, generation) = unpack(h);
	let slots = read_slots();
	let slot = slots.get(index)?;
	// 世代不匹配 = 槽位已被释放并（可能）复用 → 旧句柄，绝不解引用。
	if slot.generation != generation {
		return None;
	}
	let entry = slot.entry.as_ref()?;
	if !entry.alive.load(Ordering::Acquire) {
		return None;
	}
	Some(Arc::clone(entry))
}

/// 所有带句柄入口的第一步（§4.8.4 规则 3）：空 / 失效 / 已关闭 → `CORE_SHUTTING_DOWN`。
///
/// 这里的错误类型是 [`HandleError`]，由 [`crate::errors::error_code`] 映射为
/// `CORE_SHUTTING_DOWN`；**不 panic**、**不解引用任何已释放内存**。
pub(crate) fn enter(h: cb_handle) -> anyhow::Result<Arc<CoreHandle>> {
	resolve(h).ok_or_else(|| anyhow::Error::new(HandleError::ShuttingDown))
}

/// 摘除槽位（`generation += 1`）并标记实例已关闭。
///
/// 返回 `None` 表示该句柄本来就无效/已释放 —— 调用方按幂等语义处理（§4.8.4 规则 4）。
fn take(h: cb_handle) -> Option<Arc<CoreHandle>> {
	if h == CB_HANDLE_INVALID {
		return None;
	}
	let (index, generation) = unpack(h);
	let mut slots = write_slots();
	let slot = slots.get_mut(index)?;
	if slot.generation != generation {
		return None;
	}
	let entry = slot.entry.take()?;
	// 顺序很重要：先让入口看得见的 `alive` 失效，再释放槽位（generation+1）。
	entry.alive.store(false, Ordering::Release);
	let mut next = slot.generation.wrapping_add(1);
	if next == 0 {
		// 世代回绕时跳过 0：0 世代会让 `index == 0` 的句柄与 `CB_HANDLE_INVALID` 撞车。
		next = 1;
	}
	slot.generation = next;
	Some(entry)
}

/// 幂等关闭（§4.8.4 规则 4）：第一次真正关闭并释放槽位，之后返回 `false`（仍算成功）。
///
/// 返回是否由本次调用真正执行了关闭，供 `cb_shutdown` 的 envelope 记录诊断字段；
/// 对 C 侧而言两种情形都是成功。
pub(crate) fn shutdown(h: cb_handle) -> bool {
	let Some(entry) = take(h) else {
		return false;
	};
	// `Arc` 让“正在被其他线程调用的同一实例”依然有效；真正的停机由 `cb_core` 判态。
	entry.core.shutdown();
	true
}

/// 壳侧提供的事件回调函数原型（§4.8.5 单入口）。
pub type OnEventFn = extern "C" fn(json: *const c_char, user_data: *mut c_void);

/// 内部结构，用于将 FFI 回调和用户数据转发给核心层。
pub(crate) struct FfiSink {
	pub(crate) cb: OnEventFn,
	pub(crate) user: *mut c_void,
	/// 与 [`CoreHandle`] 共享的事件水位（§4.8.1 的 `event_seq`）。
	pub(crate) event_seq: Arc<AtomicU64>,
}

// function pointer + raw pointer：我们保证只“转发调用”，线程安全由壳侧处理
unsafe impl Send for FfiSink {}
unsafe impl Sync for FfiSink {}

impl CoreEventSink for FfiSink {
	fn emit(&self, event_json: String) {
		let Ok(cstr) = CString::new(event_json) else {
			return;
		};
		// 先计数再回调：`event_seq` 表达“边界已发出的事件条数”，与 §4.5.6 的
		// `seq` 口径一致（目标态由事件泵直接给出，见 t17）。
		self.event_seq.fetch_add(1, Ordering::AcqRel);
		(self.cb)(cstr.as_ptr(), self.user);
		// cstr 释放后指针失效；壳侧必须在回调里拷贝
	}
}

/// FFI 句柄生命周期错误；[`crate::errors::error_code`] 会把它映射为 `CORE_SHUTTING_DOWN`。
#[derive(Debug)]
pub(crate) enum HandleError {
	/// 句柄为 0 / 世代已失效 / 槽位已释放（即“不可用”，不区分原因，避免泄露内部状态）。
	ShuttingDown,
}

impl std::fmt::Display for HandleError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			HandleError::ShuttingDown => write!(f, "core handle is invalid or has been shut down"),
		}
	}
}

impl std::error::Error for HandleError {}

/// 生成一次 `cb_init` 专属的 `instance_id`（§4.8.1）。
///
/// 128 bit 随机性来自 [`RandomState`]（OS 熵播种）+ 单调计数 + 时间戳，再按
/// UUIDv4 的位布局格式化，因此与 `uuid::Uuid::new_v4()` 的语义等价：不可预测、
/// 每次不同、可被 C#/Swift 的 `Guid`/`UUID` 解析。
///
/// 之所以不直接用 `uuid` crate：本 crate 的 `Cargo.toml` 不在本次改动范围
/// （只允许改 `src/`），而 `cb_core` 也未暴露 `new_uuid` 公开助手。
/// TODO(t15 L0 能力层): 换成唯一实现 `cb_core::api::ids::new_uuid_v4()`。
fn new_instance_id() -> String {
	static TICK: AtomicU64 = AtomicU64::new(0);

	let mut hi = RandomState::new().build_hasher();
	hi.write_u64(TICK.fetch_add(1, Ordering::Relaxed));
	hi.write_i64(cb_core::util::now_ms());
	let hi = hi.finish();
	let lo = RandomState::new().build_hasher().finish();

	let mut bytes = [0_u8; 16];
	bytes[..8].copy_from_slice(&hi.to_be_bytes());
	bytes[8..].copy_from_slice(&lo.to_be_bytes());
	// RFC 4122：version = 4，variant = 10xx。
	bytes[6] = (bytes[6] & 0x0f) | 0x40;
	bytes[8] = (bytes[8] & 0x3f) | 0x80;

	let mut out = String::with_capacity(36);
	for (i, b) in bytes.iter().enumerate() {
		if matches!(i, 4 | 6 | 8 | 10) {
			out.push('-');
		}
		out.push_str(&format!("{b:02x}"));
	}
	out
}

#[cfg(test)]
mod tests {
	use super::{pack, unpack, CB_HANDLE_INVALID};

	#[test]
	fn pack_unpack_roundtrip_and_invalid_is_zero() {
		assert_eq!(CB_HANDLE_INVALID, 0);
		// generation 从 1 开始：index=0 的最小合法句柄也不是 0。
		assert_ne!(pack(0, 1), CB_HANDLE_INVALID);
		let (index, generation) = unpack(pack(7, 3));
		assert_eq!(index, 7);
		assert_eq!(generation, 3);
	}

	#[test]
	fn generation_lives_in_low_32_bits() {
		assert_eq!(pack(0, 0xdead_beef), 0xdead_beef);
		assert_eq!(pack(1, 0), 1 << 32);
	}
}
