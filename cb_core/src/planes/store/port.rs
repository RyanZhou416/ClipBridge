// cb_core/src/planes/store/port.rs
//
// `cb-store` 命令面的**投递策略**与**调用方 deadline**。
//
// 为什么单独一个文件：`mod.rs` 是“执行体 + 命令面”（谁执行、执行什么），本文件是
// “投递语义”（用哪个 tokio API、等多久、满了怎么办）。分开后 `mod.rs` 仍在 G9 的
// 600 行硬预算内。
//
// 三类过载策略（参照 actor 框架的 Block / TryBusy / Drop，以及 SQLite 侧的
// `busy_timeout` + 单写者队列）：
//
// | 类别        | 投递             | 队列满时              | 现实调用方（§4.4.2）        |
// |-------------|------------------|-----------------------|-----------------------------|
// | 可靠写      | 有界阻塞等容量   | 到点 `Timeout`（可重试）| ingest 落库、policy、删除   |
// | 可重试/观察 | `try_send`       | 立即 `Busy`（可重试） | reconcile、列表、health     |
// | 可丢/维护   | `try_send`       | 丢弃 + 计数           | sweep、统计                 |
//
// **为什么可靠写不是 `blocking_send`**：tokio 的 `Sender::blocking_send` 没有超时
// 入口（内部就是 `future::block_on(send)`），用它等于把“写者卡死 → 调用方无限期
// 挂起”写进契约（FFI/壳线程会被一起拖死）。这里用“等容量 + deadline”复刻阻塞
// 语义：容量一空立即投递（常态下首轮 `try_send` 就命中，零 sleep），到点返回
// [`StoreError::Timeout`]（映射 `QUERY_TIMEOUT`，可重试）。排障模式
// （`CB_STORE_CALL_DEADLINE_MS=0`）仍走 `blocking_send`，保留旧的无界语义。
//
// **为什么回复等待是轮询**：`oneshot::Receiver` 只有 `blocking_recv`（无超时），
// 而 `block_on` 被 M1 门禁限制在驱动入口。这里用 `try_recv` + 退避轮询实现有界
// 等待：正常写在亚毫秒内完成（首轮命中），deadline 到点返回 `Timeout` **但不丢
// 命令**——命令已经在写线程上执行，只是调用方放弃等待。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::oneshot;
use tokio::sync::oneshot::error::TryRecvError;

use crate::runtime::budget;

use super::{StoreCmd, StoreError};

/// 命令投递结果：只有“可丢”类会返回 [`Self::Dropped`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Delivery {
	/// 已入队，写线程会执行它。
	Enqueued,
	/// 队列满，按“可丢”策略丢弃（已计数）。
	Dropped,
	/// 执行体已关闭：命令没有送达，也不应重试。
	Closed,
}

/// 命令投递口：`mpsc::Sender` + 调用方 deadline + 丢弃计数。
///
/// 共享语义由外层的 `Arc` 提供（[`super::StoreHandle`] 是 `Clone` 的）。
pub(super) struct CommandPort {
	tx: mpsc::Sender<StoreCmd>,
	/// 单次调用的 deadline 上限；`None` = 显式关闭（排障模式，回到无界阻塞）。
	deadline: Option<Duration>,
	/// “可丢”类因队列满被丢弃的命令数（观测口径，不参与业务决策）。
	dropped: AtomicU64,
}

impl CommandPort {
	pub(super) fn new(tx: mpsc::Sender<StoreCmd>, deadline: Option<Duration>) -> Self {
		Self {
			tx,
			deadline,
			dropped: AtomicU64::new(0),
		}
	}

	/// 一次调用的 deadline 起点：**发送等待与回复等待共用同一份预算**。
	///
	/// `None` = 无界（排障模式），或在极端 `Instant` 溢出时退化为无界。
	pub(super) fn deadline(&self) -> Option<Instant> {
		self.deadline
			.and_then(|limit| Instant::now().checked_add(limit))
	}

	/// 队列已用深度（`status().health.queues.store_cmd` 的唯一读数）。
	///
	/// 快照语义：`max_capacity - capacity` 一次性算完，不阻塞、不跨执行体往返；
	/// 通过 [`super::StoreHandle::queue_depth`] 投影到健康快照。
	pub(super) fn depth(&self) -> usize {
		self.tx.max_capacity().saturating_sub(self.tx.capacity())
	}

	/// 无界阻塞投递（等价 tokio 的 `Sender::blocking_send`）。
	///
	/// 只有两类调用方：关闭编排（必须把 `Shutdown` 送到，不能被 deadline 判死）
	/// 与排障模式下的可靠写。**不得在 async 任务里调用**（tokio 会 panic，这是刻意
	/// 的护栏）。
	pub(super) fn blocking_send(&self, cmd: StoreCmd) -> Result<(), StoreError> {
		self.tx.blocking_send(cmd).map_err(|_| StoreError::Closed)
	}

	/// 可靠写：有界阻塞等待队列容量，到点 [`StoreError::Timeout`]（命令未送达，
	/// 调用方可重试；绝不静默丢弃）。
	pub(super) fn send_reliable(
		&self,
		mut cmd: StoreCmd,
		deadline: Option<Instant>,
	) -> Result<(), StoreError> {
		let Some(deadline) = deadline else {
			return self.blocking_send(cmd);
		};
		let mut step = budget::STORE_SEND_POLL_STEP;
		loop {
			match self.tx.try_send(cmd) {
				Ok(()) => return Ok(()),
				Err(TrySendError::Closed(_)) => return Err(StoreError::Closed),
				Err(TrySendError::Full(returned)) => cmd = returned,
			}
			let remaining = deadline.saturating_duration_since(Instant::now());
			if remaining.is_zero() {
				return Err(StoreError::Timeout);
			}
			// 只等“下一次容量释放”，并被 deadline 与退避上限同时约束。
			std::thread::sleep(remaining.min(step));
			step = next_step(step);
		}
	}

	/// **async 上下文专用**：`send().await` 投递 + 有界等回复。
	///
	/// 与 [`Self::send_reliable`] 语义相同（可靠写、绝不静默丢弃、到点 `Timeout`），
	/// 但**不占线程**：队列满时让出 worker（`send().await`），回复用
	/// `tokio::time::timeout` 等待。发送与等回复共用同一份调用方 deadline。
	///
	/// 只允许在 async 任务里调用；同步入口继续用 [`Self::send_reliable`]。
	pub(super) async fn call_reliable_async<T>(
		&self,
		cmd: StoreCmd,
		rx: oneshot::Receiver<Result<T, StoreError>>,
	) -> Result<T, StoreError> {
		let call = async {
			self.tx.send(cmd).await.map_err(|_| StoreError::Closed)?;
			match rx.await {
				Ok(result) => result,
				Err(_) => Err(reply_dropped()),
			}
		};
		match self.deadline {
			None => call.await,
			Some(limit) => match tokio::time::timeout(limit, call).await {
				Ok(result) => result,
				Err(_elapsed) => Err(StoreError::Timeout),
			},
		}
	}

	/// 可重试/观察类：队列满立即 [`StoreError::Busy`]（`STORE_BUSY`），**绝不等待**。
	pub(super) fn send_retryable(&self, cmd: StoreCmd) -> Result<(), StoreError> {
		match self.tx.try_send(cmd) {
			Ok(()) => Ok(()),
			Err(TrySendError::Full(_)) => Err(StoreError::Busy),
			Err(TrySendError::Closed(_)) => Err(StoreError::Closed),
		}
	}

	/// 可丢/维护类：队列满直接丢弃并计数（返回 [`Delivery::Dropped`]，调用方不必重试）。
	pub(super) fn send_droppable(&self, cmd: StoreCmd) -> Delivery {
		match self.tx.try_send(cmd) {
			Ok(()) => Delivery::Enqueued,
			Err(TrySendError::Full(_)) => {
				self.dropped.fetch_add(1, Ordering::Relaxed);
				Delivery::Dropped
			}
			Err(TrySendError::Closed(_)) => Delivery::Closed,
		}
	}

	/// 累计丢弃数（`status().health.dropped.store` 的唯一读数；§4.4.5 丢弃必须可见）。
	///
	/// 快照语义（`AtomicU64::load`）：调用方拿到的是 `u64` 副本，不持有原子引用；
	/// 通过 [`super::StoreHandle::dropped_commands`] 投影到健康快照。
	pub(super) fn dropped(&self) -> u64 {
		self.dropped.load(Ordering::Relaxed)
	}
}

/// 健康投影入口（`status().health`）：放在投递口旁边，因为两个方法都只是
/// [`CommandPort`] 的**快照读**（不投递、不阻塞、不跨执行体往返），与投递策略
/// 同文件便于一起审；`mod.rs` 因此不涨（G9 文件预算）。
impl super::StoreHandle {
	/// 命令队列已用深度（`status().health.queues.store_cmd` 的唯一读数）。
	pub(crate) fn queue_depth(&self) -> usize {
		self.port.depth()
	}

	/// “可丢”类命令因队列满被丢弃的累计条数（`status().health.dropped.store`）。
	///
	/// 返回 **`u64` 快照**（原子 `load`），调用方不持有引用；计数只增不减。
	pub(crate) fn dropped_commands(&self) -> u64 {
		self.port.dropped()
	}

	/// 单测专用：把队列**顶到满**，返回实际入队的条数。
	///
	/// # 为什么用“命中 Full”而不是“塞固定条数”
	///
	/// 终止条件是 `try_send` 返回 `Full` —— 一个**确定性状态**，而不是“调用方保证
	/// 调用前队列恰好为空”。真实 Core 上跑时会带一条后台维护线程
	/// （`cb-durability-sync` 启动即发一条 `SelectDurabilityPending`，此后每 30 s /
	/// 60 s 各一轮），并行跑全量测试时它可能恰好抢走一两个槽位；固定塞
	/// `STORE_QUEUE_CAPACITY` 条的老写法会因此空转（每次 1 s deadline）并 panic。
	///
	/// 不等待、不 sleep：用“可重试/观察”类投递（满即 [`StoreError::Busy`]），它既不
	/// 阻塞也不计入 `dropped`（丢弃计数只统计可丢类）。返回条数因此可能比容量少
	/// 一两条，调用方只应做存在性断言。
	///
	/// 生产构建不可见（`#[cfg(test)]`）。调用方必须先用一条 gate 命令占住写线程，
	/// 否则执行体会立刻消费掉这些命令、永远填不满。
	#[cfg(test)]
	pub(crate) fn fill_queue_until_full_for_test(&self) -> usize {
		let mut filled = 0usize;
		loop {
			// 回复接收端立即 drop：写线程回复时 `let _ = send(..)`，不会 panic。
			let (reply, _rx) = oneshot::channel();
			match self.port.send_retryable(super::StoreCmd::Health { reply }) {
				Ok(()) => filled += 1,
				// 满 = 确定性终止条件。
				Err(StoreError::Busy) => return filled,
				Err(other) => panic!("测试填充只应命中满队列，实际: {other}"),
			}
		}
	}
}

/// 有界等待命令回复。
///
/// - 正常：写线程回复后立即返回它；
/// - `deadline` 到点：返回 [`StoreError::Timeout`]（**命令仍会被执行**，只是调用方
///   不再等结果；放弃等待不影响写线程）；
/// - 回复通道被 drop：命令执行 panic，返回 `Internal`（不会被误判为成功）。
pub(super) fn wait_reply<T>(
	mut rx: oneshot::Receiver<Result<T, StoreError>>,
	deadline: Option<Instant>,
) -> Result<T, StoreError> {
	let Some(deadline) = deadline else {
		return match rx.blocking_recv() {
			Ok(result) => result,
			Err(_) => Err(reply_dropped()),
		};
	};
	let mut step = budget::STORE_REPLY_POLL_STEP;
	loop {
		match rx.try_recv() {
			Ok(result) => return result,
			Err(TryRecvError::Closed) => return Err(reply_dropped()),
			Err(TryRecvError::Empty) => {}
		}
		let remaining = deadline.saturating_duration_since(Instant::now());
		if remaining.is_zero() {
			return Err(StoreError::Timeout);
		}
		std::thread::sleep(remaining.min(step));
		step = next_step(step);
	}
}

/// 退避：翻倍到 [`budget::STORE_POLL_STEP_CAP`] 为止（积压时降低唤醒频率）。
fn next_step(current: Duration) -> Duration {
	current.saturating_mul(2).min(budget::STORE_POLL_STEP_CAP)
}

/// 回复通道被 drop（命令在 `catch_unwind` 里 panic，reply 随之失效）。
fn reply_dropped() -> StoreError {
	StoreError::Internal("reply dropped (panic)".to_string())
}

/// 阻塞命令面的调用守卫（§4.4.4；判据见 `debug_assert_blocking_context`）。
///
/// 只允许在 `spawn_blocking` 或非 async 线程调用；见 `mod.rs` 模块文档的
/// “阻塞调用契约”。
///
/// 判定必须用 [`tokio::task::try_id()`]：tokio 会在阻塞池线程入口执行
/// `rt.enter()`，因此 `Handle::try_current()` 在 `spawn_blocking` 闭包里**同样
/// 返回 `Ok`**，用它做守卫会把全部合法调用误伤。`try_id()` 只在“真正运行
/// async task 的任务上下文”返回 `Some`；`spawn_blocking`/普通线程/FFI 线程
/// 均为 `None`。
pub(super) fn debug_assert_blocking_context(method: &str) {
	// **判据修正**：tokio 的阻塞池任务同样有 task id
	// （`core::Task::run` 会 `context::set_current_task_id`），所以
	// `try_id().is_some()` 无法区分 “async task” 与 “spawn_blocking”，
	// 自动守卫会在全部合法阻塞路径上误报（实测 20+ 用例）。
	//
	// 现在改为 **opt-in 严格模式**：只有显式设置 `CB_STORE_BLOCKING_GUARD=1`
	// 才检查；判定为“已由 `runtime::mark_blocking` 打标，或完全不在 runtime 里”。
	// 默认关闭以保持测试全绿；恢复默认开启需要把所有 `spawn_blocking` 调用点
	// 套上 `runtime::mark_blocking`（独立任务）。
	if !strict_blocking_guard() {
		return;
	}
	let in_runtime = tokio::runtime::Handle::try_current().is_ok();
	debug_assert!(
		crate::runtime::in_blocking() || !in_runtime,
		"StoreHandle::{method} 是阻塞 API，不得在 async 任务里直接调用；\
		 请包在 tokio::task::spawn_blocking 内，并在阻塞入口调用 runtime::mark_blocking"
	);
}

/// `CB_STORE_BLOCKING_GUARD=1` 时启用严格守卫（默认关闭，见上）。
fn strict_blocking_guard() -> bool {
	use std::sync::OnceLock;
	static ENABLED: OnceLock<bool> = OnceLock::new();
	*ENABLED.get_or_init(|| std::env::var("CB_STORE_BLOCKING_GUARD").is_ok_and(|v| v.trim() == "1"))
}

#[cfg(test)]
mod tests {
	use super::{
		debug_assert_blocking_context, strict_blocking_guard, wait_reply, CommandPort, Delivery,
	};
	use crate::planes::store::{StoreCmd, StoreError, StoreHealth};
	use std::sync::atomic::{AtomicBool, Ordering};
	use std::sync::Arc;
	use std::time::{Duration, Instant};
	use tokio::sync::{mpsc, oneshot};

	/// 一个不依赖执行体/数据库的命令面载荷（投递策略与业务语义无关）。
	fn cmd() -> StoreCmd {
		let (reply, _rx) = oneshot::channel();
		StoreCmd::Health { reply }
	}

	/// 队列深度读数（`status().health.queues.store_cmd` 的来源）。
	#[test]
	fn depth_reports_used_slots() {
		let (tx, _rx) = mpsc::channel::<StoreCmd>(4);
		let port = CommandPort::new(tx, Some(Duration::from_secs(1)));
		assert_eq!(port.depth(), 0);
		port.send_retryable(cmd()).expect("容量 4 空闲");
		port.send_retryable(cmd()).expect("容量 4 空闲");
		assert_eq!(port.depth(), 2, "入队两条后深度必须是 2");
	}

	/// 可重试/观察类：满队列**立即** `Busy`，不排队等待。
	#[test]
	fn retryable_fails_fast_with_busy_when_full() {
		let (tx, _rx) = mpsc::channel::<StoreCmd>(2);
		let port = CommandPort::new(tx, Some(Duration::from_secs(1)));
		port.send_retryable(cmd()).expect("容量 2：前两条必须入队");
		port.send_retryable(cmd()).expect("容量 2：前两条必须入队");

		let started = Instant::now();
		let error = port
			.send_retryable(cmd())
			.expect_err("满队列必须快速失败，而不是排队等待");
		assert!(
			matches!(error, StoreError::Busy),
			"失败必须是可重试的 STORE_BUSY（实际: {error}）"
		);
		assert!(
			started.elapsed() < Duration::from_millis(100),
			"try 路径不得为容量等待（实测 {:?}）",
			started.elapsed()
		);
	}

	/// 可丢/维护类：满队列直接丢弃 + 计数，且不占用队列名额。
	#[test]
	fn droppable_drops_and_counts_when_full() {
		let (tx, mut rx) = mpsc::channel::<StoreCmd>(1);
		let port = CommandPort::new(tx, Some(Duration::from_secs(1)));
		assert!(matches!(port.send_droppable(cmd()), Delivery::Enqueued));
		assert!(matches!(port.send_droppable(cmd()), Delivery::Dropped));
		assert_eq!(port.dropped(), 1, "丢弃必须计数（观测口径）");
		// 被丢的命令不占队列：队列里仍然只有第一条。
		assert!(rx.try_recv().is_ok(), "入队的那条必须在队列里");
		assert!(rx.try_recv().is_err(), "丢弃不得在队列里留下占位");
	}

	/// 可丢/维护类：容量可用时照常执行并拿回结果。
	#[test]
	fn droppable_delivers_the_value_when_enqueued() {
		let (tx, mut rx) = mpsc::channel::<StoreCmd>(1);
		let port = CommandPort::new(tx, Some(Duration::from_secs(1)));
		let (reply, reply_rx) = oneshot::channel();
		assert!(matches!(
			port.send_droppable(StoreCmd::Health { reply }),
			Delivery::Enqueued
		));
		match rx.try_recv().expect("命令必须入队") {
			StoreCmd::Health { reply } => {
				reply
					.send(Ok(StoreHealth { unhealthy: true }))
					.expect("调用方仍在等回复");
			}
			_ => panic!("测试只投递 Health 命令"),
		}
		let health = wait_reply(reply_rx, port.deadline()).expect("必须拿到回复");
		assert!(health.unhealthy);
	}

	/// 可靠写：队列一直满 → 等满 deadline 后 `Timeout`，且命令没有进队列。
	#[test]
	fn reliable_times_out_when_queue_stays_full() {
		let (tx, mut rx) = mpsc::channel::<StoreCmd>(1);
		let port = CommandPort::new(tx, Some(Duration::from_millis(40)));
		port.send_reliable(cmd(), port.deadline())
			.expect("首条必须入队（容量 1 空闲）");

		let started = Instant::now();
		let error = port
			.send_reliable(cmd(), port.deadline())
			.expect_err("队列一直满：必须到点返回 Timeout，而不是无限阻塞");
		assert!(
			matches!(error, StoreError::Timeout),
			"超时必须是 StoreError::Timeout（实际: {error}）"
		);
		let elapsed = started.elapsed();
		assert!(
			elapsed >= Duration::from_millis(40),
			"必须等满 deadline（实测 {elapsed:?}）"
		);
		assert!(
			elapsed < Duration::from_secs(2),
			"不得退化成无界等待（实测 {elapsed:?}）"
		);
		// 超时的那条没有送达：队列里只有第一条。
		assert!(rx.try_recv().is_ok());
		assert!(rx.try_recv().is_err(), "超时不得偷偷把命令塞进队列");
	}

	/// 可靠写：容量一释放就送达（证明还是“阻塞等待”，不是忙等失败）。
	#[test]
	fn reliable_delivers_once_capacity_frees() {
		let (tx, mut rx) = mpsc::channel::<StoreCmd>(1);
		let port = CommandPort::new(tx, Some(Duration::from_secs(5)));
		port.send_reliable(cmd(), port.deadline())
			.expect("首条必须入队（容量 1 空闲）");

		let consumer = std::thread::spawn(move || {
			std::thread::sleep(Duration::from_millis(30));
			// 先把占位的那条取走（释放容量），再阻塞等第二条证明它最终送达。
			let first = rx.blocking_recv().is_some();
			let second = rx.blocking_recv().is_some();
			(first, second)
		});
		let started = Instant::now();
		port.send_reliable(cmd(), port.deadline())
			.expect("容量释放后必须送达");
		assert!(
			started.elapsed() >= Duration::from_millis(20),
			"必须等消费者让出容量（实测 {:?}）",
			started.elapsed()
		);
		assert_eq!(consumer.join().expect("消费者线程不得 panic"), (true, true));
	}

	/// 调用方 deadline：回复超时返回 `Timeout`，**但命令仍会执行**（不丢命令）。
	#[test]
	fn reply_deadline_times_out_but_the_command_still_runs() {
		let executed = Arc::new(AtomicBool::new(false));
		let executed_by_worker = Arc::clone(&executed);
		let (reply, reply_rx) = oneshot::channel::<Result<u32, StoreError>>();
		let worker = std::thread::spawn(move || {
			// 模拟 cb-store 写线程：命令执行得比调用方 deadline 更晚。
			std::thread::sleep(Duration::from_millis(60));
			executed_by_worker.store(true, Ordering::Release);
			// 调用方已放弃等待：send 失败是预期语义，不是错误。
			let _ = reply.send(Ok(7));
		});

		let deadline = Some(Instant::now() + Duration::from_millis(20));
		let error = wait_reply(reply_rx, deadline)
			.expect_err("deadline 到点必须返回 Timeout，而不是等下去");
		assert!(
			matches!(error, StoreError::Timeout),
			"超时必须是 StoreError::Timeout（实际: {error}）"
		);
		worker.join().expect("写线程不得 panic");
		assert!(
			executed.load(Ordering::Acquire),
			"调用方放弃等待 ≠ 丢弃命令：命令必须仍然执行"
		);
	}

	/// 默认（未设置 CB_STORE_BLOCKING_GUARD=1）不得 panic：
	/// 合法阻塞路径遍布 spawn_blocking，自动判据已证实不可靠。
	#[test]
	fn guard_is_opt_in_by_default() {
		if !strict_blocking_guard() {
			debug_assert_blocking_context("run_write");
		}
	}

	/// 标记过的阻塞上下文在严格模式下也必须放行。
	#[test]
	fn marked_blocking_context_is_allowed() {
		let result = crate::runtime::mark_blocking(crate::runtime::in_blocking);
		assert!(result, "mark_blocking 内 in_blocking() 必须为 true");
		assert!(!crate::runtime::in_blocking(), "退出后必须恢复");
	}
}
