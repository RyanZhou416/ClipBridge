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

									// 3b. C1：为每个数据 endpoint 启动独立的 accept loop。
									//
									// 每个 loop 只认领一个 Endpoint 的入站连接（quinn 每个
									// Endpoint 本来就有独立的 socket/接收循环，正是 ADR-002
									// §5.3 收益的来源）。连接在这里只完成 QUIC 握手，随后交给
									// 主循环 spawn 正常的 SessionActor（TLS/OPAQUE/TOFU 与控制
									// 会话完全相同）。
									let (data_accept_tx, data_accept_rx) = mpsc::channel(32);
									for slot in 0..transport.data_endpoint_count() {
										let transport = transport.clone();
										let tx = data_accept_tx.clone();
										tasks.spawn(async move {
											loop {
												match transport.accept_data(slot).await {
													Some(conn) => {
														if tx.send((slot, conn)).await.is_err() {
															// 主循环已退出：释放 Endpoint 引用。
															break;
														}
													}
													None => {
														// None 既可能是握手失败（endpoint 仍健康），
														// 也可能是端点已关闭；只有后者才退出。
														if transport.is_shutdown() {
															break;
														}
													}
												}
											}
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
										data_accept_rx,
										local_data_ports,
										next_data_port_rotation: 0,
									};
									// t23：就绪信号必须在进入主循环前发出（此时
									// Transport 已绑定、mDNS 已注册、数据端点已拉起）。
									let _ = ready_tx.send(Ok(()));
									// 4. 运行主循环
									manager.run().await;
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
