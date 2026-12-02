// cb_core/src/planes/net/run.rs
//
// 从 `cb_core/src/net/` 整体迁入 `planes::net`（纯移动，零行为变更）。
//
// 机械拆分：NetManager 主循环、C1 数据连接建立 / 回退与传输请求投递。
// 原样搬自 `net.rs`（零行为变更）。
//
// SIZE-session 阶段 4（纯 `mod` 拆分，零语义变更）：C1 数据连接的建立/回退段落
// （`try_send_transfer_request` / `fallback_to_control` / `establish_data_link_and_request`
// 与两个拨号预算常量，以及它们的专属 `use`）原样搬到 `run/data_link_job.rs`；
// 本文件只剩 NetManager 主循环 + 它构造的 `DataLinkJob` 上下文。

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::time::interval;

use super::broadcast::try_send_ctrl_to_session;
use super::data_link::{
	advertised_endpoint_list, local_endpoint_for_slot, should_use_data_link, slot_count, DataPool,
	ReserveOutcome,
};
use super::limits::{control_session_slot_available, MAX_INBOUND_DATA_SESSIONS};
use super::NetCmd;
use super::NetManager;
use data_link_job::{
	establish_data_link_and_request, fallback_to_control, try_send_transfer_request,
};

use crate::logs::LogSink;
use crate::planes::store::StoreHandle;
use crate::session::{SessionActor, SessionCmd, SessionHandle, SessionKind, SessionRole};
use crate::transport::Transport;

mod data_link_job;

/// 网络主循环的退出原因。
///
/// B4（N1/N2）：端点死亡是**不可恢复**的（quinn 的 `EndpointDriver` 丢失后
/// `accept()` 恒返回 `Ready(None)`，端点无法复活），必须 fail-fast 退出并把原因
/// 交给宿主——绝不允许主循环在 `accept() == None` 上 100% CPU 空转，也绝不静默
/// 消失。F1 起宿主是「网络监督器」：它拿到本原因后会**重建整个平面**（新
/// Transport + 新 mDNS + 新会话），而不是让网络永久退出。
pub(super) enum NetRunExit {
	/// 收到 `NetCmd::Shutdown`（或命令面关闭）：正常关闭，没有故障。
	Shutdown,
	/// Transport 端点不可用（quinn driver 丢失）：本次网络平面以**降级**退出，
	/// 监督器随后走重建循环（退避 + 可见事件 + 有界重试）。
	///
	/// `detail` 是可读原因（进 error 日志；重建期间命令 channel 保持打开，重建
	/// 成功后命令继续被新平面消费）。
	TransportUnusable { detail: String },
}

/// 后台建立一条 C1 数据连接并投递传输请求所需的全部上下文。
///
/// 建立流程放在独立 `tokio::spawn` 里：拨号 + QUIC + OPAQUE/TOFU 握手可能要
/// 几百毫秒，绝不能在 `NetManager` 主循环里 await（会拖住 accept/发现/心跳）。
struct DataLinkJob {
	transport: Arc<Transport>,
	pool: Arc<DataPool>,
	control: SessionHandle,
	peer_id: String,
	peer_ip: IpAddr,
	peer_port: u16,
	/// 连接池槽位（用于 `mark_created` / `mark_failed`）。
	slot: usize,
	/// 拨号使用的本端数据 endpoint 序号（与池槽位解耦：轮转后的列表顺序
	/// 与本地 endpoint 序号没有语义关系）。
	data_endpoint: usize,
	local_data_ports: Vec<u16>,
	config: crate::api::CoreConfig,
	event_sink: Arc<dyn crate::api::CoreEventSink>,
	store: StoreHandle,
	cas: crate::cas::Cas,
	log_sink: LogSink,
	tasks: crate::runtime::CoreTasks,
	item_id: String,
	file_id: Option<String>,
	total_bytes: u64,
	reply: oneshot::Sender<anyhow::Result<String>>,
}

impl NetManager {
	/// 端点死亡 → 记录**可见降级**信号并返回 fail-fast 退出原因。
	///
	/// 这是主循环唯一的“故障退出”出口：日志 + 退出原因（监督器随后按退避重建
	/// Transport，并发 `NET_RECOVERING`；重建期间命令 channel 保持打开）。
	fn exit_transport_unusable(&self, observed: &str) -> NetRunExit {
		let detail = self.transport.dead_reason().unwrap_or_else(|| {
			if self.transport.is_shutdown() {
				"transport already shut down".to_string()
			} else {
				"endpoint accept stream ended (quinn driver lost or endpoint closed)".to_string()
			}
		});
		let message_en = format!(
			"Network plane exiting: transport endpoint unusable ({observed}; {detail}). \
			 The net supervisor will rebuild the transport with backoff."
		);
		let message_zh_cn = format!(
			"网络平面退出：传输端点不可用（{observed}；{detail}）。\
			 网络监督器将按退避重建传输层。"
		);
		self.log_sink
			.log_error("Network", &message_en, Some(&message_zh_cn), Some(&detail));
		eprintln!("[NetManager] {message_en}");
		NetRunExit::TransportUnusable { detail }
	}

	/// 主循环：直到收到关闭命令（[`NetRunExit::Shutdown`]）或端点不可用
	/// （[`NetRunExit::TransportUnusable`]）。
	///
	/// `cmd_rx` 由监督器持有并跨重建复用：重建换的是平面（Transport/mDNS/会话），
	/// 不是命令面，因此 `Core` 侧的 `NetHandle` 在重建期间依然有效（该退避就把命令
	/// 留在队列里，新平面起来后继续消费）。
	pub(super) async fn run(&mut self, cmd_rx: &mut mpsc::Receiver<NetCmd>) -> NetRunExit {
		// 每秒检查一次，用于快速响应重连
		let mut cleanup_ticker = interval(Duration::from_secs(1));
		loop {
			tokio::select! {
				// 1. 上层命令
				cmd = cmd_rx.recv() => {
					match cmd {
						Some(NetCmd::BroadcastMeta(meta)) => self.broadcast_meta(&meta),
						Some(NetCmd::GetPeers(reply_tx)) => {
							// [New] 处理查询请求
							let peers = self.get_peers_info().await;
							let _ = reply_tx.send(peers);
						}
						Some(NetCmd::Shutdown) => {
							self.shutdown().await;
							break;
						}

						Some(NetCmd::EnsureContentCached { item_id, file_id, force: _, reply }) => {
							// 1. 查库找 owner (A 的 device_id) 与传输体积。
							// DB 查询放进 spawn_blocking：SQLite busy/慢盘不能卡住主循环。
							//
							// 【只用只读池】这两项都是**信息性**读取，不构成授权：
							// - owner 只用于选择"向哪个在线会话发起拉取"；真正的
							//   owner/准入校验在发送方的 `ContentBegin` 准入与 serve
							//   路径上（写连接），不在这里；
							// - total_bytes 只用于 C1 的“小传输走控制连接 / 大传输走
							//   数据连接池”选择。
							// 陈旧快照的后果最多是：向一个已不再是 owner 的 peer 发起
							// 拉取（对端按授权规则拒绝）或选错传输通道/体积为 0；不会
							// 放行任何内容，也不会把数据写进库。
							//
							// C1 需要 `total_bytes` 才能在"小传输走控制连接 / 大传输走数据连接池"
							// 之间做选择（阈值 16 MiB，见 net::data_link）。
							let reader = self.store_reader.clone();
							let lookup_item_id = item_id.clone();
							let lookup_file_id = file_id.clone();
							let (owner_res, total_bytes) = tokio::task::spawn_blocking(move || {
								let owner = reader.get_item_owner(&lookup_item_id).ok().flatten();
								let total_bytes = reader
									.get_item_meta_by_id(&lookup_item_id)
									.ok()
									.flatten()
									.map_or(0u64, |meta| {
										if let Some(file_id) = lookup_file_id.as_deref() {
											meta.files
												.iter()
												.find(|file| file.file_id == file_id)
												.and_then(|file| u64::try_from(file.size_bytes).ok())
												.unwrap_or_else(|| {
													u64::try_from(meta.content.total_bytes).unwrap_or(0)
												})
										} else {
											u64::try_from(meta.content.total_bytes).unwrap_or(0)
										}
									});
								(owner, total_bytes)
							})
							.await
							.unwrap_or((None, 0));
							if let Some(device_id) = owner_res {
								// 2. 找对应的控制会话（C1：数据会话不参与这里的查找，
								//    控制连接永远是 peer 的代表）。
								let control = self
									.sessions
									.iter()
									.find(|s| s.device_id() == device_id && s.is_online())
									.cloned();
								if let Some(control) = control {
									// C1：对端通告的 endpoint 列表（含控制连接哨兵 0）。
									let peer_endpoints = control.peer_data_ports();
									let peer_ip = control.remote_addr.map(|addr| addr.ip());
									let local_endpoints = self.transport.data_endpoint_count();
									let use_pool = should_use_data_link(
										total_bytes,
										&peer_endpoints,
										local_endpoints,
									) && peer_ip.is_some();
									if use_pool {
										let peer_ip = peer_ip.expect("use_pool 已要求 remote_addr 存在");
										let slots = slot_count(local_endpoints, peer_endpoints.len());
										match self.data_pool.reserve(
											&device_id,
											peer_ip,
											&peer_endpoints,
											slots,
											Some(&control),
										) {
											ReserveOutcome::Existing { slot, handle } => {
												self.log_sink.log_info(
													"Network",
													&format!(
														"C1 transfer routed to existing data link: peer={device_id}, slot={slot}, bytes={total_bytes}"
													),
													Some(&format!(
														"C1 传输已分配到已有数据连接: 设备ID={device_id}，槽位={slot}，字节={total_bytes}"
													)),
												);
												// 投递失败（连接刚好断开）→ 回退控制连接；
												// 绝不因为数据连接问题让大传输直接失败。
												let fallback_item = item_id.clone();
												let fallback_file = file_id.clone();
												if let Err(reply_tx) = try_send_transfer_request(
													&handle,
													item_id,
													file_id,
													reply,
												)
												.await
												{
													fallback_to_control(
														&control,
														fallback_item,
														fallback_file,
														reply_tx,
													)
													.await;
												}
											}
											ReserveOutcome::Control { slot } => {
												// 轮转把控制连接分配给了本次传输：直接走控制连接
												// （与引入 C1 之前的路径相同，控制面语义不变）。
												self.log_sink.log_info(
													"Network",
													&format!(
														"C1 transfer routed to control connection: peer={device_id}, slot={slot}, bytes={total_bytes}"
													),
													Some(&format!(
														"C1 传输已分配到控制连接: 设备ID={device_id}，槽位={slot}，字节={total_bytes}"
													)),
												);
												if let Err(reply_tx) = try_send_transfer_request(
													&control,
													item_id,
													file_id,
													reply,
												)
												.await
												{
													let _ = reply_tx.send(Err(anyhow::anyhow!(
														"control session command queue closed before transfer request"
													)));
												}
											}
											ReserveOutcome::Create { slot } => {
												// 懒建立：后台拨号 + 完整握手，完成后把传输投给
												// 新连接；失败则回退控制连接。
												let peer_port = peer_endpoints[slot];
												let data_endpoint =
													local_endpoint_for_slot(slot, local_endpoints);
												let job = DataLinkJob {
													transport: self.transport.clone(),
													pool: self.data_pool.clone(),
													control: control.clone(),
													peer_id: device_id.clone(),
													peer_ip,
													peer_port,
													slot,
													data_endpoint,
													local_data_ports: advertised_endpoint_list(
														&self.local_data_ports,
														0,
													),
													config: self.config.clone(),
													event_sink: self.event_sink.clone(),
													store: self.store.clone(),
													cas: self.cas.clone(),
													log_sink: self.log_sink.clone(),
													tasks: self.tasks.clone(),
													item_id,
													file_id,
													total_bytes,
													reply,
												};
												self.tasks.spawn(establish_data_link_and_request(job));
											}
											ReserveOutcome::Unavailable => {
												// 所有连接都在建立中/满载：本次走控制连接，
												// 行为与今天一致（不会阻塞或失败）。
												fallback_to_control(
													&control,
													item_id,
													file_id,
													reply,
												)
												.await;
											}
										}
									} else {
										// 小传输 / 对端不通告数据端口 / 本端 K=1：
										// 保持引入 C1 之前的行为（控制连接）。
										if let Err(reply_tx) = try_send_transfer_request(
											&control,
											item_id,
											file_id,
											reply,
										)
										.await
										{
											let _ = reply_tx.send(Err(anyhow::anyhow!(
												"session command queue closed before transfer request"
											)));
										}
									}
								} else {
									let _ = reply.send(Err(anyhow::anyhow!(
										"Device {device_id} not online"
									)));
								}
							} else {
								 let _ = reply.send(Err(anyhow::anyhow!("Item not found or no owner info")));
							}
						}

						Some(NetCmd::CancelTransfer { transfer_id }) => {
							// 广播给所有会话尝试取消（NetManager 不记录 transfer_id 属于哪个会话，
							// SessionActor 发现不是自己的会忽略）。C1 的数据会话也必须覆盖，
							// 否则分配到大传输数据连接上的取消会静默失效。
							// 多会话路径：非阻塞投递，队列满时丢弃并记日志，不阻塞主循环。
							let data_pool_sessions = self.data_pool.sessions();
							for s in self
								.sessions
								.iter()
								.chain(self.data_sessions.iter())
								.chain(data_pool_sessions.iter())
							{
								let _ = try_send_ctrl_to_session(
									s,
									SessionCmd::CancelTransfer { transfer_id: transfer_id.clone() },
									&self.log_sink,
								);
							}
						}

						Some(NetCmd::BroadcastDelete { item_id }) => {
							self.broadcast_delete(&item_id);
						}

						None => break,
					}
				}

				// 2. 发现事件
				evt = self.discovery_rx.recv() => {
					if let Some(event) = evt {
						self.handle_discovery_event(event);
					}
				}

				// 3. 拨号任务结果（拨号在独立 spawn 中执行，主循环不等待）
				outcome = self.dial_rx.recv() => {
					if let Some(outcome) = outcome {
						self.handle_dial_outcome(outcome);
					}
				}

				// 4. 入站控制连接（N3：accept/握手由独立任务驱动 —— 见 host 的
				//    `drive_accept_loop`。select! 只等待“已完成握手”的连接，
				//    别的分支先就绪时不会取消 accept、也就不会吞掉半开连接）。
				//
				//    N1：channel 关闭 = accept loop 退出（端点 driver 丢失）；
				//    此时必须 fail-fast 退出主循环，绝不在立刻 ready 的 `None`
				//    上 100% CPU 空转。
				accepted = self.control_accept_rx.recv() => {
					if let Some(conn) = accepted {
						let addr = conn.remote_address();
						// F4.1：控制端口是公开监听的，认证前的每条连接都会占用
						// 会话槽位/握手 CPU。超过上限时直接 close，绝不 spawn actor。
						if !control_session_slot_available(
							self.inbound_control_sessions.len(),
							self.max_inbound_control_sessions,
						) {
							self.log_sink.log_warn(
								"Network",
								&format!(
									"Rejecting inbound control connection: limit reached ({}), from={addr}",
									self.max_inbound_control_sessions
								),
								Some(&format!(
									"拒绝入站控制连接：已达上限 {}，来源={addr}",
									self.max_inbound_control_sessions
								)),
							);
							conn.close(0u32.into(), b"too many inbound control sessions");
						} else {
							self.log_sink.log_info(
								"Network",
							&format!("Incoming connection accepted from: {addr}, spawning server session"),
							Some(&format!("已接受入站连接: {addr}，正在创建服务器会话")),
							);
							// C1：控制连接的 server 端按接受顺序轮转自己通告的 endpoint
							// 列表（含控制连接哨兵），让并发 peer 的第 0 条连接落到
							// 不同的 endpoint。
							let advertised = self.next_advertised_endpoints();
							let handle = SessionActor::spawn_with_sink(
								SessionRole::Server,
								conn,
								self.config.clone(),
								self.event_sink.clone(),
								self.store.clone(),
								self.cas.clone(),
								None,
								self.log_sink.clone(),
								SessionKind::Control,
								advertised,
								self.tasks.clone(),
							);
							// `sessions` 用于广播/list_peers；`inbound_control_sessions`
							// 只保存 clone 用于上限计数与随会话死亡回收。
							self.sessions.push(handle.clone());
							self.inbound_control_sessions.push(handle);
						}
					} else {
						// accept 队列关闭 = 控制端点不可恢复（driver 丢失/已关闭）。
						// 记 error 并退出：可见降级，不静默、不空转。
						return self.exit_transport_unusable("control accept loop ended");
					}
				}

				// 4b. 入站数据连接（C1）：每个数据 endpoint 的 accept loop 汇总到这里。
				// 数据连接同样跑完整握手/认证，只是标记为 Data，不当成 peer 的代表。
				accepted = self.data_accept_rx.recv(), if !self.data_accept_rx.is_closed() => {
					if let Some((slot, conn)) = accepted {
						let addr = conn.remote_address();
						if self.data_sessions.len() >= MAX_INBOUND_DATA_SESSIONS {
							self.log_sink.log_warn(
								"Network",
								&format!(
									"Rejecting inbound data connection: limit reached ({MAX_INBOUND_DATA_SESSIONS}), from={addr}, slot={slot}"
								),
								Some(&format!(
									"拒绝入站数据连接：已达上限 {MAX_INBOUND_DATA_SESSIONS}，来源={addr}，槽位={slot}"
								)),
							);
							conn.close(0u32.into(), b"too many data sessions");
						} else {
							self.log_sink.log_info(
								"Network",
								&format!(
									"Inbound data connection accepted: from={addr}, data_endpoint_slot={slot}, spawning data session"
								),
								Some(&format!(
									"已接受入站数据连接: 来源={addr}，数据端点槽位={slot}，正在创建数据会话"
								)),
							);
							let handle = SessionActor::spawn_with_sink(
								SessionRole::Server,
								conn,
								self.config.clone(),
								self.event_sink.clone(),
								self.store.clone(),
								self.cas.clone(),
								None,
								self.log_sink.clone(),
								SessionKind::Data,
								// 数据连接也通告本端 endpoint（对端可能反向复用
								// 这条连接的身份信息；未轮转即可）。
								advertised_endpoint_list(&self.local_data_ports, 0),
								self.tasks.clone(),
							);
							self.data_sessions.push(handle);
						}
					}
				}

				// 5. 定期维护 (清理死链 + 管理退避)
				_ = cleanup_ticker.tick() => {
					// N1/N2 fail-fast：任何端点死亡都不可恢复（本轮不重建 Transport）。
					// 控制端点死亡会立刻从上面的 accept 队列关闭被发现；数据端点
					// 死亡由这里在 ≤1 tick 内发现，避免主循环继续跑在一个残缺的
					// Transport 上（数据 accept loop 自己也已退出）。
					if self.transport.is_unusable() {
						return self.exit_transport_unusable("periodic transport check");
					}
					self.maintain_sessions();
				}
			}
		}

		NetRunExit::Shutdown
	}
}
