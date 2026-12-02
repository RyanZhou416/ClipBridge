// cb_core/src/planes/net/supervisor/handle.rs
//
// 网络自愈的**跨重建共享状态**与对外的稳定命令面。
//
// 这两样东西必须活得比任何一个“平面”（Transport + mDNS + 会话）更久：
// - `NetSupervisorStatus`：重建了几次、最近一次为什么、是否已放弃。原子 + 短锁，
//   任何查询线程都能直接读（`get_status().health.net`），不跨执行体往返（§4.5.1）。
// - `NetHandle`：Core 侧持有的唯一网络命令面。重建换的是平面，不是句柄，因此
//   `Inner::net` 在整个 Core 生命周期里不需要换 sender/加锁。

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::super::host::NetHealth;
use super::super::NetCmd;

/// 监督器的跨重建共享状态（`get_status().health.net` 直接读：只有原子与短锁）。
///
/// 为什么单独一份：`NetManager` 活在 `cb-net-manager` 线程里、重建时被整个替换；
/// 而“重建了几次、最近一次为什么、是否已放弃”必须**跨重建存活**，并且能被任意
/// 查询线程无锁读取（§4.5.1：查询不得跨执行体往返）。
#[derive(Debug, Default)]
pub(crate) struct NetSupervisorStatus {
	/// 累计重建尝试次数（= 最近一条 `NET_RECOVERING.attempt`）。
	attempts: AtomicU32,
	/// 是否已放弃自动重建（连续失败达上限，发过 `NET_UNRECOVERABLE`）。
	unrecoverable: AtomicBool,
	/// 最近一次重建/放弃的原因（可读诊断；`None` = 从未重建）。
	last_reason: Mutex<Option<String>>,
}

impl NetSupervisorStatus {
	#[must_use]
	pub(crate) fn attempts(&self) -> u32 {
		self.attempts.load(Ordering::Acquire)
	}

	#[must_use]
	pub(crate) fn unrecoverable(&self) -> bool {
		self.unrecoverable.load(Ordering::Acquire)
	}

	#[must_use]
	pub(crate) fn last_reason(&self) -> Option<String> {
		self.last_reason
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
			.clone()
	}

	pub(super) fn note_attempt(&self, attempt: u32, reason: &str) {
		self.attempts.store(attempt, Ordering::Release);
		self.set_reason(reason);
	}

	pub(super) fn mark_unrecoverable(&self, reason: &str) {
		self.unrecoverable.store(true, Ordering::Release);
		self.set_reason(reason);
	}

	fn set_reason(&self, reason: &str) {
		*self
			.last_reason
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reason.to_string());
	}
}

/// 面向 Core 的**唯一**网络命令面（跨重建稳定）。
///
/// 重建只替换“平面”（Transport + mDNS + 会话），不替换本句柄：`Inner::net` 在整个
/// Core 生命周期里持有同一份 sender。因此：
/// - `is_closed()` = **监督器线程已退出**（网络再也不会回来），而不是“这一轮的网络
///   执行体死了”——重建期间它保持 `false`，命令在 channel 里排队等新平面接管；
/// - 放弃了重建（`NET_UNRECOVERABLE`）时它仍然 `false`：命令面继续以“网络不可用”
///   应答（见 `drain_when_unrecoverable`），健康面显示 `DEGRADED` 而不是 `CLOSED`。
#[derive(Clone)]
pub struct NetHandle {
	cmd_tx: mpsc::Sender<NetCmd>,
	status: Arc<NetSupervisorStatus>,
	/// 监督器线程句柄（阶段 4 的 DrainNet 要在阶段预算内 join 它）。
	supervisor: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
}

impl NetHandle {
	#[must_use]
	pub(crate) fn new(
		cmd_tx: mpsc::Sender<NetCmd>,
		status: Arc<NetSupervisorStatus>,
		supervisor: Option<std::thread::JoinHandle<()>>,
	) -> Self {
		Self {
			cmd_tx,
			status,
			supervisor: Arc::new(Mutex::new(supervisor)),
		}
	}

	/// 非阻塞投递（与 `mpsc::Sender::try_send` 同语义：`Full` = 可重试，`Closed` = 停机）。
	pub(crate) fn try_send(&self, cmd: NetCmd) -> Result<(), mpsc::error::TrySendError<NetCmd>> {
		self.cmd_tx.try_send(cmd)
	}

	/// 阻塞投递（与 `mpsc::Sender::send` 同语义；只给“必须送达”的既有调用点用）。
	// 调用方：`api/tests/m3_content.rs`（内容广播路径的单测），因此生产构建里未使用。
	#[allow(dead_code)]
	pub(crate) async fn send(&self, cmd: NetCmd) -> Result<(), mpsc::error::SendError<NetCmd>> {
		self.cmd_tx.send(cmd).await
	}

	/// 命令面是否已关闭（= 监督器线程退出、网络再也不会回来）。
	#[must_use]
	pub(crate) fn is_closed(&self) -> bool {
		self.cmd_tx.is_closed()
	}

	/// 命令队列已用槽位（健康面读数；容量 32，读的是 sender 的容量快照）。
	#[must_use]
	pub(crate) fn queue_depth(&self) -> usize {
		self.cmd_tx
			.max_capacity()
			.saturating_sub(self.cmd_tx.capacity())
	}

	/// 监督器线程是否已结束。
	#[must_use]
	pub(crate) fn supervisor_finished(&self) -> bool {
		let guard = self
			.supervisor
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		match guard.as_ref() {
			None => true,
			Some(handle) => handle.is_finished(),
		}
	}

	/// 有界 join 监督器线程：`false` = 超过 `timeout` 仍未退出。
	///
	/// 超时即**放弃等待**（句柄 detach），与 §4.4.9「超时即放弃并记录哪个执行体未
	/// 按时退出，绝不死等」一致；调用方负责把它写进关闭报告。重复调用在第一次
	/// `take()` 之后就返回 `true`（已经没有人可等了）。
	pub(crate) fn join_supervisor(&self, timeout: Duration) -> bool {
		let Some(handle) = self
			.supervisor
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
			.take()
		else {
			return true;
		};
		let deadline = Instant::now() + timeout;
		loop {
			if handle.is_finished() {
				let _ = handle.join();
				return true;
			}
			if Instant::now() >= deadline {
				return false;
			}
			std::thread::sleep(Duration::from_millis(2));
		}
	}

	/// 健康快照（监督器视角，可被任意线程读取）。
	#[must_use]
	pub(crate) fn health(&self) -> NetHealth {
		NetHealth {
			alive: !self.is_closed(),
			restart_attempts: self.status.attempts(),
			last_restart_reason: self.status.last_reason(),
			unrecoverable: self.status.unrecoverable(),
			// 会话/拨号计数只有 `cb-net-manager` 线程里的 NetManager 读得到，
			// 查询线程拿到的快照里必须是 `None`（不可得 ≠ 0）。
			session_counts: None,
		}
	}
}
