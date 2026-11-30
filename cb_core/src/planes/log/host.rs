// cb_core/src/planes/log/host.rs
//
// G3b（§4.4.2）：`cb-log-writer` 日志执行体宿主 + 命令面实现。
// t26 把 writer 线程/队列从 `logs.rs` 拆到 `logs/sink.rs`；t33 整体搬进执行体目录，
// `logs/sink.rs` 变成 `pub use` 兼容壳（`crate::logs::LogSink` 等旧路径不变）。
//
// t18 机械拆分（纯移动，零行为变更）：本文件只留宿主类型与命令面句柄；
//   - `host/executor.rs`：`cb-log-writer` 线程主循环 + 控制命令串行执行 + 批量写事务；
//   - `host/prune.rs`   ：运行期保留策略（按计数/定时触发）；
//   - `host/query.rs`   ：`LogSink` 的查询/清理命令面（`impl` 块）；
//   - `host/tests.rs`   ：执行体测试（含测试专用构造器）。
//
// - 队列 4096 / 单批 256 / 空闲轮询 500 ms / 丢弃率汇报 5 s / join 上限 10 s /
//   保留策略触发（5 min 或 1 万条）全部逐字保留（t33 禁止改参数，零行为变更）。
// - 唯一入口是 [`LogCmd`]（写入/查询/清理/统计/health）；writer 线程是唯一持有
//   `logs.db` 写路径的执行体，控制命令也在同一线程串行执行（单写者语义）。
// - `SharedStore` 是过渡兼容垫片：FFI 侧仍直接 `core.inner.log_store().lock()`
//   访问 9 个日志入口，t23 把它们迁到命令面后与 `Inner.log_store` 一起删除。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::SharedStore;
use super::{LogCmd, LogHealth, LogRecord};

mod executor;
mod prune;
mod query;

/// [`LogSink`] 的默认队列容量（条）。
///
/// 4096 条诊断日志足够吸收一次突发（例如握手 + 传输状态密集切换），同时把
/// 最坏情况下的内存占用限制在几百 KB 量级。队列满时绝不阻塞调用方，只丢弃
/// 并计数（见 [`LogSink::dropped_count`]）。
pub const LOG_SINK_CAPACITY: usize = 4096;

/// 一次事务最多写入的记录数。
///
/// 批处理把「每条日志一次 INSERT + 一次 `LogStore` 锁」压低到「每 N 条一次
/// 事务 + 一次锁」，又不至于让查询路径等太久（单批是微秒级）。
const LOG_SINK_BATCH_MAX: usize = 256;

/// writer 线程空闲时轮询 drop 计数的间隔。
///
/// 有记录时 writer 阻塞在 `recv` 上立即被唤醒；该间隔只决定「空闲时多久
/// 检查一次丢弃率」，不引入任何调用方等待。
const LOG_SINK_IDLE_POLL: Duration = Duration::from_millis(500);

/// writer 线程向 stderr 汇报丢弃率的间隔。
const LOG_SINK_DROP_REPORT_INTERVAL: Duration = Duration::from_secs(5);

/// F12：运行期日志保留策略的定时触发间隔（5 分钟）。
///
/// 旧实现在 `LogStore::open` 里只清理一次；长驻进程永远不再 prune，`logs.db`
/// 会一直涨到 `LOG_MAX_ROWS` 之上。现在由 `cb-log-writer` 线程按时间/计数
/// 触发（见 [`PruneSchedule`]），调用方仍然只做 `try_send`。
const LOG_PRUNE_INTERVAL: Duration = Duration::from_mins(5);

/// F12：writer 每成功提交多少条记录触发一次保留策略。
const LOG_PRUNE_WRITTEN_THRESHOLD: u64 = 10_000;

/// 日志保留策略的触发条件（纯数据，便于单测注入很小的阈值）。
///
/// 两个条件取“或”：无论持续写入还是长期空闲，最多在
/// `interval`/`written_threshold` 之后执行一次 `prune`。
#[derive(Clone, Copy, Debug)]
struct PruneSchedule {
	/// 累计提交多少条记录后触发；`u64::MAX` = 只按时间触发。
	written_threshold: u64,
	/// 距上次 prune 的最长时间；`Duration::MAX` = 只按计数触发。
	interval: Duration,
}

impl Default for PruneSchedule {
	fn default() -> Self {
		Self {
			written_threshold: LOG_PRUNE_WRITTEN_THRESHOLD,
			interval: LOG_PRUNE_INTERVAL,
		}
	}
}

impl PruneSchedule {
	/// 当前是否该执行 prune。只读本地计数/时钟，无锁、无 syscall。
	fn due(&self, written_since_prune: u64, last_prune: Instant) -> bool {
		written_since_prune >= self.written_threshold || last_prune.elapsed() >= self.interval
	}
}

/// 异步日志队列的关闭等待上限。
///
/// writer 可能卡在 SQLite 的 `busy_timeout`（5 s）上，因此等待上限必须大于它；
/// 超时后只记录错误并放弃 join（writer 会在 SQLite 释放后自行退出），
/// 绝不让关闭流程无限挂起。
pub const LOG_SINK_JOIN_TIMEOUT: Duration = Duration::from_secs(10);

/// `LogSink` 的内部共享状态：所有克隆共享同一个队列、计数器和 writer handle。
struct LogSinkInner {
	/// 有界队列的发送端。`shutdown` 会把它取走并 drop，writer 据此退出。
	tx: Mutex<Option<SyncSender<LogCmd>>>,
	/// 是否已停止接收（writer 退出后所有 `log*` 调用都只累加丢弃计数）。
	closed: AtomicBool,
	/// 因队列满 / 已关闭而丢弃的记录数（调用方只做原子递增，绝不再写 DB）。
	dropped: Arc<AtomicU64>,
	/// writer 已成功提交的记录数。
	written: Arc<AtomicU64>,
	/// 已成功入队、但尚未被 writer 提交的记录数（`health()` 用）。
	queued: Arc<AtomicU64>,
	/// `cb-log-writer` 的 join handle。`shutdown` 取走后等待其退出。
	writer: Mutex<Option<std::thread::JoinHandle<()>>>,
}

/// 非阻塞日志接收端：异步运行时只调用 `try_send`，SQLite 写入由专用线程完成。
///
/// # 为什么需要它
///
/// P1 之后 NetManager 使用多线程 Tokio runtime，但会话路径仍直接
/// `log_store.lock()` + INSERT：一次慢 INSERT / WAL checkpoint / `busy_timeout`
/// 就能占住一个 worker，严重时连 2 s 心跳都发不出去。`LogSink` 把日志写入
/// 从运行时线程完全剥离。
///
/// # 设计
///
/// - 有界 `std::sync::mpsc::SyncSender<LogCmd>`（默认容量 [`LOG_SINK_CAPACITY`]）；
/// - 调用方只做 `try_send`：`Full` / `Disconnected` 时原子递增丢弃计数并立即返回；
/// - 专用 OS 线程 `cb-log-writer` 持有 `SharedStore`，按批（最多
///   [`LOG_SINK_BATCH_MAX`] 条）在**一个事务**里写入；该锁与 FFI 查询路径
///   （`cb_logs_query_*` / `cb_logs_stats`）共享，查询因此能看到已提交的日志；
/// - 顺序：队列 FIFO + 单 writer + 单事务，SQLite `id` 单调递增，提交顺序与
///   `log*` 调用顺序一致（跨批次也一致）；
/// - 丢弃率只在 writer 线程周期性写 stderr，调用方永远不会因为统计而写 DB。
#[derive(Clone)]
pub struct LogSink {
	inner: Arc<LogSinkInner>,
}

impl LogSink {
	/// 用默认容量创建 sink，并启动 `cb-log-writer` 线程。
	pub fn new(store: SharedStore) -> Self {
		Self::with_capacity(store, LOG_SINK_CAPACITY)
	}

	/// 用指定队列容量创建 sink。
	#[allow(dead_code)] // 调用方：执行体测试 / 容量注入
	pub fn with_capacity(store: SharedStore, capacity: usize) -> Self {
		Self::with_capacity_and_schedule(store, capacity, PruneSchedule::default())
	}

	/// 用指定队列容量与保留策略调度创建 sink（生产默认值见 [`PruneSchedule`]）。
	fn with_capacity_and_schedule(
		store: SharedStore,
		capacity: usize,
		schedule: PruneSchedule,
	) -> Self {
		let capacity = capacity.max(1);
		let (tx, rx) = std::sync::mpsc::sync_channel(capacity);
		let dropped = Arc::new(AtomicU64::new(0));
		let written = Arc::new(AtomicU64::new(0));
		let queued = Arc::new(AtomicU64::new(0));
		let writer_dropped = Arc::clone(&dropped);
		let writer_written = Arc::clone(&written);
		let writer_queued = Arc::clone(&queued);
		let writer = std::thread::Builder::new()
			.name("cb-log-writer".to_string())
			.spawn(move || {
				executor::writer_loop(
					&store,
					&rx,
					&writer_dropped,
					&writer_written,
					&writer_queued,
					schedule,
				);
			})
			.expect("failed to spawn cb-log-writer thread");
		Self {
			inner: Arc::new(LogSinkInner {
				tx: Mutex::new(Some(tx)),
				closed: AtomicBool::new(false),
				dropped,
				written,
				queued,
				writer: Mutex::new(Some(writer)),
			}),
		}
	}

	/// 测试专用：用小阈值调度保留策略，验证 writer 线程会按计数/定时触发。
	#[cfg(test)]
	fn with_policy_for_test(store: SharedStore, capacity: usize, schedule: PruneSchedule) -> Self {
		Self::with_capacity_and_schedule(store, capacity, schedule)
	}

	/// 通用入口：指定 level / component，与 [`LogStore::write_multilang`] 等价。
	#[allow(clippy::too_many_arguments)]
	pub fn log(
		&self,
		level: i32,
		component: &str,
		category: &str,
		message_en: &str,
		message_zh_cn: Option<&str>,
		exception: Option<&str>,
	) {
		self.enqueue(LogCmd::Write(LogRecord::new(
			level,
			component,
			category,
			message_en,
			message_zh_cn,
			exception,
		)));
	}

	/// 非阻塞 Info 日志（component 固定为 `Core`，与 [`LogStore::log_info`] 一致）。
	pub fn log_info(&self, category: &str, message_en: &str, message_zh_cn: Option<&str>) {
		self.log(2, "Core", category, message_en, message_zh_cn, None);
	}

	/// 非阻塞 Warn 日志。
	pub fn log_warn(&self, category: &str, message_en: &str, message_zh_cn: Option<&str>) {
		self.log(3, "Core", category, message_en, message_zh_cn, None);
	}

	/// 非阻塞 Error 日志。
	pub fn log_error(
		&self,
		category: &str,
		message_en: &str,
		message_zh_cn: Option<&str>,
		error: Option<&str>,
	) {
		self.log(4, "Core", category, message_en, message_zh_cn, error);
	}

	/// 非阻塞 Debug 日志。
	pub fn log_debug(&self, category: &str, message_en: &str, message_zh_cn: Option<&str>) {
		self.log(1, "Core", category, message_en, message_zh_cn, None);
	}

	/// 已丢弃（队列满 / 已关闭）的记录数。
	pub fn dropped_count(&self) -> u64 {
		self.inner.dropped.load(Ordering::Relaxed)
	}

	/// writer 已成功提交的记录数。
	pub fn written_count(&self) -> u64 {
		self.inner.written.load(Ordering::Relaxed)
	}

	/// 入队；**任何情况下都不阻塞、不写 DB**。
	fn enqueue(&self, cmd: LogCmd) {
		if self.inner.closed.load(Ordering::Relaxed) {
			self.inner.dropped.fetch_add(1, Ordering::Relaxed);
			return;
		}
		let guard = match self.inner.tx.lock() {
			Ok(guard) => guard,
			Err(poisoned) => poisoned.into_inner(),
		};
		let Some(tx) = guard.as_ref() else {
			self.inner.dropped.fetch_add(1, Ordering::Relaxed);
			return;
		};
		match tx.try_send(cmd) {
			Ok(()) => {
				self.inner.queued.fetch_add(1, Ordering::Relaxed);
			}
			Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
				self.inner.dropped.fetch_add(1, Ordering::Relaxed);
			}
		}
	}

	/// 停止接收、排空队列并等待 writer 退出（有界等待，返回是否成功 join）。
	///
	/// 顺序保证：
	/// 1. 先置 `closed`，之后所有 `log*` 调用直接计入丢弃计数（不碰队列）；
	/// 2. 取走并 drop `SyncSender`：writer 在收到 `Disconnected` 之前会先排空
	///    已入队的记录，因此不会丢失“关闭前成功入队”的日志；
	/// 3. 以 `timeout` 为上限轮询 writer 是否结束，结束后 `join` 回收线程。
	///
	/// 调用方是 `Core::shutdown`（FFI 线程），允许短暂阻塞；运行时线程从不调用。
	pub fn flush_and_join(&self, timeout: Duration) -> bool {
		self.inner.closed.store(true, Ordering::SeqCst);
		let sender = {
			let mut guard = match self.inner.tx.lock() {
				Ok(guard) => guard,
				Err(poisoned) => poisoned.into_inner(),
			};
			guard.take()
		};
		drop(sender);

		let writer = {
			let mut guard = match self.inner.writer.lock() {
				Ok(guard) => guard,
				Err(poisoned) => poisoned.into_inner(),
			};
			guard.take()
		};
		let Some(handle) = writer else {
			return true; // 已关闭或该 sink 没有 writer（测试构造）
		};

		let deadline = Instant::now() + timeout;
		while !handle.is_finished() && Instant::now() < deadline {
			std::thread::sleep(Duration::from_millis(2));
		}
		if handle.is_finished() {
			let _ = handle.join();
			true
		} else {
			eprintln!(
				"[logs] cb-log-writer did not exit within {timeout:?}; detaching \
                 (SQLite is likely blocked; queued logs may be lost)"
			);
			false
		}
	}

	/// 取一个可克隆的执行体句柄（命令面）。
	#[must_use]
	pub fn handle(&self) -> Self {
		self.clone()
	}

	/// 执行体健康快照（`get_status().health` 的日志项）。
	///
	/// 已关闭/卡死时返回 `alive = false` 与本地计数（不会 panic/阻塞过久）。
	#[must_use]
	pub fn health(&self) -> LogHealth {
		let (tx, rx) = std::sync::mpsc::sync_channel(1);
		if self.send_command(LogCmd::Health { reply: tx }).is_err() {
			return self.local_health();
		}
		rx.recv_timeout(LOG_SINK_JOIN_TIMEOUT)
			.unwrap_or_else(|_| self.local_health())
	}

	fn local_health(&self) -> LogHealth {
		LogHealth {
			alive: false,
			queued: self.inner.queued.load(Ordering::Relaxed),
			written: self.inner.written.load(Ordering::Relaxed),
			dropped: self.inner.dropped.load(Ordering::Relaxed),
		}
	}

	/// 发一条控制/查询命令（有界等待队列空位；执行体已关闭时立即报错）。
	fn send_command(&self, cmd: LogCmd) -> anyhow::Result<()> {
		let guard = match self.inner.tx.lock() {
			Ok(guard) => guard,
			Err(poisoned) => poisoned.into_inner(),
		};
		let Some(tx) = guard.as_ref() else {
			anyhow::bail!("log executor is shut down");
		};
		// 控制命令允许短暂等待（查询/清理是低频路径），但绝不无限等待。
		let deadline = Instant::now() + LOG_SINK_IDLE_POLL;
		let mut pending = cmd;
		loop {
			match tx.try_send(pending) {
				Ok(()) => return Ok(()),
				Err(TrySendError::Full(returned)) => pending = returned,
				Err(TrySendError::Disconnected(_)) => {
					anyhow::bail!("log executor is shut down");
				}
			}
			if Instant::now() >= deadline {
				anyhow::bail!("log executor queue is full");
			}
			std::thread::sleep(Duration::from_millis(1));
		}
	}

	/// 发一条带回复的命令并等待结果（有界等待，执行体死掉不会挂死调用方）。
	fn request<T>(
		&self,
		make: impl FnOnce(SyncSender<anyhow::Result<T>>) -> LogCmd,
	) -> anyhow::Result<T> {
		let (tx, rx) = std::sync::mpsc::sync_channel(1);
		self.send_command(make(tx))?;
		rx.recv_timeout(LOG_SINK_JOIN_TIMEOUT)
			.map_err(|_| anyhow::anyhow!("log executor did not reply in time"))?
	}
}

/// 日志执行体 `cb-log-writer`（§4.4.2 的第 4 个执行体）宿主句柄。
///
/// 一个 `LogExecutor` = 一条专用 writer 线程 + 有界命令队列；它**唯一**持有
/// `logs.db` 的写路径，所有访问都经 [`LogCmd`]。`LogSink` 是它可克隆的命令面句柄
/// （api/net/session 使用的仍是 `LogSink` 这个名字，旧路径不变）。
///
/// `Clone` 共享同一条 writer 线程（克隆只持 `LogSink` 的 `Arc`）：init 回滚
/// （H3）需要在保留宿主所有权的同时，把「排空并 join」登记成回滚动作；
/// `shutdown` 取走 writer handle 后重复调用返回 `true`（幂等）。
#[derive(Clone)]
pub struct LogExecutor {
	sink: LogSink,
}

impl LogExecutor {
	/// 启动执行体（默认队列容量 [`LOG_SINK_CAPACITY`] = 4096）。
	#[must_use]
	pub fn spawn(store: SharedStore) -> Self {
		Self {
			sink: LogSink::new(store),
		}
	}

	/// 启动执行体（指定队列容量；测试/注入用）。
	#[must_use]
	#[allow(dead_code)] // 调用方：执行体测试（容量注入）
	pub fn spawn_with_capacity(store: SharedStore, capacity: usize) -> Self {
		Self {
			sink: LogSink::with_capacity(store, capacity),
		}
	}

	/// 命令面句柄（可克隆给任意线程；写入非阻塞）。
	#[must_use]
	pub fn handle(&self) -> LogSink {
		self.sink.clone()
	}

	/// 健康快照。
	#[must_use]
	pub fn health(&self) -> LogHealth {
		self.sink.health()
	}

	/// 排空队列并 join 执行体线程（有界等待，返回是否成功退出）。
	pub fn shutdown(&self, timeout: Duration) -> bool {
		self.sink.flush_and_join(timeout)
	}
}

#[cfg(test)]
mod tests;
