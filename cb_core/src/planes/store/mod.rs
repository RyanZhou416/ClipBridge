// cb_core/src/planes/store/mod.rs
//
// t19（M3）阶段 1：`core.db` 单写者执行体骨架（§4.4.2 / §4.4.3）。
//
// 所有权：本模块的 `cb-store` 线程**唯一**持有 [`Store`] 的写连接；其他执行体
// 只能通过 [`StoreHandle`] 的命令面访问（`Cmd` + `oneshot` 回复），不再共享锁。
//
// 投递语义（t1“H1 单写者加固”，§4.4.2 背压）：
// - **有界 `tokio::sync::mpsc`**（容量 [`STORE_QUEUE_CAPACITY`]）：它的 `Sender` 同时
//   支持 `blocking_send`（同步入口）与 `send().await`（将来的 async 入口），
//   **一个通道服务两种调用者**。
// - **三类过载策略**（实现与取舍见 [`port`] 模块）：
//   * 可靠写（ingest 落库、policy 修改、删除）：有界阻塞等容量，到点 `Timeout`；
//   * 可重试/观察（reconcile、列表、health）：`try_send` 满 → `STORE_BUSY`，不等待；
//   * 可丢/维护（sweep、统计）：满 → 丢弃 + 计数。
// - **调用方 deadline**：`runtime::budget::STORE_CALL_DEADLINE`（默认 5s，
//   `CB_STORE_CALL_DEADLINE_MS` 可覆盖），发送等待与回复等待**共用一份预算**，到点
//   返回 [`StoreError::Timeout`]（映射 `QUERY_TIMEOUT`，可重试）。没有 deadline 时，
//   写者被一条长命令占住就会把 FFI/壳线程无限期挂住。
// - `run_write` **签名不变**（外部调用点一行不改），内部换成“有界阻塞发送 + 有界等
//   回复”；需要别的过载语义时用 [`StoreHandle::run_write_retryable`] /
//   [`StoreHandle::run_write_droppable`]。
// - **双 API（阻塞 / async）**：同步线程、FFI、`spawn_blocking` 闭包里用
//   [`StoreHandle::run_write`]（阻塞，带 deadline）；**async 任务里必须用**
//   [`StoreHandle::run_write_async`]（`send().await` + `tokio::time::timeout`，
//   不占 worker）。`arch.rs` 的 `g11_async_fn_must_not_call_blocking_store_api`
//   是这条契约的**文本启发式**门禁（不是类型证明）：async fn 体内出现同步命令面
//   调用即红，合法例外逐条登记。
//
// 阻塞式 `blocking_send` / `run_write` 只允许在 `spawn_blocking` 或同步入口使用；
// 闸门实测：actor 原有 3 处 store 访问全在 `spawn_blocking` 内，主 select 循环
// 不直接碰 store，所以阻塞式 handle 满足“不阻塞循环”的实质。
//
// **阻塞调用契约（§4.4.4，t36）**：本模块的命令面方法是**阻塞**的（内部
// `blocking_send` + `blocking_recv`），tokio 禁止在 async 任务里这样做（会 panic）。
// 允许的调用位置只有两类：
// 1. `tokio::task::spawn_blocking(|| ...)` 的闭包内；
// 2. 完全不在 tokio runtime 里的同步线程（FFI 调用线程、`std::thread::spawn`、
//    独立维护线程等）。
// async 调用方必须自己把阻塞调用包进 `spawn_blocking`（本仓库的 `tofu_check_and_pin`、
// durability worker、transfer 的 finalize 任务都是这个形状）。**注意**：不是“只要
// 在 tokio 里就不能用”——`spawn_blocking` 内就是合法用法。
//
// **这条契约靠约定 + 代码评审，不能靠运行期断言强制**（t36 曾加过自动防线，
// 已按 t39 判定为不可靠）：tokio 1.54.1 下 `spawn_blocking` 的阻塞任务本身也是被
// `Task::poll` 驱动的（`BlockingTask` 是 `Future`，经 `Task::run → Core::poll →
// TaskIdGuard::enter`），所以 `tokio::task::try_id()` 在阻塞池里**同样返回 `Some`**；
// 且默认线程名 worker 与阻塞池**同为 `tokio-rt-worker`**。这两个信号都无法区分
// “async 任务”与“合法阻塞池”，用公开 API 做运行期判据会误伤全部合法调用。
// 现状：`debug_assert_blocking_context`（实现已搬到 `port.rs`）已改为 **opt-in 严格模式**
//（`CB_STORE_BLOCKING_GUARD=1`，判定“已由 `runtime::mark_blocking` 打标，或完全
// 不在 runtime 里”），默认关闭；把剩余裸 `spawn_blocking` 调用点套上
// `runtime::mark_blocking` 后才能默认开启。终态防护改为编译期令牌化
//（`BlockingStore` 令牌，见 t23/终验）。
//
// 稳定性：每条命令都在 `catch_unwind` 内执行；panic 只影响该条命令并把 health
// 置为 unhealthy，线程继续存活。命令因 panic 丢掉 reply 时，调用方收到
// `StoreError::Internal`（映射到 `INTERNAL_ERROR`），不会被误判为成功。
//
// 阶段划分：本文件是 t19 的“执行体 + 句柄 + 命令面”。命令面只保留实际接线的
// 命令：`RunWrite`（整段复合逻辑）、`Shutdown`、`TofuPin`、`GetPeerRule`、
// `GetItemMime`、`MarkCacheMissing`。未接线的命令在收尾时删除（t23 需要时再加，
// 不靠 `#![allow(dead_code)]` 把未接线的能力藏在绿色下面）。

use std::any::Any;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use tokio::sync::{mpsc, oneshot};

use crate::runtime::budget;
use crate::store::{PeerRule, Store, StoreReader};

mod port;

use self::port::debug_assert_blocking_context;

/// store 写命令队列容量（§4.4.6：256）。
pub(crate) const STORE_QUEUE_CAPACITY: usize = 256;

/// 命令面错误：`Closed`（执行体已停机）/ `Busy`（投递队列满，可重试）/
/// `Timeout`（调用方 deadline 到点，可重试）/ `Internal`（命令失败或 panic）。
#[derive(Debug)]
pub(crate) enum StoreError {
	/// 执行体已关闭。
	Closed,
	/// 投递队列满：**可重试**（`STORE_BUSY`，§4.4.2 / §4.9.8）。
	///
	/// 只有“可重试/观察”类（[`StoreHandle::try_call_blocking`] /
	/// [`StoreHandle::run_write_retryable`]）会返回它：满队列立即失败，调用方自行
	/// 退避重试。可靠写与可丢维护类都不会返回它。
	Busy,
	/// 调用方 deadline 到点：**可重试**（`QUERY_TIMEOUT`，§4.7.1）。
	///
	/// 两种来源（都**不会静默丢数据**）：可靠写等容量超时 → 命令没送达，调用方重试
	/// 即可；等回复超时 → 命令**已经在写线程上执行**，只是调用方放弃等结果。
	Timeout,
	/// 命令失败或 panic（对应 `INTERNAL_ERROR`）。
	Internal(String),
}

impl std::fmt::Display for StoreError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::Closed => f.write_str("store executor is closed"),
			Self::Busy => f.write_str("STORE_BUSY: store command queue is full (retryable)"),
			Self::Timeout => f.write_str("QUERY_TIMEOUT: store call deadline exceeded (retryable)"),
			Self::Internal(msg) => write!(f, "INTERNAL_ERROR: {msg}"),
		}
	}
}

impl std::error::Error for StoreError {}

/// 过渡型 `RunWrite` 的闭包类型：整段复合逻辑一次进写线程（t23/t30 收敛为具名命令）。
type WriteFn = Box<dyn FnOnce(&mut Store) -> anyhow::Result<Box<dyn Any + Send>> + Send>;

/// `RunWrite` 的回复通道：类型擦除的返回值，调用方 downcast 回 `T`。
type WriteReply = oneshot::Sender<Result<Box<dyn Any + Send>, StoreError>>;

/// 把任意 `anyhow::Error` 收敛为命令面的 `StoreError::Internal`（错误文本进 health/日志）。
///
/// 按值接收：全部调用点都是 `.map_err(internal)` 且错误随后即丢弃，取引用会让每个
/// 调用点都要先绑定局部变量，得不偿失。
#[allow(clippy::needless_pass_by_value)]
fn internal(error: anyhow::Error) -> StoreError {
	StoreError::Internal(error.to_string())
}

/// TOFU 三态（§4.4.2：首次固定 / 匹配 / 不匹配）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TofuOutcome {
	FirstPin,
	Matched,
	Mismatch { saved: String },
}

/// WAL checkpoint 的两个正交维度（§4.4.3）。
///
/// 目前未接线：写者拥有 WAL 维护权，调用方 = t23（六阶段关闭 / 周期 checkpoint）。
#[allow(dead_code)] // 调用方：t23 六阶段关闭/周期 checkpoint（`Core`/`Logs` 变体暂未构造）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckpointDb {
	Core,
	Logs,
}

/// 见 [`CheckpointDb`]。
#[allow(dead_code)] // 调用方：t23 六阶段关闭/周期 checkpoint（变体暂未构造）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CheckpointMode {
	Passive,
	Restart,
	Truncate,
}

/// 执行体健康度。
///
/// 目前未接线：`status().health` 要报执行体健康，调用方 = t23。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StoreHealth {
	pub unhealthy: bool,
}

/// 执行体健康度由 `AtomicU8` 表达（0=ok，1=unhealthy）。
const HEALTH_OK: u8 = 0;
const HEALTH_UNHEALTHY: u8 = 1;

/// 命令枚举。回复一律走 `oneshot`；`RunWrite` 是过渡型复合命令（保持临界区）。
pub(crate) enum StoreCmd {
	TofuPin {
		account_uid: String,
		device_id: String,
		fingerprint: String,
		reply: oneshot::Sender<Result<TofuOutcome, StoreError>>,
	},
	GetPeerRule {
		account_uid: String,
		device_id: String,
		reply: oneshot::Sender<Result<Option<PeerRule>, StoreError>>,
	},
	GetItemMime {
		item_id: String,
		reply: oneshot::Sender<Result<Option<String>, StoreError>>,
	},
	MarkCacheMissing {
		sha256: String,
		now_ms: i64,
		reply: oneshot::Sender<Result<usize, StoreError>>,
	},
	/// 未接线：调用方 = t23（WAL 维护必须由写者执行体拥有）。
	#[allow(dead_code)] // 调用方：t23 六阶段关闭/周期 checkpoint
	Checkpoint {
		db: CheckpointDb,
		mode: CheckpointMode,
		reply: oneshot::Sender<Result<(), StoreError>>,
	},
	/// 未接线：调用方 = t23（status().health）。
	#[allow(dead_code)] // 调用方：t23 status().health
	Health {
		reply: oneshot::Sender<Result<StoreHealth, StoreError>>,
	},
	/// 过渡：整段复合逻辑一次进写线程（不拆事务；t23/t30 收敛为具名命令）。
	RunWrite { f: WriteFn, reply: WriteReply },
	Shutdown {
		reply: oneshot::Sender<Result<(), StoreError>>,
	},
}

/// 命令面句柄：`Clone` 共享（投递口 + 只读池 + health）。
#[derive(Clone)]
pub(crate) struct StoreHandle {
	port: Arc<port::CommandPort>,
	reader: Arc<StoreReader>,
	health: Arc<AtomicU8>,
}

impl StoreHandle {
	/// 只读池（唯一一份；api/queries 与 session/net 共用）。
	pub(crate) fn reader(&self) -> Arc<StoreReader> {
		Arc::clone(&self.reader)
	}

	#[allow(dead_code)] // 调用方：t23 降级判定
	pub(crate) fn is_unhealthy(&self) -> bool {
		self.health.load(Ordering::Acquire) == HEALTH_UNHEALTHY
	}

	/// 通用写命令（**默认 = 可靠写**）：把一段复合逻辑整体搬进写线程（保持原锁区间/
	/// 事务语义）。
	///
	/// 投递是“有界阻塞等容量 + 调用方 deadline”，等回复同样有界：到点返回
	/// [`StoreError::Timeout`]（`QUERY_TIMEOUT`，可重试）。既不把调用方无限期挂住，
	/// 也不静默丢命令。**签名保持不变**：外部调用点一行不用改。
	///
	/// 只允许在 `spawn_blocking` 或同步入口调用（tokio 的阻塞原语在 async 上下文会
	/// panic，这是刻意的护栏）。
	pub(crate) fn run_write<T, F>(&self, f: F) -> anyhow::Result<T>
	where
		T: Send + 'static,
		F: FnOnce(&mut Store) -> anyhow::Result<T> + Send + 'static,
	{
		debug_assert_blocking_context("run_write");
		let (reply, rx) = oneshot::channel();
		let deadline = self.port.deadline();
		self.port.send_reliable(
			StoreCmd::RunWrite {
				f: Self::boxed_write(f),
				reply,
			},
			deadline,
		)?;
		Self::finish(port::wait_reply(rx, deadline)?)
	}

	/// **async 上下文专用**：与 [`Self::run_write`] 同语义（可靠写、有界、绝不静默
	/// 丢弃），但用 `send().await` + `tokio::time::timeout`，**不占 tokio worker**。
	///
	/// 判定口径很简单：**你所在的函数带 `async`，就必须用本方法**；FFI/同步线程/
	/// `spawn_blocking` 闭包里用 [`Self::run_write`]。混用的后果是“async fn 里阻塞
	/// 一个 worker”（不会 panic，只会让延迟难看），所以 `arch.rs` 有一条文本启发式
	/// 门禁兜底（`g11_async_fn_must_not_call_blocking_store_api`）。
	pub(crate) async fn run_write_async<T, F>(&self, f: F) -> anyhow::Result<T>
	where
		T: Send + 'static,
		F: FnOnce(&mut Store) -> anyhow::Result<T> + Send + 'static,
	{
		let (reply, rx) = oneshot::channel();
		let boxed = self
			.port
			.call_reliable_async(
				StoreCmd::RunWrite {
					f: Self::boxed_write(f),
					reply,
				},
				rx,
			)
			.await?;
		Self::finish(boxed)
	}

	/// [`Self::run_write`] 的**可重试/观察**变体：队列满立即 `STORE_BUSY`，不排队等
	/// 容量（等回复仍受 deadline 约束）。
	///
	/// 用于 reconcile / 列表 / health 这类“失败就让调用方退避重试”的写。业务关键写
	/// （ingest 落库、policy 修改、删除）仍必须走 [`Self::run_write`]：不得为了
	/// “有调用方”把可靠写降级成快速失败。
	pub(crate) fn run_write_retryable<T, F>(&self, f: F) -> anyhow::Result<T>
	where
		T: Send + 'static,
		F: FnOnce(&mut Store) -> anyhow::Result<T> + Send + 'static,
	{
		debug_assert_blocking_context("run_write_retryable");
		let (reply, rx) = oneshot::channel();
		let deadline = self.port.deadline();
		self.port.send_retryable(StoreCmd::RunWrite {
			f: Self::boxed_write(f),
			reply,
		})?;
		Self::finish(port::wait_reply(rx, deadline)?)
	}

	/// [`Self::run_write`] 的**可丢/维护**变体：队列满直接丢弃并计数（返回
	/// `Ok(None)`，调用方不必重试）。
	///
	/// 只用于可重复的周期维护（sweep / 统计 / 启动对账）：丢一次不改变正确性，下一
	/// 个 tick 会重来。**不得**用于删除、落库等语义关键写。
	///
	/// 生产调用点：`api/core/maintenance.rs::reconcile_cache_presence` 的
	/// `mark_cache_missing` 写回（幂等对账，丢掉这一轮由下一次重做）。
	pub(crate) fn run_write_droppable<T, F>(&self, f: F) -> anyhow::Result<Option<T>>
	where
		T: Send + 'static,
		F: FnOnce(&mut Store) -> anyhow::Result<T> + Send + 'static,
	{
		debug_assert_blocking_context("run_write_droppable");
		let (reply, rx) = oneshot::channel();
		let deadline = self.port.deadline();
		let delivery = self.port.send_droppable(StoreCmd::RunWrite {
			f: Self::boxed_write(f),
			reply,
		});
		match delivery {
			port::Delivery::Enqueued => Ok(Some(Self::finish(port::wait_reply(rx, deadline)?)?)),
			port::Delivery::Dropped => Ok(None),
			port::Delivery::Closed => Err(anyhow::Error::from(StoreError::Closed)),
		}
	}

	/// 把 `T` 返回值的闭包擦成命令面的 boxed 闭包（`RunWrite` 的过渡形状）。
	fn boxed_write<T, F>(f: F) -> WriteFn
	where
		T: Send + 'static,
		F: FnOnce(&mut Store) -> anyhow::Result<T> + Send + 'static,
	{
		Box::new(move |store| {
			let value = f(store)?;
			Ok(Box::new(value) as Box<dyn Any + Send>)
		})
	}

	/// 类型擦除的回复 → 具体 `T`（类型不匹配只可能是接线写错）。
	fn finish<T>(boxed: Box<dyn Any + Send>) -> anyhow::Result<T>
	where
		T: Send + 'static,
	{
		boxed
			.downcast::<T>()
			.map(|value| *value)
			.map_err(|_| anyhow::anyhow!("INTERNAL_ERROR: store reply type mismatch"))
	}

	/// **可靠**类具名命令（`TofuPin` / `MarkCacheMissing` 等语义关键写）。
	fn call<T>(
		&self,
		build: impl FnOnce(oneshot::Sender<Result<T, StoreError>>) -> StoreCmd,
	) -> anyhow::Result<T> {
		debug_assert_blocking_context("call");
		let (reply, rx) = oneshot::channel();
		let deadline = self.port.deadline();
		self.port.send_reliable(build(reply), deadline)?;
		port::wait_reply(rx, deadline).map_err(anyhow::Error::from)
	}

	/// **快速失败**版 [`Self::call`]：`try_send` 投递，队列满立即返回
	/// [`StoreError::Busy`]（映射到 `STORE_BUSY`，可重试），**绝不阻塞**投递。
	///
	/// 只用于可重试/可观测的路径（§4.4.2 满则快速失败）：reconcile、列表、health。
	/// 必须可靠落盘的写路径继续用 [`Self::call`] / [`Self::run_write`]。
	pub(crate) fn try_call_blocking<T>(
		&self,
		build: impl FnOnce(oneshot::Sender<Result<T, StoreError>>) -> StoreCmd,
	) -> anyhow::Result<T> {
		debug_assert_blocking_context("try_call_blocking");
		let (reply, rx) = oneshot::channel();
		let deadline = self.port.deadline();
		self.port.send_retryable(build(reply))?;
		port::wait_reply(rx, deadline).map_err(anyhow::Error::from)
	}

	pub(crate) fn tofu_pin(
		&self,
		account_uid: String,
		device_id: String,
		fingerprint: String,
	) -> anyhow::Result<TofuOutcome> {
		debug_assert_blocking_context("tofu_pin");
		self.call(|reply| StoreCmd::TofuPin {
			account_uid,
			device_id,
			fingerprint,
			reply,
		})
	}

	/// 观察类（可重试）：满队列立即 `STORE_BUSY`，不排队等写者。
	pub(crate) fn get_peer_rule(
		&self,
		account_uid: String,
		device_id: String,
	) -> anyhow::Result<Option<PeerRule>> {
		debug_assert_blocking_context("get_peer_rule");
		self.try_call_blocking(|reply| StoreCmd::GetPeerRule {
			account_uid,
			device_id,
			reply,
		})
	}

	/// 观察类（可重试）：满队列立即 `STORE_BUSY`，不排队等写者。
	pub(crate) fn get_item_mime(&self, item_id: String) -> anyhow::Result<Option<String>> {
		debug_assert_blocking_context("get_item_mime");
		self.try_call_blocking(|reply| StoreCmd::GetItemMime { item_id, reply })
	}

	pub(crate) fn mark_cache_missing(&self, sha256: String, now_ms: i64) -> anyhow::Result<usize> {
		debug_assert_blocking_context("mark_cache_missing");
		self.call(|reply| StoreCmd::MarkCacheMissing {
			sha256,
			now_ms,
			reply,
		})
	}

	/// 维护 tick（可重试）：满队列立即 `STORE_BUSY`，下一 tick 再来，不挤占写者。
	#[allow(dead_code)] // 调用方：t23 六阶段关闭/周期 checkpoint
	pub(crate) fn checkpoint(&self, db: CheckpointDb, mode: CheckpointMode) -> anyhow::Result<()> {
		self.try_call_blocking(|reply| StoreCmd::Checkpoint { db, mode, reply })
	}

	/// 观测类（可重试）：`health` 绝不应该成为压垮写者的最后一根稻草。
	#[allow(dead_code)] // 调用方：t23 status().health
	pub(crate) fn health(&self) -> anyhow::Result<StoreHealth> {
		self.try_call_blocking(|reply| StoreCmd::Health { reply })
	}
}

/// 执行体宿主：拥有 `cb-store` 线程。
pub(crate) struct StoreHost {
	port: Arc<port::CommandPort>,
	thread: Option<std::thread::JoinHandle<()>>,
}

impl StoreHost {
	/// 建执行体线程 + 命令面句柄（deadline 取 `runtime/budget.rs` 的唯一出处）。
	pub(crate) fn spawn(store: Store, reader: Arc<StoreReader>) -> (StoreHandle, Self) {
		Self::spawn_inner(store, reader, budget::store_call_deadline())
	}

	/// [`Self::spawn`] 的实现体；deadline 参数化只为**排障与单测**注入小值。
	///
	/// 生产只有两条入口：`spawn`（env 覆盖后的默认值）与单测的小 deadline
	/// （`spawn_with_deadline` 只在 `cfg(test)` 可见）。
	fn spawn_inner(
		store: Store,
		reader: Arc<StoreReader>,
		deadline: Option<std::time::Duration>,
	) -> (StoreHandle, Self) {
		let (tx, mut rx) = mpsc::channel::<StoreCmd>(STORE_QUEUE_CAPACITY);
		let health = Arc::new(AtomicU8::new(HEALTH_OK));
		let health_for_thread = Arc::clone(&health);
		let thread = std::thread::Builder::new()
			.name("cb-store".to_string())
			.spawn(move || {
				let mut store = store;
				while let Some(cmd) = rx.blocking_recv() {
					if let StoreCmd::Shutdown { reply } = cmd {
						let _ = reply.send(Ok(()));
						break;
					}
					let result = catch_unwind(AssertUnwindSafe(|| handle_cmd(&mut store, cmd)));
					if result.is_err() {
						health_for_thread.store(HEALTH_UNHEALTHY, Ordering::Release);
					}
				}
			})
			.ok();
		let port = Arc::new(port::CommandPort::new(tx, deadline));
		let host = Self {
			port: Arc::clone(&port),
			thread,
		};
		let handle = StoreHandle {
			port,
			reader,
			health,
		};
		(handle, host)
	}

	/// 单测入口：把 deadline 注成小值，验证“到点超时但命令仍执行”（生产不可见）。
	#[cfg(test)]
	pub(crate) fn spawn_with_deadline(
		store: Store,
		reader: Arc<StoreReader>,
		deadline: std::time::Duration,
	) -> (StoreHandle, Self) {
		Self::spawn_inner(store, reader, Some(deadline))
	}

	/// 有界停机：先投递 Shutdown，再 join（超时策略由 §4.9 六阶段关闭决定）。
	///
	/// 关闭路径用**无界** `blocking_send`：`Shutdown` 必须送到执行体，不能被调用方
	/// deadline 判死。
	///
	/// 目前未接线：生产 Drop 走“取走并 drop → channel 关闭 → 线程自然退出”；
	/// 六阶段关闭需要确定性 join，调用方 = t23。
	#[allow(dead_code)] // 调用方：t23 六阶段关闭
	pub(crate) fn shutdown(mut self) {
		debug_assert_blocking_context("StoreHost::shutdown");
		let (reply, _rx) = oneshot::channel();
		let _ = self.port.blocking_send(StoreCmd::Shutdown { reply });
		if let Some(thread) = self.thread.take() {
			let _ = thread.join();
		}
	}
}

fn handle_cmd(store: &mut Store, cmd: StoreCmd) {
	match cmd {
		StoreCmd::TofuPin {
			account_uid,
			device_id,
			fingerprint,
			reply,
		} => {
			let outcome = (|| -> anyhow::Result<TofuOutcome> {
				match store.get_peer_fingerprint(&account_uid, &device_id)? {
					Some(saved) if saved == fingerprint => Ok(TofuOutcome::Matched),
					Some(saved) => Ok(TofuOutcome::Mismatch { saved }),
					None => {
						store.save_peer_fingerprint(
							&account_uid,
							&device_id,
							&fingerprint,
							crate::util::time::now_ms(),
						)?;
						Ok(TofuOutcome::FirstPin)
					}
				}
			})();
			let _ = reply.send(outcome.map_err(internal));
		}

		StoreCmd::GetPeerRule {
			account_uid,
			device_id,
			reply,
		} => {
			let _ = reply.send(
				store
					.get_peer_rule(&account_uid, &device_id)
					.map_err(internal),
			);
		}
		StoreCmd::GetItemMime { item_id, reply } => {
			let _ = reply.send(store.get_item_mime(&item_id).map_err(internal));
		}
		StoreCmd::MarkCacheMissing {
			sha256,
			now_ms,
			reply,
		} => {
			let _ = reply.send(store.mark_cache_missing(&sha256, now_ms).map_err(internal));
		}

		StoreCmd::Checkpoint { db, mode, reply } => {
			let _ = (db, mode);
			// 维护器（WalMaintainer）目前仍由 api 侧持有；t23 搬进本执行体。
			let _ = reply.send(Err(StoreError::Internal(
				"checkpoint is owned by api until t23".to_string(),
			)));
		}
		StoreCmd::Health { reply } => {
			let _ = reply.send(Ok(StoreHealth { unhealthy: false }));
		}
		StoreCmd::RunWrite { f, reply } => {
			let outcome = f(store);
			let _ = reply.send(outcome.map_err(internal));
		}
		StoreCmd::Shutdown { reply } => {
			let _ = reply.send(Ok(()));
		}
	}
}

#[cfg(test)]
mod tests;
