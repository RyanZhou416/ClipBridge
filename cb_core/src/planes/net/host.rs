// cb_core/src/planes/net/host.rs
//
// t34（G4b）：NetManager 执行体宿主 —— 唯一拥有 QUIC endpoints 与 mDNS。
// 从 `cb_core/src/net/manager.rs` 整体迁入（纯移动，零行为变更），新增 health 快照。
//
// t23（§4.4.8）：`spawn` 额外返回 [`NetReady`] 就绪信号 —— Transport/mDNS
// 初始化在 `cb-net-manager` 线程里完成，Core 必须能在有界时间内知道结果，
// 才能按“网络失败只降级不崩”进入 `Degraded`。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tokio::sync::mpsc;

/// 网络执行体初始化结果通道（§4.4.8）。
///
/// `cb-net-manager` 线程在 Transport/mDNS 初始化完成后 send 一次：
/// `Ok(())` 表示已就绪；`Err(reason)` 是可读失败原因（`Degraded` 的 health
/// 会展示它）。线程在 send 前 panic/退出时 receiver 断开，同样按失败处理。
pub(crate) struct NetReady {
	rx: std::sync::mpsc::Receiver<Result<(), String>>,
}

impl NetReady {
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

use super::data_link::DataPool;
use super::limits::{
	resolve_max_control_sessions, worker_threads_from_env, MAX_CONTROL_SESSIONS_ENV,
	MAX_INBOUND_CONTROL_SESSIONS,
};
use super::run::NetRunExit;
use super::NetCmd;
use super::NetManager;

use crate::discovery::DiscoveryService;
use crate::logs::LogSink;
use crate::planes::store::StoreHandle;
use crate::transport::Transport;

/// 网络执行体健康快照（§4.4.8）。
///
/// 纯内存快照：读时不阻塞、无副作用；`alive=false` 表示宿主线程已退出。
/// 目前未接线：调用方 = t23 的 `get_status().health`。
#[allow(dead_code)] // 调用方：t23 status().health
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NetHealth {
	pub alive: bool,
	pub sessions_total: usize,
	pub sessions_online: usize,
	pub inbound_control_sessions: usize,
	pub inbound_data_sessions: usize,
	pub pending_dials: usize,
	pub backoff_peers: usize,
}

/// 端点 accept 循环的共享骨架（控制面 / 数据面各一台，见 `spawn`）。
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
async fn drive_accept_loop<T, Make, Fut, Unusable>(
	mut next: Make,
	out: mpsc::Sender<T>,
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
	pub(crate) fn spawn(
		config: crate::api::CoreConfig,
		event_sink: Arc<dyn crate::api::CoreEventSink>,
		store: StoreHandle,
		cas: crate::cas::Cas,
		log_sink: LogSink,
		tasks: crate::runtime::CoreTasks,
	) -> anyhow::Result<(mpsc::Sender<NetCmd>, NetReady)> {
		let (cmd_tx, cmd_rx) = mpsc::channel(32);
		let (dial_tx, dial_rx) = mpsc::channel(32);
		let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

		std::thread::Builder::new()
			.name("cb-net-manager".to_string())
			.spawn(move || {
				// 1. 创建专用的 Runtime
				//
				// P1 审计：旧实现是 new_current_thread()，accept 循环、mDNS 发现、
				// 全部会话 actor、接收器与上传器都挤在同一个 OS 线程上，任何一个
				// 对等设备的同步阻塞都会让所有对等设备一起卡住（超过 6 s 心跳
				// 超时即全体掉线）。这里改为多线程运行时，让不同会话的任务真正
				// 并行推进。
				//
				// worker_threads 取值：min(available_parallelism, 8)，且不低于 2；
				// 取不到并行度时回退 2。
				//
				// 上限从 4 提到 8 的依据（release 构建、32 逻辑核、回环、纯 QUIC 基线）：
				// - 4 条并发连接：4 workers = 402 MiB/s → 8 workers = 478 MiB/s（+19%）；
				// - 4 个 endpoint：401 MiB/s → 534 MiB/s（+33%）；
				// - 单连接：195 MiB/s → 210 MiB/s（+7%）；
				// - 16 workers 相对 8 workers 无进一步收益，因此封顶 8（不取 16）。
				// 上限仍与 min(available_parallelism, …) 结合：手机 / 低核设备并行度低，
				// 会自然夹到更小的值；下限 2 保证“一个 worker 被慢任务占住时，
				// 仍有另一个 worker 推进 accept / 发现 / 心跳”。
				//
				// 可用 CB_QUIC_WORKERS 显式覆盖（见该常量注释）：单机多 Core 实验
				// 需要把每个 Core 的线程预算固定在与 CPU 容量相比明显不饱和的
				// 水平，避免把线程创建/调度争抢混进传输路径的测量；默认值保持不变。
				let worker_threads = worker_threads_from_env();
				let rt = tokio::runtime::Builder::new_multi_thread()
					.worker_threads(worker_threads)
					.enable_all()
					.build()
					.expect("Failed to build NetManager runtime");

				rt.block_on(async move {
					let ready_tx = ready_tx;
					// 2. 在 Runtime 内部进行初始化 (Transport 需要绑定 Socket)
					match Transport::new(
						0,
						&config.data_dir,
						&config.device_id,
						&config.account_uid,
					) {
						Ok(transport) => {
							let transport = Arc::new(transport);
							let port = transport.local_port().unwrap_or(0);
							let is_ipv4 = transport.is_ipv4();

							// 记录 Transport 初始化成功
							log_sink.log_info(
								"Network",
								&format!(
									"Transport initialized, local port: {port}, IPv4: {is_ipv4}"
								),
								Some(&format!(
									"传输层已初始化，本地端口: {port}，IPv4: {is_ipv4}"
								)),
							);

							// 3. 启动 Discovery
							let (disc_tx, disc_rx) = mpsc::channel(32);
							match DiscoveryService::spawn(&config, port, disc_tx) {
								Ok(discovery) => {
									// 记录 Discovery 启动成功
									log_sink.log_info(
                                        "Network",
									&format!("mDNS discovery service started, listening on port: {port}"),
                                    Some(&format!("mDNS 发现服务已启动，监听端口: {port}")),
                                    );

									// 3a. 控制端点 accept loop（N1 + N3）。
									//
									// - accept/握手在独立任务里驱动：主循环不会被别的分支
									//   取消，半开连接不会被吞（N3）；
									// - 端点死亡时 loop 退出、channel 关闭，主循环据此
									//   fail-fast，而不是在 `None` 上空转（N1）。
									let (control_accept_tx, control_accept_rx) = mpsc::channel(32);
									{
										let accept_transport = transport.clone();
										let state_transport = transport.clone();
										tasks.spawn(async move {
											drive_accept_loop(
												move || {
													let transport = accept_transport.clone();
													async move { transport.accept().await }
												},
												control_accept_tx,
												move || state_transport.is_unusable(),
											)
											.await;
										});
									}

									// 3b. C1：为每个数据 endpoint 启动独立的 accept loop。
									//
									// 每个 loop 只认领一个 Endpoint 的入站连接（quinn 每个
									// Endpoint 本来就有独立的 socket/接收循环，正是 ADR-002
									// §5.3 收益的来源）。连接在这里只完成 QUIC 握手，随后交给
									// 主循环 spawn 正常的 SessionActor（TLS/OPAQUE/TOFU 与控制
									// 会话完全相同）。
									let (data_accept_tx, data_accept_rx) = mpsc::channel(32);
									for slot in 0..transport.data_endpoint_count() {
										let accept_transport = transport.clone();
										let state_transport = transport.clone();
										let tx = data_accept_tx.clone();
										tasks.spawn(async move {
											drive_accept_loop(
												move || {
													let transport = accept_transport.clone();
													async move {
														transport
															.accept_data(slot)
															.await
															.map(|conn| (slot, conn))
													}
												},
												tx,
												move || state_transport.is_unusable(),
											)
											.await;
										});
									}
									drop(data_accept_tx);

									let local_data_ports = transport.data_ports().to_vec();
									log_sink.log_info(
										"Network",
										&format!(
											"C1 data endpoints ready: count={}, ports={:?}",
											transport.data_endpoint_count(),
											local_data_ports
										),
										Some(&format!(
											"C1 数据端点已就绪: 数量={}，端口={:?}",
											transport.data_endpoint_count(),
											local_data_ports
										)),
									);

									let max_inbound_control_sessions = {
										let raw = std::env::var(MAX_CONTROL_SESSIONS_ENV).ok();
										let max = resolve_max_control_sessions(
											raw.as_deref(),
											MAX_INBOUND_CONTROL_SESSIONS,
										);
										if let Some(raw) = raw.as_deref() {
											log_sink.log_info(
												"Network",
												&format!(
													"Inbound control session limit resolved: max={max}, \
													 {MAX_CONTROL_SESSIONS_ENV}={raw:?}"
												),
												Some(&format!(
													"入站控制会话上限: max={max}，{MAX_CONTROL_SESSIONS_ENV}={raw:?}"
												)),
											);
										}
										max
									};

									// t19：只读池由命令面句柄派生（全进程只有一份）。
									let store_reader = store.reader();
									// 主循环退出后 `log_sink` 已被移进 manager：单独留一份
									// 用来记录执行体退出（fail-fast 的可见信号）。
									let exit_log_sink = log_sink.clone();
									let manager = Self {
										config,
										transport,
										discovery,
										store,
										store_reader,
										log_sink,
										cas,
										sessions: Vec::new(),
										inbound_control_sessions: Vec::new(),
										max_inbound_control_sessions,
										pending_dials: HashSet::new(),
										backoff_map: HashMap::new(),
										known_peers: HashMap::new(),
										cmd_rx,
										discovery_rx: disc_rx,
										dial_tx,
										dial_rx,
										event_sink,
										tasks,
										data_pool: Arc::new(DataPool::default()),
										data_sessions: Vec::new(),
										control_accept_rx,
										data_accept_rx,
										local_data_ports,
										next_data_port_rotation: 0,
									};
									// t23：就绪信号必须在进入主循环前发出（此时
									// Transport 已绑定、mDNS 已注册、数据端点已拉起）。
									let _ = ready_tx.send(Ok(()));
									// 4. 运行主循环
									let exit = manager.run().await;
									if let NetRunExit::TransportUnusable { detail } = exit {
										// fail-fast 的**可见降级**信号：主循环已记 error（含原因），
										// 这里再记一条执行体退出；本线程退出后 `cmd_rx` 被 drop，
										// Core 侧 `health.executors["net"]` 会变成 CLOSED
										// （见 api/core/diagnostics.rs），不会静默消失。
										exit_log_sink.log_warn(
											"Network",
											&format!(
												"Network manager exited after transport failure: {detail}; \
												 executor health now reports CLOSED (networking degraded)"
											),
											Some(&format!(
												"网络管理器因传输故障退出：{detail}；健康面将显示 net=CLOSED（网络已降级）"
											)),
										);
									}
								}
								Err(e) => {
									log_sink.log_error(
										"Network",
										&format!("mDNS discovery service failed to start: {e}"),
										Some(&format!("mDNS 发现服务启动失败: {e}")),
										Some(&e.to_string()),
									);
									// t23：mDNS 失败 = 网络降级（不崩）；Core 侧据此进入 Degraded。
									let _ = ready_tx
										.send(Err(format!("mDNS discovery failed to start: {e}")));
								}
							}
						}
						Err(e) => {
							log_sink.log_error(
								"Network",
								&format!("Transport initialization failed: {e}"),
								Some(&format!("传输层初始化失败: {e}")),
								Some(&e.to_string()),
							);
							// t23：网络不可用 = 降级（不崩）；Core 侧进入 Degraded。
							let _ = ready_tx.send(Err(format!("transport init failed: {e}")));
						}
					}
				});
			})?;

		Ok((cmd_tx, NetReady { rx: ready_rx }))
	}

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

	/// 执行体健康快照（§4.4.8）：只读当前内存状态，不触达 store/CAS。
	///
	/// 目前未接线：调用方 = t23 的 `get_status().health`。
	#[allow(dead_code)] // 调用方：t23 status().health
	pub(crate) fn health(&self) -> NetHealth {
		NetHealth {
			alive: true,
			sessions_total: self.sessions.len(),
			sessions_online: self.sessions.iter().filter(|s| s.is_online()).count(),
			inbound_control_sessions: self.inbound_control_sessions.len(),
			inbound_data_sessions: self.data_sessions.len(),
			pending_dials: self.pending_dials.len(),
			backoff_peers: self.backoff_map.len(),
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
		(tx, NetReady { rx })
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
	//! 此后每次都立刻 `None`。旧实现会在这里 100% CPU 空转 / busy-loop。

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
			.expect("端点死亡后 accept 循环必须退出（旧实现在 None 上空转）");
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
	/// 旧实现把 `transport.accept()`（内部 await 完整握手）直接放进 `select!`：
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
