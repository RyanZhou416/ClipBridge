// cb_core/src/session/run_loop.rs
//
// t38 阶段 D（纯移动，零语义变更）：把 `run_actor` 主循环从 `actor.rs` 搬到这里，
// 让 `actor.rs` 回到 ≤600 行的骨架预算（§4.10）。
//
// 主循环里的 `select!` 分支只做「投递/状态迁移」，不在此直接做长 I/O（见 C-2 报告）。

use super::actor::*;
use super::imports::*;
use crate::api::events::CoreEvent;
use crate::session::transfer::{TransferOutcome, TransferRegistry, TransferState};

impl SessionActor {
	#[allow(clippy::too_many_arguments)]
	pub(crate) async fn run_actor(
		role: SessionRole,
		conn: Connection,
		config: Arc<CoreConfig>,
		sink: Arc<dyn CoreEventSink>,
		store: crate::planes::store::StoreHandle,
		store_reader: Arc<StoreReader>,
		cas: crate::cas::Cas,
		state_ref: Arc<Mutex<SessionState>>,
		peer_id_ref: Arc<Mutex<Option<String>>>,
		ctrl_rx: mpsc::Receiver<SessionCmd>,
		meta_rx: mpsc::Receiver<SessionCmd>,
		expected_peer_id: Option<String>,
		fingerprint: String,
		upload_tx: mpsc::Sender<UploadMsg>,
		mut upload_rx: mpsc::Receiver<UploadMsg>,
		log_sink: crate::logs::LogSink,
		kind: SessionKind,
		local_data_ports: Vec<u16>,
		peer_data_ports: Arc<Mutex<Vec<u16>>>,
		load: Arc<TransferLoad>,
		tasks: crate::runtime::CoreTasks,
	) -> Result<()> {
		// F4.2：预认证时钟从构造 actor 的那刻起算，覆盖“控制流建立 + Hello +
		// OPAQUE + TOFU”全过程。第一步 `accept_bi` 也必须有时限：否则对端可以
		// 完成 QUIC 握手后永不开控制流，把服务器卡在这个 await 上。
		let auth_started_at = now_ms();
		let handshake_timeout = handshake_timeout_from_env();
		let (send, recv) = tokio::time::timeout(handshake_timeout, async {
			match role {
				SessionRole::Client => conn.open_bi().await.context("Client open_bi failed"),
				SessionRole::Server => conn.accept_bi().await.context("Server accept_bi failed"),
			}
		})
		.await
		.map_err(|_| {
			anyhow::anyhow!(
				"Pre-auth handshake timeout: control stream not established within {}ms",
				handshake_timeout.as_millis()
			)
		})??;

		let writer = FramedWrite::new(send, CBFrameCodec);
		let reader = FramedRead::new(recv, CBFrameCodec);

		// B1：每传输独立数据流。**F4.3：accept loop 必须在认证完成（Online）后
		// 才启动**：未认证对端可以在握手期间打开 bidi 流并停在那里，若提前
		// accept，每条流都会占一个头部读取任务/流句柄；现在这些流最多停在
		// QUIC 的 `max_concurrent_bidi_streams`（32）队列里，且不会分配任何
		// 应用层资源。
		//
		// - `payload_open_rx`：已读到头部的数据流 → actor 路由；
		// - `payload_event_rx`：接收任务的完成/失败事件 → actor 收尾；
		// - `payload_accept_guard`：Online 后才创建；会话结束时 abort。
		let (payload_open_tx, mut payload_open_rx) = mpsc::channel::<PayloadOpened>(16);
		let mut payload_open_tx = Some(payload_open_tx);
		let (payload_event_tx, mut payload_event_rx) = mpsc::channel::<PayloadEvent>(32);

		// 记录会话创建
		log_sink.log_info(
			"Session",
			&format!("Session actor spawned: role={role:?}, fingerprint={fingerprint}"),
			Some(&format!(
				"会话执行器已创建: 角色={role:?}，指纹={fingerprint}"
			)),
		);

		// 最终化任务 → actor 的完成事件通道。容量足够覆盖 MAX_CONCURRENT_RECEIVERS
		// 同时完成的情况；即使满了，发送端在独立任务里 await，也不会阻塞主循环。
		let (receiver_done_tx, mut receiver_done_rx) = mpsc::channel::<ReceiverDone>(32);

		let mut actor = Self {
			role,
			writer,
			reader,
			// S2：控制面写超时/失败的粘滞标记（见 `SessionActor::send_ctrl`）。
			ctrl_write_failed: false,
			config,
			sink,
			store,
			store_reader,
			log_sink,
			state_ref,
			peer_id_ref,
			state: SessionState::TransportReady,
			peer_identity: PeerIdentity::with_expected(expected_peer_id),
			remote_fingerprint: fingerprint,
			last_active_at: now_ms(),
			auth_started_at,
			handshake_timeout,
			opaque_client_state: None,
			opaque_server_state: None,
			receivers: HashMap::new(),
			senders: HashMap::new(),
			cas,
			tasks,
			upload_tx,
			receiver_done_tx,
			conn,
			payload_event_tx,
			pending_payloads: HashMap::new(),
			cancelled_payloads: HashMap::new(),
			payload_stream_budget: Arc::new(Semaphore::new(MAX_PAYLOAD_STREAMS_PER_SESSION)),
			kind,
			local_data_ports,
			peer_data_ports,
			load,
			transfer_registry: TransferRegistry::new(),
		};

		// §4.4.5 双 lane 的接收端是**局部变量**（不进 SessionActor）：select! 里只有
		// 字段级借用才不会与 actor.reader.next() 的 &mut self.reader 冲突。
		let mut ctrl_rx = ctrl_rx;
		let mut meta_rx = meta_rx;
		let mut ctrl_open = true;
		let mut meta_open = true;

		actor.start_handshake().await?;

		let mut heartbeat_ticker = interval(HEARTBEAT_INTERVAL);
		heartbeat_ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

		// F4.3：Online 之前保持为 None；一旦认证完成，在 select 循环末尾启动
		// payload accept loop（不是会话开始时）。Guard 保证无论 run_actor 从哪条
		// 路径退出，accept loop 都会被 abort。
		let mut payload_accept_guard: Option<TaskAbortGuard> = None;

		let run_result: Result<()> = async {
			loop {
				tokio::select! {
					// 1. 网络消息
					msg = actor.reader.next() => {
						match msg {
							Some(Ok(frame)) => {
								actor.last_active_at = now_ms();
								if let Err(e) = actor.handle_frame(frame).await {
									 eprintln!("[Session] Frame error: {e:?}");
									 // 严重错误断开连接
									 return Err(e);
								}
							}
							Some(Err(e)) => return Err(e),
							None => break, // EOF
						}
					}

					// 2. 本地命令（§4.4.5 双 lane：ctrl 优先；两条都关闭 → 退出主循环）
					next_cmd = next_lane_cmd(&mut ctrl_rx, &mut meta_rx, &mut ctrl_open, &mut meta_open) => {
						let Some(cmd) = next_cmd else { break };
						match cmd {
							SessionCmd::SendMeta(mut meta) => {
								if actor.state == SessionState::Online {
									// 出站策略：share_to_peer=false 的对端不广播元数据。
									// net.rs 的 broadcast_meta 只处理全局 DenyAll，这里按会话逐对端拦截。
									if !actor.outbound_share_allowed().await? {
										let device_id = actor
											.peer_identity
											.committed()
											.unwrap_or("unknown")
											.to_string();
										actor.log_sink.log_warn(
											"Session",
											&format!("Metadata broadcast skipped by share_to_peer policy: device_id={device_id}, item_id={}", meta.item_id),
											Some(&format!("共享策略禁止向该设备广播元数据: 设备ID={device_id}，项目ID={}", meta.item_id)),
										);
									} else {
										let msg_id = uuid::Uuid::new_v4().to_string();
										let item_id = meta.item_id.clone();
										let device_id = actor
											.peer_identity
											.committed()
											.unwrap_or("unknown")
											.to_string();

										// 不要把发送端的本地路径告诉接收端
										meta.strip_local_paths();

										actor.log_sink.log_info(
												"Session",
												&format!("Metadata sent to peer: device_id={device_id}, item_id={item_id}, msg_id={msg_id}"),
												Some(&format!("元数据已发送至对等设备: 设备ID={device_id}，项目ID={item_id}，消息ID={msg_id}")),
										);

										actor.send_ctrl(CtrlMsg::ItemMeta {
											msg_id: Some(msg_id),
											item: *meta
										}).await?;
									}
								}
							}
							SessionCmd::Shutdown => {
								let _ = actor.send_ctrl(CtrlMsg::Close {
									msg_id: Some(uuid::Uuid::new_v4().to_string()),
									reason: "Shutdown".into()
								}).await;
								break;
							}
							SessionCmd::RequestTransfer { item_id, file_id, reply_tx } => {
								// M3: B 端发起拉取。
								//
								// 过渡路径（t18 起废弃）：没有外部传入的 transfer_id，
								// 由 actor 自己生成 —— 与 `cb_ensure_content_cached` 在
								// 边界生成的 id 对不上（§4.5.6 使用约束 3）。新代码必须走
								// `RequestTransferWithId`。TODO(t21/net-owner):
								// `cb_core/src/net/mod.rs` 的 `try_send_transfer_request`
								// 全部切到新变体后删除本分支与旧变体。
								let _ = actor
									.start_pull_request(item_id, file_id, None, reply_tx)
									.await;
							}
							SessionCmd::RequestTransferWithId {
								item_id,
								file_id,
								transfer_id,
								reply_tx,
							} => {
								// §4.5.1/§4.5.6：transfer_id 由调用边界生成并立即返回给壳，
								// 事件 `CONTENT_CACHED.transfer_id` 与返回值必须是同一个 id。
								// actor **不得**自己再造一个。
								let _ = actor
									.start_pull_request(
										item_id,
										file_id,
										Some(transfer_id),
										reply_tx,
									)
									.await;
							}
							SessionCmd::CancelTransfer { transfer_id } => {
								actor.handle_local_cancel(transfer_id).await?;
							}
							SessionCmd::SendDelete { item_id } => {
								if actor.state == SessionState::Online {
									actor.send_ctrl(CtrlMsg::ItemDelete {
										msg_id: Some(uuid::Uuid::new_v4().to_string()),
										item_id,
									}).await?;
								}
							}
						}
					}

					Some(msg) = upload_rx.recv() => {
						match msg {
							UploadMsg::Done { transfer_id, bytes } => {
								// 顺序契约：发送端先 finish() 数据流，再发 ContentEnd。
								// 接收端把 FIN 当"字节全部到达"、把 ContentEnd 当"可以最终化"。
								actor.send_ctrl(CtrlMsg::ContentEnd { req_id: transfer_id.clone() }).await?;
								// 每个传输只写一条汇总日志（替代原先每 256 KiB 一条的 debug 日志）
								if let Some(state) = actor.senders.remove(&transfer_id) {
									let elapsed_ms = now_ms() - state.started_ts_ms;
									actor.log_sink.log_info(
										"Session",
										&format!(
											"Outbound transfer completed: transfer_id={transfer_id}, bytes={}, elapsed_ms={elapsed_ms}",
											state.bytes_sent.max(bytes)
										),
										Some(&format!(
											"出站传输已完成: 传输ID={transfer_id}，字节数={}，耗时={elapsed_ms}ms",
											state.bytes_sent.max(bytes)
										)),
									);
								}
								// t20 B-2：出站完成走唯一收口（Streaming→Finalizing→Committed）。
								let _ = actor
									.transfer_registry
									.transition(&transfer_id, TransferState::Finalizing);
								let _ = actor
									.transfer_finish(&transfer_id, TransferOutcome::Committed);
							}
							UploadMsg::Error { transfer_id, bytes, err } => {
								// 数据流失败只影响本次传输（不再像旧实现那样让 actor 主循环
								// 带着错误返回、直接终止会话）。用非致命的 ContentCancel 通知
								// 对端停止等待，并在本地记录一条失败汇总。
								if let Some(state) = actor.senders.remove(&transfer_id) {
									let elapsed_ms = now_ms() - state.started_ts_ms;
									actor.log_sink.log_warn(
										"Session",
										&format!(
											"Outbound transfer aborted: transfer_id={transfer_id}, bytes={}, elapsed_ms={elapsed_ms}, error={err}",
											state.bytes_sent.max(bytes)
										),
										Some(&format!(
											"出站传输已中止: 传输ID={transfer_id}，字节数={}，耗时={elapsed_ms}ms，错误={err}",
											state.bytes_sent.max(bytes)
										)),
									);
								}
								let _ = actor
									.send_ctrl(CtrlMsg::ContentCancel {
										req_id: transfer_id.clone(),
										reason: format!("sender payload stream failed: {err}"),
									})
									.await;
								// t20 B-2：失败收口（发 TRANSFER_FAILED，释放资源）。
								let _ = actor.transfer_finish(
									&transfer_id,
									TransferOutcome::Failed {
										code: crate::api::error::ErrorCode::IoError,
										message: Some(err.clone()),
									},
								);
								eprintln!("[Session] Upload error for {transfer_id}: {err}");
							}
						}
					}

					// 3. 心跳
					_ = heartbeat_ticker.tick() => {
						actor.tick_heartbeat().await?;
						// 每 2s 顺带回收空闲超时的入站传输（避免 tmp 文件 / fd 泄漏），
						// 以及等待注册/等待数据流的过期占位符。
						actor.sweep_idle_receivers().await;
					}

					// 4. 入站最终化完成事件（flush/close/commit/materialize 在独立任务里做）
					Some(done) = receiver_done_rx.recv() => {
						actor.handle_receiver_done(done).await?;
					}

					// 5. 已读到头部的入站数据流：路由到对应 receiver（或暂存等 ContentBegin）
					opened = payload_open_rx.recv() => {
						if let Some(opened) = opened {
							actor.handle_payload_opened(opened).await?;
						}
					}

					// 6. 接收任务的 FIN / 失败事件
					Some(evt) = payload_event_rx.recv() => {
						actor.handle_payload_event(evt).await?;
					}
				}

				// F4.3：认证完成后的第一轮循环才启动数据流 accept loop。
				// 未认证对端即使提前 open_bi，也只会停在 QUIC 层（受
				// max_concurrent_bidi_streams=32 限制），不会占用这里的
				// 头部读取任务/流句柄。
				if actor.state == SessionState::Online && payload_accept_guard.is_none() {
					if let Some(opened_tx) = payload_open_tx.take() {
						payload_accept_guard = Some(TaskAbortGuard::new(
							spawn_payload_accept_loop(
								actor.conn.clone(),
								opened_tx,
								actor.log_sink.clone(),
								actor.tasks.clone(),
							),
						));
						actor.log_sink.log_info(
							"Session",
							&format!(
								"Payload accept loop started after authentication: kind={:?}",
								actor.kind
							),
							Some(&format!(
								"认证完成后已启动数据流 accept loop: 会话类型={:?}",
								actor.kind
							)),
						);
					}
				}

				// C1：每推进一次状态就把"本连接活跃传输数"写给连接池。
				// 放在 select 之后（而不是每个分支里）保证 receivers/senders 的
				// 增删（含 cross-task 的 receiver_done / payload_event）都会被覆盖。
				actor
					.load
					.store(actor.receivers.len() + actor.senders.len());
			}
			Ok(())
		}
		.await;

		// 停止数据流 accept loop（`_payload_accept_guard` 也会在函数返回时兜底 abort），
		// 并显式关闭连接。
		//
		// 为什么要显式 close：accept loop / 头部读取任务 / 数据流接收任务都可能仍
		// 持有 quinn 的 stream/connection 引用；仅依赖"最后一个 handle drop 时隐式
		// 关闭"会让连接一直活到头部读取超时（10s），对端迟迟看不到断开。显式 close
		// 会立即向对端发送 CONNECTION_CLOSE 并让所有数据流复位。
		actor.conn.close(0u32.into(), b"session terminated");

		actor.update_state(SessionState::Terminated);
		// C1：连接没了，负载归零，避免池里残留"永远很忙"的死连接。
		actor.load.store(0);
		// 数据会话（C1）不对外发 PEER_OFFLINE：同一设备仍由控制会话代表，
		// 否则外壳会在每次数据连接重建时看到设备反复消失/重连。
		if actor.kind == SessionKind::Control {
			if let Some(did) = actor.peer_identity.committed() {
				let reason = match &run_result {
					Ok(()) => "Connection closed".to_string(),
					Err(e) => format!("Error: {e}"),
				};
				{
					let log_level = if run_result.is_ok() { 2 } else { 4 }; // Info or Error
					if log_level == 2 {
						actor.log_sink.log_info(
							"Session",
							&format!("Session terminated: device_id={did}, reason={reason}"),
							Some(&format!("会话已终止: 设备ID={did}，原因={reason}")),
						);
					} else {
						actor.log_sink.log_error(
							"Session",
							&format!(
								"Session terminated due to error: device_id={did}, error={reason}"
							),
							Some(&format!("会话因错误终止: 设备ID={did}，错误={reason}")),
							Some(&reason),
						);
					}
				}
				// C-1（t38）：只构造类型化事件；信封/序号由事件泵补。
				crate::session::events::emit(
					&actor.sink,
					&CoreEvent::PeerOffline {
						device_id: did.to_string(),
						reason,
					},
				);
			}
		}
		run_result
	}
}
/// §4.4.5：会话命令的**双 lane 消费**（ctrl 不可丢 / meta 可丢）。
///
/// 取自由函数而不是 `SessionActor` 方法：`select!` 里必须只借用局部变量，
/// 否则 `&mut self` 会与同一 `select!` 里 `actor.reader.next()` 的 `&mut self.reader` 冲突。
///
/// - `biased`：ctrl 有积压时优先处理控制命令 —— 取消/停机/带 reply 的请求
///   不能被持续的元数据广播饿死；
/// - 单条 lane 关闭：置位后继续服务另一条（可能只是没人再发元数据了）；
/// - 两条都关闭：返回 `None`，调用方退出主循环。
async fn next_lane_cmd(
	ctrl_rx: &mut mpsc::Receiver<SessionCmd>,
	meta_rx: &mut mpsc::Receiver<SessionCmd>,
	ctrl_open: &mut bool,
	meta_open: &mut bool,
) -> Option<SessionCmd> {
	loop {
		if !*ctrl_open && !*meta_open {
			return None;
		}
		// `(is_ctrl, msg)`：区分是哪条 lane 返回的 `None`，只关闭对应那条。
		let (is_ctrl, next) = tokio::select! {
			biased;
			cmd = ctrl_rx.recv(), if *ctrl_open => (true, cmd),
			cmd = meta_rx.recv(), if *meta_open => (false, cmd),
		};
		match (is_ctrl, next) {
			(_, Some(cmd)) => return Some(cmd),
			(true, None) => *ctrl_open = false,
			(false, None) => *meta_open = false,
		}
	}
}
