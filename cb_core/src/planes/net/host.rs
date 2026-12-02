// cb_core/src/planes/net/host.rs
//
// NetManager 执行体宿主：NetworkManager 本体（唯一拥有 QUIC endpoints 与 mDNS）的
// 对外碎片 —— 就绪信号、健康快照、accept loop 骨架、关闭与健康投影。
//
// F1 起“建 Transport + 绑端口 + 起 mDNS + 起 accept loop + 构造 NetManager”这段
// **可重入初始化**整体搬到 `supervisor/plane.rs`（首启与重建共用同一份实现），
// 本文件只剩与之无关的稳定片段。监督器见 `supervisor/mod.rs`。

use super::NetManager;

/// 网络执行体初始化结果通道（§4.4.8）。
///
/// `cb-net-manager` 线程在首个网络平面就绪（Transport 已绑定、mDNS 已注册、数据
/// 端点已拉起）后 send 一次：`Ok(())` 表示已就绪；`Err(reason)` 是可读失败原因
/// （`Degraded` 的 health 会展示它）。线程在 send 前 panic/退出时 receiver 断开，
/// 同样按失败处理。
pub(crate) struct NetReady {
	rx: std::sync::mpsc::Receiver<Result<(), String>>,
}

impl NetReady {
	/// 从 `ready` 信号通道构造（唯一来源：`spawn_net_supervisor`）。
	pub(crate) fn from_receiver(rx: std::sync::mpsc::Receiver<Result<(), String>>) -> Self {
		Self { rx }
	}

	/// 有界等待就绪信号；超时/断开都算失败（绝不死等，§4.4.9 同理）。
	pub(crate) fn wait(self, timeout: std::time::Duration) -> Result<(), String> {
		match self.rx.recv_timeout(timeout) {
			Ok(Ok(())) => Ok(()),
			Ok(Err(reason)) => Err(reason),
			Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
				"network manager did not become ready within {} ms",
				timeout.as_millis()
			)),
			Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
				Err("network manager exited before reporting readiness".to_string())
			}
		}
	}
}

/// `cb-net-manager` 线程私有的会话/拨号计数（只有 NetManager 自己读得到）。
///
/// 这些数字要求“和 NetManager 的内存状态同源”，因此**不能**从查询线程投影
/// （§4.5.1 禁止查询跨执行体往返）：[`NetHealth::session_counts`] 在
/// `get_status().health.net` 里恒为 `None`（不可得 ≠ 0）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct NetSessionCounts {
	pub total: usize,
	pub online: usize,
	pub inbound_control: usize,
	pub inbound_data: usize,
	pub pending_dials: usize,
	pub backoff_peers: usize,
}

/// 网络执行体健康快照（§4.4.8 / F1：`get_status().health.net`）。
///
/// 只放**任意线程都能读**的事实（监督器原子 + 短锁），因此它是“自愈可见性”的
/// 唯一投影：重建了几次、为什么、是不是已经放弃、监督器还在不在。会话计数只有
/// NetManager 自己知道，见 [`NetSessionCounts`]。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct NetHealth {
	/// 监督器线程仍存活（`false` = 已退出/已放弃后关闭；网络再也不会回来）。
	pub alive: bool,
	/// 累计重建尝试次数（`NET_RECOVERING.attempt` 的最大值；`0` = 从未重建）。
	pub restart_attempts: u32,
	/// 最近一次重建/放弃的原因（`None` = 从未重建）。
	#[serde(skip_serializing_if = "Option::is_none")]
	pub last_restart_reason: Option<String>,
	/// 是否已放弃自动重建（连续失败达上限 → 发过 `NET_UNRECOVERABLE`）。
	pub unrecoverable: bool,
	/// 会话/拨号计数：只有 `cb-net-manager` 线程内的 NetManager 填得出来；
	/// 从 `get_status()` 投影时恒为 `None`。
	#[serde(skip_serializing_if = "Option::is_none")]
	pub session_counts: Option<NetSessionCounts>,
}

/// 端点 accept 循环的共享骨架（控制面 / 数据面各一台，见 `supervisor::plane`）。
///
/// **N3**：`Transport::accept()` 内部 await 完整 QUIC 握手；把 `transport.accept()`
/// 直接放进主循环 `select!` 时，别的分支先就绪会**丢弃**这个 future —— 已拿到的
/// `quinn::Incoming` 一起没了（quinn 不会重放）。这里把 accept 放进独立任务，主循环
/// 只从有界 channel 收**已完成握手**的连接，接受过程不会被 select 取消。
///
/// **N1/N2**：`None` 有两种来源 —— 单次握手失败（端点仍健康，继续接受）和端点死亡
/// （quinn driver 丢失，此后 `accept()` 会**立刻**永远返回 `None`）。只有后者
/// （`is_unusable()`）才退出；否则循环会在 `None` 上空转（控制面 100% CPU /
/// 数据面 busy-loop）。
pub(super) async fn drive_accept_loop<T, Make, Fut, Unusable>(
	mut next: Make,
	out: tokio::sync::mpsc::Sender<T>,
	is_unusable: Unusable,
) where
	T: Send + 'static,
	Make: FnMut() -> Fut,
	Fut: std::future::Future<Output = Option<T>>,
	Unusable: Fn() -> bool,
{
	loop {
		match next().await {
			Some(item) => {
				if out.send(item).await.is_err() {
					// 主循环已退出：释放端点引用，不留下孤儿任务。
					break;
				}
			}
			None => {
				// 握手失败可以继续；端点死亡（不可恢复）必须退出，否则就是空转。
				if is_unusable() {
					break;
				}
			}
		}
	}
}

impl NetManager {
	pub(super) async fn shutdown(&self) {
		self.discovery.shutdown().await;
		// 先关控制会话与数据会话（它们持有 Connection），再关 Transport 的
		// 全部 Endpoint；最后清空连接池，保证没有遗留的数据连接。
		for s in &self.sessions {
			s.shutdown().await;
		}
		for s in &self.data_sessions {
			s.shutdown().await;
		}
		for s in self.data_pool.take_all() {
			s.shutdown().await;
		}
		self.transport.shutdown();
	}

	/// 执行体健康快照（§4.4.8）。
	///
	/// `cb-net-manager` 线程内的完整视角：会话/拨号计数在这里是真实读数，
	/// 重建信息来自跨重建共享的监督器状态。对外的
	/// `get_status().health.net` 用的是 [`crate::net::NetHandle::health`]
	/// （同一份重建信息 + `session_counts: None`）。
	#[allow(dead_code)] // 调用方：NetManager 线程内的诊断（对外投影走 NetHandle::health）
	pub(crate) fn health(&self) -> NetHealth {
		NetHealth {
			alive: true,
			restart_attempts: self.supervisor_status.attempts(),
			last_restart_reason: self.supervisor_status.last_reason(),
			unrecoverable: self.supervisor_status.unrecoverable(),
			session_counts: Some(NetSessionCounts {
				total: self.sessions.len(),
				online: self.sessions.iter().filter(|s| s.is_online()).count(),
				inbound_control: self.inbound_control_sessions.len(),
				inbound_data: self.data_sessions.len(),
				pending_dials: self.pending_dials.len(),
				backoff_peers: self.backoff_map.len(),
			}),
		}
	}
}

#[cfg(test)]
mod net_ready_tests {
	use super::NetReady;
	use std::sync::mpsc;
	use std::time::Duration;

	fn ready_pair() -> (std::sync::mpsc::Sender<Result<(), String>>, NetReady) {
		let (tx, rx) = mpsc::channel();
		(tx, NetReady::from_receiver(rx))
	}

	#[test]
	fn ok_signal_is_reported_ready() {
		let (tx, ready) = ready_pair();
		tx.send(Ok(())).unwrap();
		assert!(ready.wait(Duration::from_millis(200)).is_ok());
	}

	#[test]
	fn failure_reason_is_preserved_for_degraded_health() {
		let (tx, ready) = ready_pair();
		tx.send(Err("mDNS discovery failed: no multicast".to_string()))
			.unwrap();
		let reason = ready.wait(Duration::from_millis(200)).unwrap_err();
		assert!(
			reason.contains("mDNS discovery failed"),
			"Degraded 原因必须可读，而不是 bool: {reason}"
		);
	}

	#[test]
	fn timeout_is_bounded_and_reported() {
		let (_tx, ready) = ready_pair();
		let started = std::time::Instant::now();
		let reason = ready.wait(Duration::from_millis(30)).unwrap_err();
		assert!(started.elapsed() < Duration::from_secs(1), "绝不死等");
		assert!(reason.contains("did not become ready"), "{reason}");
	}

	#[test]
	fn disconnected_thread_is_a_failure_not_a_hang() {
		let (tx, ready) = ready_pair();
		drop(tx);
		let reason = ready.wait(Duration::from_millis(200)).unwrap_err();
		assert!(
			reason.contains("exited before reporting readiness"),
			"{reason}"
		);
	}
}

#[cfg(test)]
mod accept_loop_tests {
	//! N1/N2/N3 回归：accept loop 的退出条件与“select 不吞连接”。
	//!
	//! 用**注入的假 accept**（`FnMut() -> Future<Output = Option<T>>`）复现 quinn
	//! 的 `driver_lost` 语义：第一次 `accept()` 就返回 `None` 并置“端点已死”标志，
	//! 此后每次都立刻 `None`。循环必须在这里退出——否则就是 100% CPU 空转。

	use super::drive_accept_loop;
	use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
	use std::time::Duration;
	use tokio::sync::mpsc;

	const TEST_TIMEOUT: Duration = Duration::from_secs(5);

	/// N1/N2：端点死亡后 accept 立刻永远返回 `None` —— 循环必须**退出**。
	#[tokio::test]
	async fn dead_endpoint_makes_accept_loop_exit_instead_of_spinning() {
		let dead = AtomicBool::new(false);
		let calls = AtomicUsize::new(0);
		let (tx, mut rx) = mpsc::channel::<u32>(4);

		let loop_fut = async {
			drive_accept_loop(
				|| {
					// 与 `Transport::accept()` 一致：None 的同时端点进入不可恢复态。
					calls.fetch_add(1, Ordering::AcqRel);
					dead.store(true, Ordering::Release);
					async { None::<u32> }
				},
				tx,
				|| dead.load(Ordering::Acquire),
			)
			.await;
		};
		tokio::time::timeout(TEST_TIMEOUT, loop_fut)
			.await
			.expect("端点死亡后 accept 循环必须退出（不得在 None 上忙等）");
		assert_eq!(
			calls.load(Ordering::Acquire),
			1,
			"只允许尝试一次 accept：循环不得空转"
		);
		assert!(
			rx.recv().await.is_none(),
			"循环退出必须关闭输出 channel，主循环据此 fail-fast"
		);
	}

	/// 单次握手失败（`None` 但端点仍健康）不能杀掉 accept 循环。
	#[tokio::test]
	async fn transient_handshake_failure_keeps_accepting() {
		let attempts = AtomicUsize::new(0);
		let (tx, mut rx) = mpsc::channel::<u32>(4);
		let loop_fut = drive_accept_loop(
			|| {
				let attempt = attempts.fetch_add(1, Ordering::AcqRel) + 1;
				async move {
					// 第 1/2 次是握手失败（None），第 3 次真的接进来，
					// 第 4 次返回 None 且 is_unusable() 为真（端点死亡）。
					if attempt == 3 {
						Some(42)
					} else {
						None
					}
				}
			},
			tx,
			|| attempts.load(Ordering::Acquire) >= 4,
		);
		let consumer = async {
			let got = rx.recv().await;
			assert_eq!(got, Some(42), "握手失败后必须继续接受真正的连接");
		};
		tokio::time::timeout(TEST_TIMEOUT, async { tokio::join!(loop_fut, consumer) })
			.await
			.expect("握手失败不得让 accept 循环卡住或退出");
		assert_eq!(attempts.load(Ordering::Acquire), 4, "前两次失败后应继续");
	}

	/// N3：accept 由独立任务驱动后，主循环 `select!` 的**其他分支先就绪**不会
	/// 吞掉已经接到的连接 —— 它留在有界 channel 里，后面的轮次仍能取到。
	///
	/// 因此 `transport.accept()`（内部 await 完整握手）不能直接放进 `select!`：
	/// 只要别处先就绪，这个 future 就被丢弃，已经拿到的 `Incoming` 一起没了。
	#[tokio::test]
	async fn accepted_connection_survives_select_picking_another_branch_first() {
		let attempts = AtomicUsize::new(0);
		let (accepted_tx, mut accepted_rx) = mpsc::channel::<u32>(4);
		let (cmd_tx, mut cmd_rx) = mpsc::channel::<()>(4);

		let loop_fut = drive_accept_loop(
			|| {
				let attempt = attempts.fetch_add(1, Ordering::AcqRel) + 1;
				async move {
					if attempt == 1 {
						Some(7) // 只接受一条，然后端点死亡退出
					} else {
						None
					}
				}
			},
			accepted_tx,
			|| attempts.load(Ordering::Acquire) > 1,
		);

		let consumer = async {
			// 两条命令先就绪：模拟 `select!` 里别的分支被优先处理。
			cmd_tx.send(()).await.expect("cmd channel");
			cmd_tx.send(()).await.expect("cmd channel");
			for round in 0..2 {
				tokio::select! {
					biased;
					_ = cmd_rx.recv() => {}
					got = accepted_rx.recv() => panic!("第 {round} 轮命令分支应优先就绪，却先收到 {got:?}"),
				}
			}
			// 命令处理完后，之前已经接到的连接仍然在队列里（没有被 select 取消吞掉）。
			let got = accepted_rx.recv().await;
			assert_eq!(
				got,
				Some(7),
				"select 先就绪时，已经接受的连接必须留在队列里"
			);
			assert!(
				accepted_rx.recv().await.is_none(),
				"accept loop 退出后队列必须关闭（主循环据此 fail-fast）"
			);
		};

		tokio::time::timeout(TEST_TIMEOUT, async { tokio::join!(loop_fut, consumer) })
			.await
			.expect("select 取消不得吞掉已接受的连接");
	}
}
