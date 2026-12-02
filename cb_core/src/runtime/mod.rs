// cb_core/src/runtime/mod.rs
//
// L3 执行体所有权与生命周期（§4.3.1 / §4.4）：`CoreRuntime` 的唯一住处。
// 目标结构：mod.rs(CoreRuntime) lifecycle.rs shutdown.rs budget.rs health.rs。
//
// t21 先落地「阻塞任务投放 + CPU 槽位」这一最小基座 —— ingest 全异步（§4.5.1）
// 需要它把 sha256/落盘搬离调用线程：
//
// - **异步任务池**：一个单 worker 的 tokio runtime，只为 `spawn_blocking` 的阻塞池
//   存在（不驱动任何核心逻辑，也不承担业务调度）；
// - **CPU 槽位**（`CpuSlots`）：限制同时进行的 CPU 密集任务数（哈希/CAS 写盘），
//   避免一连串剪贴板事件把 CPU 打满、把事件泵和 UI 线程饿死；
// - **`block_on_worker`**：给「专用维护线程内驱动异步主循环」这一既有模式
//   （`cb-durability-sync`）一个唯一入口，使 `api/` 层不再出现任何阻塞原语。
//
// t23（§4.4.8 / §4.4.9）：本文件只保留 `CoreRuntime` 基座；生命周期、六阶段关闭、
// 并发预算与 health 拆到同目录子模块，`api/mod.rs` 负责接线：
//
// - `budget.rs`    §4.4.6 本地并发/超时常量唯一出处（CPU 槽位、六阶段 deadline…）
// - `lifecycle.rs` 5 态 FSM + 并发初始化原语（`join2`/`join3`）+ 启动进度回调
// - `shutdown.rs`  六阶段编排引擎（幂等、逐阶段 deadline、可指名超时报告）
// - `health.rs`    `get_status().health` 快照模型（队列深度/丢弃计数/执行体状态）
//
// `CoreRuntime::Drop` 仍只做非阻塞收尾：有序关闭由 `runtime::shutdown::run` 主导。

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

pub(crate) mod budget;
pub(crate) mod health;
pub(crate) mod lifecycle;
pub(crate) mod shutdown;
pub(crate) mod tasks;

// CPU 槽位常量的唯一出处是 `budget.rs`；这里保留 re-export 供既有路径引用。
pub(crate) use budget::CPU_SLOTS_MAX;
// api 接线用的收口导出（避免 `api/mod.rs` 到处写 `lifecycle::`/`shutdown::` 前缀）。
pub(crate) use health::{CpuSlots as CpuSlotHealth, ExecutorHealth, ExecutorState, Health};
pub(crate) use lifecycle::{Lifecycle, Phase, PhaseEmitter, Progress};
pub(crate) use shutdown::{ShutdownAction, ShutdownConfig, ShutdownReport};
pub(crate) use tasks::CoreTasks;

// ---------------------------------------------------------------------------
// 阻塞上下文标记（t23 修正 t36 的守卫判据）
// ---------------------------------------------------------------------------
//
// 事实：tokio 的**阻塞池任务**同样会被分配 task id（`core::Task::run` 会
// `context::set_current_task_id`），所以 `tokio::task::try_id().is_some()`
// **不能**区分 “async task” 与 “spawn_blocking”。t36 的自动守卫因此会在全部
// 合法阻塞路径上误报（实测 20+ 用例，线程 `tokio-rt-worker`）。
//
// 修法：由我们控制的阻塞入口显式打标；守卫改为 opt-in（见
// `planes/store/mod.rs::debug_assert_blocking_context`），只有显式设置
// `CB_STORE_BLOCKING_GUARD=1` 时才检查“已打标或不在 runtime 里”。
thread_local! {
	static IN_BLOCKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 在“我们已知的阻塞上下文”里执行 `work`（可嵌套；退出时恢复原值）。
///
/// 目前在 [`CoreRuntime::spawn_blocking_cpu`] 的闭包里打标（ingest 哈希/CAS
/// 写盘等全部经这里）。其余 `tokio::task::spawn_blocking` 调用点属于各执行体
/// 内部，若要把严格守卫恢复成默认开启，需要逐点套上本函数（独立任务）。
pub(crate) fn mark_blocking<R>(work: impl FnOnce() -> R) -> R {
	IN_BLOCKING.with(|flag| {
		let previous = flag.replace(true);
		let result = work();
		flag.set(previous);
		result
	})
}

/// 当前线程是否在已标记的阻塞上下文里。
#[must_use]
pub(crate) fn in_blocking() -> bool {
	IN_BLOCKING.with(std::cell::Cell::get)
}

/// `AfterIngest` 隐式 GC 的**时间节流状态**（性能：见 [`budget::GC_AFTER_INGEST_MIN_INTERVAL_MS`]）。
///
/// 为什么放在 `CoreRuntime` 而不是 `api::Inner`：`Inner` 的字段数被 H5 基线锁死
/// （`H5_INNER_FIELD_BASELINE`，只减不增），而这份状态既不是能力面也不是生命周期
/// 状态——它只是执行体基座里的一颗节流计时器，谁构造 runtime 谁持有它。
///
/// 读写点只有一个：`api/ingest.rs::maybe_run_gc_after_ingest`（显式 `run_gc` 不走
/// 这里，因此永不受节流影响）。
pub(crate) struct AfterIngestGcState {
	/// 上一次**放行** AfterIngest GC 的 Unix 毫秒（`0` = 从未跑过）。
	///
	/// `0` 是“从未”的哨兵：第一次 ingest 必须立即跑一次（不能把首次也饿掉）。
	last_ms: AtomicI64,
	/// **真正发起**过多少次 AfterIngest GC（测试探针；显式 `run_gc` 不计入）。
	runs: AtomicU64,
	/// 最小间隔（毫秒；`0` = 不节流）。构造时从 [`budget`] 取一次快照。
	min_interval_ms: AtomicI64,
}

impl AfterIngestGcState {
	/// 以给定最小间隔（毫秒；`0` = 不节流）建立状态。
	pub(crate) fn new(min_interval_ms: i64) -> Self {
		Self {
			last_ms: AtomicI64::new(0),
			runs: AtomicU64::new(0),
			min_interval_ms: AtomicI64::new(min_interval_ms.max(0)),
		}
	}

	/// 尝试占用本轮 GC 窗口：返回 `true` 表示调用方**必须**执行一次 GC。
	///
	/// 并发安全：抢窗口的那次 `compare_exchange` 同时写入新的 `last_ms`，因此并发
	/// ingest 里最多一个线程会跑 GC（不会出现“两个线程各跑一遍”）。
	///
	/// 时钟：`now` 是墙上时钟（可回拨）。回拨（`now < last`）按“放行一次并重置
	/// 水位”处理——宁可多跑一次维护，也不要因为一次校时把 GC 无限期冻结。
	pub(crate) fn try_begin(&self, now_ms: i64) -> bool {
		let interval = self.min_interval_ms.load(Ordering::Relaxed);
		if interval <= 0 {
			return true;
		}
		let mut last = self.last_ms.load(Ordering::Relaxed);
		loop {
			if last != 0 && now_ms >= last && now_ms - last < interval {
				return false;
			}
			match self.last_ms.compare_exchange_weak(
				last,
				now_ms,
				Ordering::Relaxed,
				Ordering::Relaxed,
			) {
				Ok(_) => return true,
				Err(observed) => last = observed,
			}
		}
	}

	/// 记一次“已经发起”的 GC：计数的是**节流放行后进入 `run_gc` 的次数**，
	/// 不区分成功/失败（失败的那次也已经付过成本）。
	pub(crate) fn record_run(&self) {
		self.runs.fetch_add(1, Ordering::Relaxed);
	}

	/// 已发起的 AfterIngest GC 次数（**只在测试构建里读得到**：生产代码不需要
	/// 这个计数，留着它就会变成 `dead_code`）。
	#[cfg(test)]
	pub(crate) fn runs(&self) -> u64 {
		self.runs.load(Ordering::Relaxed)
	}

	/// **只给测试**：直接改最小间隔（毫秒；`0` = 不节流）。
	///
	/// 用 setter 而不是 env：`cargo test` 是单进程多线程，改 env 会让并行用例
	/// 互相污染；这里改的是本 Core 自己的快照。
	#[cfg(test)]
	pub(crate) fn set_min_interval_ms(&self, ms: i64) {
		self.min_interval_ms.store(ms.max(0), Ordering::Relaxed);
	}
}

/// Core 的执行体基座（t21：阻塞任务投放 + CPU 槽位）。
pub(crate) struct CoreRuntime {
	handle: tokio::runtime::Handle,
	/// `Option` 只为在 `Drop` 里 `take()` 出来做非阻塞 shutdown。
	rt: Option<tokio::runtime::Runtime>,
	cpu: Arc<CpuSlots>,
	/// `AfterIngest` 隐式 GC 的节流状态（唯一读写点：`api/ingest.rs`）。
	after_ingest_gc: AfterIngestGcState,
}

impl CoreRuntime {
	/// 建一个只为阻塞池存在的 runtime（1 个 worker 线程，不做业务调度）。
	pub(crate) fn new() -> anyhow::Result<Self> {
		let rt = tokio::runtime::Builder::new_multi_thread()
			.worker_threads(1)
			.enable_all()
			.build()
			.map_err(|e| anyhow::anyhow!("failed to build the core runtime: {e}"))?;
		let handle = rt.handle().clone();
		Ok(Self {
			handle,
			rt: Some(rt),
			cpu: Arc::new(CpuSlots::new(cpu_slot_count())),
			// env 只在这里读一次（每个 Core 一份快照），热路径上没有 `env::var`。
			after_ingest_gc: AfterIngestGcState::new(budget::gc_after_ingest_min_interval_ms()),
		})
	}

	/// `AfterIngest` 隐式 GC 的节流状态（只读引用；判定与计数由它自己完成）。
	pub(crate) fn after_ingest_gc(&self) -> &AfterIngestGcState {
		&self.after_ingest_gc
	}

	/// 在**CPU 槽位内**执行一个阻塞任务，返回可等待的 join 句柄。
	///
	/// 语义等价于 `tokio::task::spawn_blocking`，额外把并发数限制在
	/// [`CPU_SLOTS_MAX`]：调用方（FFI/壳线程）立即返回，哈希与落盘都在这里发生。
	pub(crate) fn spawn_blocking_cpu<F, T>(&self, work: F) -> tokio::task::JoinHandle<T>
	where
		F: FnOnce() -> T + Send + 'static,
		T: Send + 'static,
	{
		let cpu = Arc::clone(&self.cpu);
		self.handle.spawn_blocking(move || {
			let _slot = cpu.acquire();
			mark_blocking(work)
		})
	}

	/// 投递一个轻量异步任务到 Core 运行时（不占 CPU 槽位）。
	///
	/// 只用于「观察/定时」类短任务（例如 lazy-fetch 的回包诊断）；业务计算一律走
	/// [`Self::spawn_blocking_cpu`]，避免在 1 个 worker 的调度线程上做重活。
	pub(crate) fn spawn<F>(&self, task: F) -> tokio::task::JoinHandle<F::Output>
	where
		F: std::future::Future + Send + 'static,
		F::Output: Send + 'static,
	{
		self.handle.spawn(task)
	}

	/// 当前可用 CPU 槽位数（诊断用；不参与业务决策）。
	#[allow(dead_code)]
	pub(crate) fn available_cpu_slots(&self) -> usize {
		self.cpu.available()
	}

	/// 本 Core 实际建出的 CPU 槽位总数（诊断用；不参与业务决策）。
	///
	/// B5/D4：`get_status().health.cpu_slots.total` 必须报这里，而不是
	/// [`CPU_SLOTS_MAX`]（硬编码上限）。机器只有 1~2 个核时真实槽位是 1，
	/// 报 4 会让“total/available”两个字段不同源、诊断读出假的空闲度。
	pub(crate) fn total_cpu_slots(&self) -> usize {
		self.cpu.total()
	}
}

impl Drop for CoreRuntime {
	fn drop(&mut self) {
		if let Some(rt) = self.rt.take() {
			// `shutdown_background` 不等待、且允许在 async 上下文里 drop
			// （直接用 `drop(rt)` 在 tokio 任务里会 panic）。真正的有序关闭
			// 由 t23 的六阶段编排负责；这里只保证不泄漏线程。
			rt.shutdown_background();
		}
	}
}

/// 在专用维护线程内驱动一个异步主循环（目前只有 `cb-durability-sync`）。
///
/// **只能在非 async 线程调用**：内部就是 `Runtime` 的阻塞驱动。之所以包装一层，
/// 是为了把「允许阻塞」这件事收敛到 `runtime/`：`api/` 层不得出现任何阻塞原语，
/// 维护线程的入口在 `api/mod.rs` 里只调用本函数。
pub(crate) fn drive_main_loop<F>(rt: &tokio::runtime::Runtime, work: F) -> F::Output
where
	F: std::future::Future,
{
	rt.block_on(work)
}

/// 槽位数：留一个核给事件泵/壳线程，其余给哈希，上限 [`CPU_SLOTS_MAX`]。
///
/// `pub(crate)`：「真实槽位数」只有这一个出处，诊断投影（
/// `runtime().total_cpu_slots()`）与测试都从这里取，不再各自复写 clamp 公式。
pub(crate) fn cpu_slot_count() -> usize {
	std::thread::available_parallelism()
		.map_or(1, |n| n.get().saturating_sub(1))
		.clamp(1, CPU_SLOTS_MAX)
}

/// 计数型信号量：没有额外的 crate 依赖，也不需要 async 上下文。
struct CpuSlots {
	/// 建出来的槽位总数（`new` 归一化后的值；只读，不随 acquire/release 变化）。
	total: usize,
	free: Mutex<usize>,
	cv: Condvar,
}

impl CpuSlots {
	fn new(slots: usize) -> Self {
		let total = slots.max(1);
		Self {
			total,
			free: Mutex::new(total),
			cv: Condvar::new(),
		}
	}

	/// 取一个槽位；无空位时在 `cb-ingest`/阻塞池线程上等待（不占调用线程）。
	fn acquire(&self) -> CpuSlotGuard<'_> {
		let mut free = self
			.free
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		while *free == 0 {
			free = self
				.cv
				.wait(free)
				.unwrap_or_else(std::sync::PoisonError::into_inner);
		}
		*free -= 1;
		CpuSlotGuard { slots: self }
	}

	fn release(&self) {
		let mut free = self
			.free
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		*free += 1;
		self.cv.notify_one();
	}

	fn available(&self) -> usize {
		*self
			.free
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
	}

	/// 槽位总数（常量字段读；不受当前占用影响）。
	fn total(&self) -> usize {
		self.total
	}
}

/// 槽位租约：任务结束（含 panic 展开）时归还槽位。
struct CpuSlotGuard<'a> {
	slots: &'a CpuSlots,
}

impl Drop for CpuSlotGuard<'_> {
	fn drop(&mut self) {
		self.slots.release();
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn cpu_slot_count_leaves_one_core_and_is_bounded() {
		let n = cpu_slot_count();
		assert!((1..=CPU_SLOTS_MAX).contains(&n), "slots out of range: {n}");
	}

	#[test]
	fn cpu_slots_are_exclusive_and_returned_on_drop() {
		let slots = CpuSlots::new(1);
		assert_eq!(slots.available(), 1);
		{
			let _guard = slots.acquire();
			assert_eq!(slots.available(), 0);
		}
		assert_eq!(slots.available(), 1, "Drop 必须归还槽位");
	}

	/// B5/D4：`total` 是**容量**（`new` 传入的归一化值），不是当前空闲数。
	///
	/// 诊断投影 `health.cpu_slots.total` 读的就是它；旧实现写死 `CPU_SLOTS_MAX`。
	#[test]
	fn cpu_slots_report_capacity_as_total_not_free_count() {
		let slots = CpuSlots::new(3);
		assert_eq!(slots.total(), 3);
		assert_eq!(slots.available(), 3);
		let _guard = slots.acquire();
		assert_eq!(slots.available(), 2, "占用只影响 available");
		assert_eq!(slots.total(), 3, "total 是容量，不随占用变化");
		// 归一化：`0` / `1` 都至少给一个槽位（与 `new` 的 `max(1)` 语义一致）。
		assert_eq!(CpuSlots::new(0).total(), 1);
	}

	#[test]
	fn runtime_runs_blocking_work_and_reports_success() {
		let rt = CoreRuntime::new().expect("build runtime");
		let (tx, rx) = std::sync::mpsc::channel();
		// 故意做一点 CPU 工作，确认「槽位 + 阻塞池」路径可用。
		let _handle = rt.spawn_blocking_cpu(move || {
			let acc = (0..1000_u64).fold(0, u64::wrapping_add);
			let _ = tx.send(acc);
			acc
		});
		let value = rx
			.recv_timeout(std::time::Duration::from_secs(5))
			.expect("blocking task must run");
		assert_eq!(value, (0..1000_u64).fold(0, u64::wrapping_add));
	}

	/// 时间节流：一个间隔内只放行一次；满一个间隔后立刻再放行。
	#[test]
	fn after_ingest_gc_state_throttles_within_the_interval() {
		let state = AfterIngestGcState::new(1_000);
		assert!(state.try_begin(10_000), "哨兵 0：首次必须立即放行");
		assert!(!state.try_begin(10_500), "同一窗口内必须跳过");
		assert!(!state.try_begin(10_999), "差 1ms 也必须跳过");
		assert!(state.try_begin(11_000), "满一个间隔后必须放行");
		assert!(!state.try_begin(11_500));
	}

	/// `0` = 不节流：每次都放行（排障与旧行为）。
	#[test]
	fn after_ingest_gc_state_never_throttles_when_interval_is_zero() {
		let state = AfterIngestGcState::new(0);
		for now in 0..10_i64 {
			assert!(state.try_begin(now), "interval=0 时第 {now} 次必须放行");
		}
	}

	/// 计数只统计真正发起过的 GC；显式路径不会经过它。
	#[test]
	fn after_ingest_gc_state_counts_runs() {
		let state = AfterIngestGcState::new(1_000);
		assert_eq!(state.runs(), 0);
		for _ in 0..3 {
			state.record_run();
		}
		assert_eq!(state.runs(), 3);
	}

	/// 墙上时钟回拨：放行一次并重置水位，绝不无限期冻结维护。
	#[test]
	fn after_ingest_gc_state_allows_once_after_clock_rollback() {
		let state = AfterIngestGcState::new(1_000);
		assert!(state.try_begin(60_000));
		assert!(!state.try_begin(60_500));
		assert!(state.try_begin(100), "回拨必须放行一次");
		assert!(!state.try_begin(200), "回拨后水位已重置，仍受间隔约束");
	}

	/// 并发：同一时刻只有**一个**线程能抢到窗口（否则节流退化成“叠着跑”）。
	#[test]
	fn after_ingest_gc_state_lets_exactly_one_thread_win() {
		use std::sync::atomic::AtomicUsize;

		let state = Arc::new(AfterIngestGcState::new(1_000));
		let winners = Arc::new(AtomicUsize::new(0));
		let mut handles = Vec::new();
		for _ in 0..8 {
			let state = Arc::clone(&state);
			let winners = Arc::clone(&winners);
			handles.push(std::thread::spawn(move || {
				if state.try_begin(5_000) {
					winners.fetch_add(1, Ordering::Relaxed);
				}
			}));
		}
		for handle in handles {
			handle.join().expect("throttle contender must not panic");
		}
		assert_eq!(winners.load(Ordering::Relaxed), 1, "抢窗口只能有一个赢家");
	}
}
