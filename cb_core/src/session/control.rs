// cb_core/src/session/control.rs
//
// 阶段 D（纯移动，零语义变更）：把 `handle_control_msg` 从 `actor.rs` 搬到这里，
// 让 `actor.rs` 回到 ≤600 行的骨架预算（§4.10）。控制消息的鉴权入口/分发逻辑本身未改；
// 主循环与 `run_actor` 在 `run_loop.rs`。

use super::actor::*;
use super::imports::*;
use crate::api::events::CoreEvent;
use crate::session::transfer::TransferOutcome;

impl SessionActor {
	pub(crate) async fn handle_control_msg(&mut self, msg: CtrlMsg) -> Result<()> {
		// 唯一鉴权入口：未认证前只放行白名单消息（握手/协议控制），
		// 其余业务消息统一在这里拒绝并终止会话。
		if !ctrl_is_pre_auth_allowed(&msg) {
			self.require_online(ctrl_msg_kind(&msg)).await?;
		}
		match msg {
			CtrlMsg::Hello {
				device_id,
				account_uid,
				msg_id,
				protocol_version,
				device_name,
				data_ports,
				..
			} => {
				if self.role == SessionRole::Server {
					// 协议版本闸门：bincode→postcard 迁移后线格式不兼容，
					// 版本不一致必须立刻回错并断开，不能继续握手。
					if protocol_version != PROTOCOL_VERSION {
						let _ = self
							.send_ctrl(CtrlMsg::Error {
								reply_to: msg_id,
								code: "PROTOCOL_VERSION_MISMATCH".into(),
								message: Some(format!(
									"local protocol_version={PROTOCOL_VERSION}, remote={protocol_version}"
								)),
							})
							.await;
						anyhow::bail!(
							"Protocol version mismatch: local={PROTOCOL_VERSION}, remote={protocol_version}"
						);
					}
					// Hello 只允许在握手初始状态接收一次：已认证会话上再次收到 Hello
					// 属于协议违规，绝不能借此重置状态机或覆盖 peer_identity。
					if self.state != SessionState::Handshaking(HandshakeStep::WaitingForHello) {
						let _ = self
							.send_ctrl(CtrlMsg::Error {
								reply_to: msg_id,
								code: "UNEXPECTED_HELLO".into(),
								message: Some(format!(
									"Hello not allowed in state {:?}",
									self.state
								)),
							})
							.await;
						anyhow::bail!("Unexpected Hello in state {:?}", self.state);
					}
					self.log_sink.log_info(
                            "Session",
                            &format!("Hello message received: remote_device_id={device_id}, remote_account_uid={account_uid}"),
                            Some(&format!("Hello 消息已接收: 远程设备ID={device_id}，远程账号={account_uid}")),
					);
					// S1：自称本机/空/非法的 device_id 一律拒绝（详见该方法文档）。
					self.reject_invalid_hello_device(msg_id.clone(), &device_id)
						.await?;
					if account_uid != self.config.account_uid {
						self.log_sink.log_error(
                                "Session",
                                &format!("Account verification failed (uid mismatch): remote_device_id={device_id}, remote_uid={account_uid}, local_uid={}",
                                        self.config.account_uid),
                                Some(&format!("账号验证失败（账号不匹配）: 远程设备ID={device_id}，远程账号={account_uid}，本地账号={}",
                                        self.config.account_uid)),
                                Some("AUTH_ACCOUNT_UID_MISMATCH"),
						);
						let _ = self
							.send_ctrl(CtrlMsg::AuthFail {
								reply_to: msg_id.clone(),
								code: "AUTH_ACCOUNT_UID_MISMATCH".into(),
							})
							.await;
						let _ = self
							.send_ctrl(CtrlMsg::Close {
								msg_id: None,
								reason: "Auth failed".into(),
							})
							.await;
						anyhow::bail!("Auth failed: uid mismatch");
					}
					// 只记录待验证 ID；OPAQUE + TOFU 通过前不发布到 SessionHandle。
					self.peer_identity.note_pending(device_id.clone())?;
					// F4：记录对端展示名（纯展示字段，非法即丢弃，绝不影响握手结果）。
					self.set_peer_device_name(sanitize_hello_device_name(device_name.as_deref()));
					// C1：记录对端通告的数据端口（空列表 = 对端只有控制连接）。
					self.set_peer_data_ports(data_ports);
					self.log_sink.log_info(
                            "Session",
                            &format!("Account verification completed: remote_device_id={device_id}, verified=true"),
                            Some(&format!("账号验证已完成: 远程设备ID={device_id}，已验证=true")),
					);
					self.send_ctrl(CtrlMsg::HelloAck {
						reply_to: msg_id,
						server_device_id: self.config.device_id.clone(),
						protocol_version: PROTOCOL_VERSION,
						// F4：把本端展示名回给对端（与 Hello 同一份白名单。
						device_name: self.advertised_device_name(),
						data_ports: self.local_data_ports.clone(),
					})
					.await?;
					self.update_state(SessionState::Handshaking(HandshakeStep::OpaqueStart));
				}
			}
			CtrlMsg::HelloAck {
				server_device_id,
				protocol_version,
				device_name,
				data_ports,
				..
			} => {
				if self.role == SessionRole::Client {
					// 客户端侧同样校验线格式版本，版本不一致直接终止。
					if protocol_version != PROTOCOL_VERSION {
						let _ = self
							.send_ctrl(CtrlMsg::Error {
								reply_to: None,
								code: "PROTOCOL_VERSION_MISMATCH".into(),
								message: Some(format!(
									"local protocol_version={PROTOCOL_VERSION}, remote={protocol_version}"
								)),
							})
							.await;
						anyhow::bail!(
							"Protocol version mismatch: local={PROTOCOL_VERSION}, remote={protocol_version}"
						);
					}
					// 只接受对第一个 Hello 的应答；重复 HelloAck 不能重置 OPAQUE 状态机。
					ensure_handshake_step(
						&self.state,
						&HandshakeStep::WaitingForHelloAck,
						"HelloAck",
					)?;
					self.log_sink.log_info(
                            "Session",
                            &format!("Hello message received: remote_device_id={server_device_id}, remote_account_uid=N/A"),
                            Some(&format!("Hello 消息已接收: 远程设备ID={server_device_id}，远程账号=N/A")),
					);
					// F2：验证服务端自称的 ID 是否等于拨号目标；同时只放进
					// pending，OPAQUE + TOFU 成功后才 commit。
					self.peer_identity.note_pending(server_device_id.clone())?;
					// F4：记录服务端展示名（纯展示字段，非法即丢弃）。
					self.set_peer_device_name(sanitize_hello_device_name(device_name.as_deref()));
					// C1：记录服务端通告的数据端口（空列表 = 服务端只有控制连接）。
					self.set_peer_data_ports(data_ports);
					self.start_opaque_login().await?;
				}
			}
			CtrlMsg::OpaqueStart { opaque: bytes, .. } => {
				if self.role == SessionRole::Server {
					self.handle_opaque_start(&bytes).await?;
				}
			}
			CtrlMsg::OpaqueResponse { opaque: bytes, .. } => {
				if self.role == SessionRole::Client {
					self.handle_opaque_response(&bytes).await?;
				}
			}
			CtrlMsg::OpaqueFinish {
				msg_id,
				opaque: bytes,
				..
			} => {
				if self.role == SessionRole::Server {
					self.handle_opaque_finish(&bytes).await?;
					if let Err(e) = self.perform_tofu_check_async().await {
						let _ = self
							.send_ctrl(CtrlMsg::Error {
								reply_to: msg_id.clone(),
								code: "POLICY_REJECT".into(),
								message: Some(e.to_string()),
							})
							.await;
						return Err(e);
					}
					// OPAQUE + TOFU 都成功后才承认对端身份。
					let committed = self.peer_identity.commit()?;
					self.publish_remote_id(committed);
					self.send_ctrl(CtrlMsg::AuthOk {
						reply_to: msg_id,
						session_flags: AuthSessionFlags {
							account_verified: true,
						},
					})
					.await?;
					self.transition_to_online();
				}
			}
			CtrlMsg::AuthOk { .. } => {
				if self.role == SessionRole::Client {
					// F2：只有在 OPAQUE 客户端 login 完成（WaitingAuthOk）之后才接受
					// AuthOk；否则恶意服务端可以在 HelloAck 后立刻回 AuthOk 骗取
					// TOFU 固定与 Online 状态。TOFU 成功后才提交对端身份。
					// TOFU 走 `cb-store` 命令面（`TofuPin` 在同一临界区读+写）。
					// 闭包是 `move` 且返回的 future 必须自持有 `StoreHandle` 的 clone，
					// 否则 `tofu_check_and_pin(&store, ..)` 的借用活不过闭包调用。
					let store = self.store.clone();
					let account_uid = self.config.account_uid.clone();
					let fingerprint = self.remote_fingerprint.clone();
					let committed = finish_client_auth_ok(
						&self.state,
						&mut self.peer_identity,
						move |device_id| {
							let store = store.clone();
							let account_uid = account_uid.clone();
							let fingerprint = fingerprint.clone();
							let device_id = device_id.to_string();
							async move {
								tofu_check_and_pin(&store, account_uid, device_id, fingerprint)
									.await
							}
						},
					)
					.await?;
					self.publish_remote_id(committed);
					self.update_state(SessionState::AccountVerified);
					self.transition_to_online();
				}
			}
			CtrlMsg::AuthFail { code, .. } => anyhow::bail!("Remote AuthFail: {code}"),
			CtrlMsg::Ping { ts, msg_id } => {
				self.send_ctrl(CtrlMsg::Pong {
					reply_to: msg_id,
					ts,
				})
				.await?;
			}
			CtrlMsg::Pong { .. } => {}
			CtrlMsg::ItemMeta {
				mut item, msg_id, ..
			} => {
				// F1：`files[].local_path` 是 hostile input（会让本机把任意文件
				// 流给对端，UNC 还会触发 SMB 认证）。先剥离再校验/落库/发事件；
				// 同时记录警告，不打印攻击者可控的路径本身。
				let stripped_local_paths = item.strip_local_paths();
				// F12：peer-controlled 元数据在落库前做 O(1) 逻辑上限校验。
				// 失败只丢弃这一条元数据（CORE_ERROR + 计数 warn），绝不 `?` ——
				// 否则一条超大 ItemMeta 就能让整个会话断开。
				if let Err(violation) = validate_inbound_item_meta(&item) {
					self.log_sink.log_warn(
						"Session",
						&format!(
							"Inbound ItemMeta rejected by metadata limits: reason={}, item_id_len={}, device_id_len={}, files={}, max_rel_name_len={}, preview_bytes={}, total_meta_bytes={}, msg_id_present={}",
							violation.kind.as_str(),
							violation.item_id_len,
							violation.device_id_len,
							violation.files,
							violation.max_rel_name_len,
							violation.preview_bytes,
							violation.total_meta_bytes,
							msg_id.is_some()
						),
						Some(&format!(
							"入站元数据超出逻辑上限，已丢弃: 原因={}，item_id 长度={}，device_id 长度={}，文件数={}，最长文件名={}，preview 字节={}，总字节={}",
							violation.kind.as_str(),
							violation.item_id_len,
							violation.device_id_len,
							violation.files,
							violation.max_rel_name_len,
							violation.preview_bytes,
							violation.total_meta_bytes
						)),
					);
					self.emit_item_meta_rejected(&violation);
					return Ok(());
				}
				let did = self.peer_identity.committed().map(str::to_string);
				if let Some(did) = &did {
					self.log_sink.log_info(
						"Session",
						&format!(
							"Metadata received from peer: device_id={did}, item_id={}, msg_id={msg_id:?}",
							item.item_id
						),
						Some(&format!(
							"从对等设备接收元数据: 设备ID={did}，项目ID={}，消息ID={msg_id:?}",
							item.item_id
						)),
					);
				}
				if stripped_local_paths > 0 {
					self.log_sink.log_warn(
						"Session",
						&format!(
							"Peer-supplied local_path stripped from inbound metadata: device_id={:?}, item_id={}, files={stripped_local_paths}",
							did, item.item_id
						),
						Some(&format!(
							"已剥离入站元数据中的对端本地路径（不可信输入）: 设备ID={:?}，项目ID={}，文件数={stripped_local_paths}",
							did, item.item_id
						)),
					);
				}
				// 认证闸门已在 handle_control_msg 顶部保证此时必然 Online，无需重复判断。
				// 【授权 + 写入，保留写连接】`accept_from_peer` 决定是否接收这条元数据，
				// 这是安全决策；同一事务里还要 INSERT items/history。两者必须看到同一份
				// 最新状态，且绝不能用只读池的陈旧快照来放行/丢弃。
				let store = self.store.clone();
				let account_uid = self.config.account_uid.clone();
				let item_clone = item.clone();
				let device_id = did.clone();
				// 入站策略检查与落库放在同一个 spawn_blocking 中：
				// accept_from_peer=false（或对端身份未知）时整条元数据丢弃。
				let (accepted, is_new) =
					tokio::task::spawn_blocking(move || -> Result<(bool, bool)> {
						store.run_write(move |guard| {
							let Some(did) = device_id else {
								return Ok((false, false));
							};
							if matches!(
								guard.get_peer_rule(&account_uid, &did)?,
								Some(rule) if !rule.accept_from_peer
							) {
								return Ok((false, false));
							}
							let is_new =
								guard.insert_remote_item(&account_uid, &item_clone, now_ms())?;
							Ok((true, is_new))
						})
					})
					.await??;
				if !accepted {
					// 这里不回 CtrlMsg::Error：对端收到 Error 会直接终止会话，
					// 而共享策略开关不应误杀正常连接，丢弃并记录日志即可。
					self.log_sink.log_warn(
						"Session",
						&format!(
							"Metadata rejected by accept_from_peer policy: item_id={}",
							item.item_id
						),
						Some(&format!(
							"接收策略禁止接收该设备的元数据: 项目ID={}",
							item.item_id
						)),
					);
					return Ok(());
				}
				if is_new {
					crate::session::events::emit(
						&self.sink,
						&CoreEvent::ItemMetaAdded {
							meta: item,
							origin: crate::api::events::EventOrigin::Remote,
							policy: None,
						},
					);
					// 禁用核心的文字自动预取，而是在外壳实现。
					/*
					if item.kind == crate::model::ItemKind::Text {
						if item.size_bytes <= self.config.app_config.size_limits.text_auto_prefetch_bytes {
							println!("[Session] Auto-prefetching text item: {}", item.item_id);
							let (tx, _) = tokio::sync::oneshot::channel();
							let _ = self.start_pull_request(item.item_id.clone(), None, tx).await;
						}
					}
					*/
				}
			}
			CtrlMsg::Error { code, message, .. } => {
				anyhow::bail!("Remote error {code}: {message:?}")
			}
			CtrlMsg::Close { .. } => anyhow::bail!("Remote closed connection"),

			// === M3: 传输逻辑 ===
			CtrlMsg::ContentGet {
				msg_id,
				item_id,
				file_id,
				offset,
			} => {
				let transfer_id = msg_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
				self.handle_content_get(transfer_id, item_id, file_id, offset)
					.await?;
			}
			CtrlMsg::ContentBegin {
				req_id,
				item_id,
				file_id,
				total_bytes,
				sha256,
				mime,
				ranges,
			} => {
				self.handle_content_begin(
					req_id,
					item_id,
					file_id,
					total_bytes,
					sha256,
					mime,
					ranges,
				)
				.await?;
			}
			CtrlMsg::ContentEnd { req_id } => {
				self.handle_content_end(&req_id);
			}
			CtrlMsg::ContentCancel { req_id, reason } => {
				self.log_sink.log_info(
					"Session",
					&format!("Transfer cancelled: transfer_id={req_id}, reason={reason}"),
					Some(&format!("传输已取消: 传输ID={req_id}，原因={reason}")),
				);
				// 1. 如果我是发送者：在 senders map 里找
				if let Some(state) = self.senders.remove(&req_id) {
					// B-2：发送方被对端取消 → 唯一收口（事件/permit/tmp/cache）。
					state.handle.abort(); // 终止发送任务
					let _ = self.transfer_finish(
						&req_id,
						TransferOutcome::Cancelled {
							reason: reason.clone(),
						},
					);
				}

				// 2. 如果我是接收者：调用 handle_content_cancel
				self.handle_content_cancel(&req_id, &reason);
			}
			CtrlMsg::ContentDenied {
				req_id,
				code,
				message,
			} => {
				// 非致命：对端拒绝提供内容只影响本次传输。绝不能像 CtrlMsg::Error 那样 bail，
				// 否则用户切换一次共享开关会导致会话反复断开/重连。
				let detail =
					message.unwrap_or_else(|| format!("peer denied content request ({code})"));
				self.log_sink.log_warn(
					"Session",
					&format!(
							"Content request denied by peer: transfer_id={req_id}, code={code}, message={detail}"
						),
					Some(&format!(
						"对端拒绝内容请求: 传输ID={req_id}，错误码={code}，信息={detail}"
					)),
				);
				// 清理可能残留的同 req_id 发送任务（正常路径下此时还没有 Sender）
				if let Some(state) = self.senders.remove(&req_id) {
					state.handle.abort();
				}
				// 让发起方看到本次传输失败，而不是会话级错误
				self.emit_transfer_failed(&req_id, &code, &detail);
			}

			CtrlMsg::ItemDelete { item_id, .. } => {
				// 认证闸门已在 handle_control_msg 顶部保证此时必然 Online，无需重复判断。
				//
				// F8：ItemDelete 必须做归属校验。只按 item_id 软删除并删 blob 的话，
				// 任何在线 peer 都能删掉别人的 item，甚至把多个 item 共享的 blob
				// 一起删掉。当前规则：owner 必须是发送方；blob 仅在没有其他存活 item
				// 引用同一 sha 时才删除（共享内容保留）。
				//
				// 【授权 + 写入，保留写连接】owner 校验（`get_item_owner`）与软删除
				// 必须在同一份最新状态上完成；用只读池会让“刚被改/刚被删”的 item
				// 出现不一致的授权结论。只读池不参与任何删除授权。
				let Some(remote_device_id) = self.peer_identity.committed().map(str::to_string)
				else {
					// Online 状态必然已提交身份；防御性拒绝，不杀会话。
					self.log_sink.log_warn(
						"Session",
						&format!(
							"ItemDelete rejected: remote device id is not authenticated, item_id={item_id}"
						),
						Some(&format!("拒绝删除：对端身份未认证，项目ID={item_id}")),
					);
					return Ok(());
				};
				let account_uid = self.config.account_uid.clone();
				let store = self.store.clone();
				let item_id_for_db = item_id.clone();
				let remote_for_db = remote_device_id.clone();
				let decision =
					match tokio::task::spawn_blocking(move || -> Result<ItemDeleteDecision> {
						store.run_write(move |guard| {
							let owner = guard.get_item_owner(&item_id_for_db)?;
							if !item_delete_owner_allowed(owner.as_deref(), &remote_for_db) {
								return Ok(ItemDeleteDecision::RejectedOwner { owner });
							}
							let sha256 = guard.get_item_sha256(&item_id_for_db).ok().flatten();
							// CF1：软删时间戳进变更日志（在写线程闭包里取，命令面不读时钟）。
							let now = now_ms();
							let deleted = guard
								.soft_delete_item(&account_uid, &item_id_for_db, now)
								.ok()
								.unwrap_or(false);
							if !deleted {
								return Ok(ItemDeleteDecision::NotFound);
							}
							let remove_blob = match sha256.as_deref() {
								Some(sha) if !sha.is_empty() => {
									!guard.has_other_live_content_reference(sha, &item_id_for_db)?
								}
								_ => false,
							};
							Ok(ItemDeleteDecision::Deleted {
								sha256,
								remove_blob,
							})
						})
					})
					.await
					{
						Ok(Ok(decision)) => decision,
						Ok(Err(error)) => {
							self.log_sink.log_warn(
								"Session",
								&format!(
								"ItemDelete ignored after store error: item_id={item_id}, error={error}"
							),
								Some(&format!(
									"存储错误，忽略删除请求: 项目ID={item_id}，错误={error}"
								)),
							);
							return Ok(());
						}
						Err(error) => {
							self.log_sink.log_warn(
								"Session",
								&format!(
								"ItemDelete ignored after blocking task failure: item_id={item_id}, error={error}"
							),
								Some(&format!(
									"删除任务失败，忽略请求: 项目ID={item_id}，错误={error}"
								)),
							);
							return Ok(());
						}
					};

				match decision {
					ItemDeleteDecision::RejectedOwner { owner } => {
						self.log_sink.log_warn(
							"Session",
							&format!(
								"ItemDelete denied: sender={remote_device_id} is not the owner ({owner:?}) of item_id={item_id}"
							),
							Some(&format!(
								"拒绝删除：发送方={remote_device_id} 不是项目属主（{owner:?}），项目ID={item_id}"
							)),
						);
					}
					ItemDeleteDecision::NotFound => {
						self.log_sink.log_debug(
							"Session",
							&format!("ItemDelete ignored: item_id={item_id} not found"),
							Some(&format!("忽略删除：项目ID={item_id} 不存在")),
						);
					}
					ItemDeleteDecision::Deleted {
						sha256,
						remove_blob,
					} => {
						if let Some(sha) = sha256 {
							if remove_blob {
								// B8：先写回 present=0，写回成功才删 blob（实现见
								// `meta::apply_item_delete_blob_removal`，与本地删除共用）。
								self.apply_item_delete_blob_removal(&item_id, &sha).await?;
							} else {
								self.log_sink.log_debug(
									"Session",
									&format!(
										"ItemDelete kept shared blob: item_id={item_id}, sha256={sha} is still referenced by another live item"
									),
									Some(&format!(
										"保留共享 blob：项目ID={item_id}，SHA256={sha} 仍被其他未删除项目引用"
									)),
								);
							}
						}
						crate::session::events::emit(
							&self.sink,
							&CoreEvent::ItemDeleted {
								item_id: item_id.clone(),
								origin: crate::api::events::EventOrigin::Remote,
							},
						);
					}
				}
			}
		}
		Ok(())
	}
}
