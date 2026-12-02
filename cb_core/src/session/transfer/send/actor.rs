// cb_core/src/session/transfer/send/actor.rs
//
// t52 阶段 3（纯移动，零语义变更）：`ContentGet` / `RequestTransfer` / 本地取消的 actor 入口。

use super::*;

impl SessionActor {
	// --- M3 Sender Logic ---
	pub(crate) async fn handle_content_get(
		&mut self,
		transfer_id: String,
		item_id: String,
		file_id: Option<String>,
		offset: Option<u64>,
	) -> Result<()> {
		// 出站策略：share_to_peer=false（或对端身份未知）时拒绝提供任何内容。
		// 这是内容外泄的最后一道闸门 —— 即使对端绕过 UI 直接发 ContentGet 也拿不到字节。
		if !self.outbound_share_allowed().await? {
			// 用 ContentDenied（非致命）而不是 Error：对端把任何 Error 都当作致命错误并断开
			// 会话，用户切换一次共享开关就会引发断连/退避/重连的连环抖动。
			let _ = self
				.send_ctrl(CtrlMsg::ContentDenied {
					req_id: transfer_id,
					code: "PEER_POLICY_DENIED".into(),
					message: Some("share_to_peer is disabled for this peer".into()),
				})
				.await;
			return Ok(());
		}

		// F6：公开 API 从不请求断点续传；在“每区间 hash”落地之前，任何
		// `offset > 0` 的 ContentGet 都无法被接收端用整文件 hash 校验。这里
		// 直接拒绝（非致命 ContentDenied），避免发送端构造一个注定被对端拒绝、
		// 或（旧实现下）跳过校验的区间计划。
		if offset.unwrap_or(0) != 0 {
			let detail = "resume/partial ContentGet (offset > 0) is unsupported until per-range \
				hashes exist"
				.to_string();
			self.log_sink.log_warn(
				"Session",
				&format!(
					"ContentGet denied: transfer_id={transfer_id}, item_id={item_id}, offset={offset:?}: {detail}"
				),
				Some(&format!(
					"拒绝内容请求：传输ID={transfer_id}，项目ID={item_id}，偏移={offset:?}：{detail}"
				)),
			);
			let _ = self
				.send_ctrl(CtrlMsg::ContentDenied {
					req_id: transfer_id,
					code: "TRANSFER_RANGE_UNSUPPORTED_OFFSET".into(),
					message: Some(detail),
				})
				.await;
			return Ok(());
		}

		// T2/T3：出站准入的唯一判定入口（重复 ContentGet / 跨方向 id 冲突 / 并发上限）。
		// 三种结论都必须**在任何资源分配之前**返回：不查库、不 spawn 读文件任务、
		// 不覆盖 `senders`。
		match content_get_admission(
			&self.senders,
			self.transfer_registry.contains(&transfer_id),
			&transfer_id,
		) {
			ContentGetAdmission::Accept => {}
			ContentGetAdmission::Duplicate => {
				// 同一 transfer_id 的 ContentGet 已经在处理：忽略（旧实现会覆盖
				// `senders` 里的 SenderState 并再 spawn 一个读文件任务，旧任务的
				// abort 句柄就此丢失、再也无法取消）。
				self.log_sink.log_debug(
					"Session",
					&format!(
						"Ignoring duplicate ContentGet: transfer_id={transfer_id}, item_id={item_id}"
					),
					Some(&format!(
						"忽略重复的内容请求: 传输ID={transfer_id}，项目ID={item_id}"
					)),
				);
				return Ok(());
			}
			ContentGetAdmission::Deny(denial) => {
				// 用 ContentDenied 而不是 Error：拒绝是非致命的，不应断开会话。
				self.log_sink.log_warn(
					"Session",
					&format!(
						"Rejecting ContentGet: transfer_id={transfer_id}, item_id={item_id}, active={}, denial={denial:?}",
						self.senders.len()
					),
					Some(&format!(
						"拒绝内容请求: 传输ID={transfer_id}，项目ID={item_id}，当前并发={}，拒绝={denial:?}",
						self.senders.len()
					)),
				);
				// 注意：此时绝不能先把条目插进 senders —— 判定只读。
				let _ = self.send_ctrl(*denial).await;
				return Ok(());
			}
		}

		// [修改] 1. 查找文件路径 (补全了 CAS 和 Local Path 的双重查找)
		//
		// 【授权关键，保留写连接】owner 校验决定 `files[].local_path` 是否可信
		// （只有本机拥有的 item 才能把本地路径流给对端），target sha 决定读哪个
		// blob。这是内容外泄的最后一道闸门，必须读最新已提交的元数据，绝不能用
		// 只读池的陈旧快照。
		//
		// DB 查询与 `Path::exists` 都是同步阻塞操作，整体放进 spawn_blocking：
		// 大目录 / 慢磁盘 / SQLite busy 都不能占住 Tokio worker。错误传播保持原样
		// （`?` 把 DB / CAS 错误原样返回给 handle_control_msg）。
		let store = self.store.clone();
		let cas = self.cas.clone();
		let local_device_id = self.config.device_id.clone();
		let item_id_bg = item_id.clone();
		let file_id_bg = file_id.clone();
		let (file_path_res, mime_val) =
			tokio::task::spawn_blocking(move || -> Result<(Option<(PathBuf, String)>, String)> {
				// 防御纵深（F1）：`files_json` 里的 local_path 只对**本机拥有**的
				// item 可信。远端 item 的 local_path 已在入库时剥离，但旧库/未来
				// 路径仍可能残留；这里按 owner_device_id 再校验一次，非本机 owner
				// 一律只从 CAS 取内容。
				//
				// t19：owner/sha/file_meta/mime 是**授权判据**，必须读 `cb-store`
				// 写连接上的最新已提交元数据（命令面 `run_write`，同一临界区）；
				// 文件系统探测（`resolve_outbound_content_path`）留在本阻塞任务里，
				// 不把磁盘 I/O 带进 store 线程。
				let (owner, target_sha, local_path_opt, mime) = store.run_write(move |s| {
					let owner = s.get_item_owner(&item_id_bg)?;
					let (target_sha, local_path_opt) = if let Some(fid) = &file_id_bg {
						// Case 1: FileList 中的子文件
						if let Some(fmeta) = s.get_file_meta(&item_id_bg, fid)? {
							(fmeta.sha256.unwrap_or_default(), fmeta.local_path)
						} else {
							(String::new(), None)
						}
					} else {
						// Case 2: Text/Image (Item 本身就是内容)
						let sha = s.get_item_sha256(&item_id_bg)?.unwrap_or_default();
						// Text/Image 通常没有 local_path，除非是极少数情况，这里暂定 None
						(sha, None)
					};
					// B. 获取 MIME (用于通知接收端)
					let mime = s
						.get_item_mime(&item_id_bg)?
						.unwrap_or("application/octet-stream".to_string());
					Ok((owner, target_sha, local_path_opt, mime))
				})?;

				// C. 决定最终读取路径（owner 校验 + CAS 回退都在这里）
				let final_path = resolve_outbound_content_path(
					owner.as_deref(),
					&local_device_id,
					&target_sha,
					local_path_opt.as_deref(),
					&cas,
				)?;

				Ok((final_path, mime))
			})
			.await??;

		if let Some((path, sha256)) = file_path_res {
			// 只取文件长度；真正读取在独立发送任务里完成（那里会重新打开文件）。
			let file = File::open(&path).await?;
			let meta = file.metadata().await?;
			let total_bytes = meta.len();
			drop(file);

			// 处理断点续传 offset（公开 API 目前固定 0；B2 的区间计划从该偏移
			// 连续覆盖到文件末尾）。
			let start_offset = offset.unwrap_or(0).min(total_bytes);
			// 冷启动区间计划：剩余 ≤16MiB 单流；LAN（srtt<20ms）只切 2 段以摊薄
			// 建流开销，WAN 切 6 段让控制器逐步加流（ADR-002 §3.3 / §4.2）。
			let ranges = initial_range_plan(start_offset, total_bytes, self.conn.stats().path.rtt);
			let range_count = ranges.len();

			// T2：**先登记，再通知对端**。登记失败 = 同一 transfer_id 已被另一方向
			// 的传输占用：直接非致命拒绝（ContentDenied），既不发 ContentBegin，
			// 也不 spawn 读文件任务。旧实现在 spawn 之后 `let _ = transfer_register`
			// 忽略失败仍然 insert —— `finish_transfer` 只按 id 收口，会把对方正在
			// 接收的 tmp/permit 一起收掉（删掉对端在写的 tmp = 数据丢失）。
			if !self.transfer_register(transfer_id.clone(), None, Vec::new(), None) {
				self.log_sink.log_warn(
					"Session",
					&format!(
						"Outbound transfer rejected: transfer_id already in use by the other direction: transfer_id={transfer_id}, item_id={item_id}"
					),
					Some(&format!(
						"拒绝出站传输：该传输ID已被另一方向的传输占用: 传输ID={transfer_id}，项目ID={item_id}"
					)),
				);
				let _ = self
					.send_ctrl(CtrlMsg::ContentDenied {
						req_id: transfer_id,
						code: "TRANSFER_ID_CONFLICT".into(),
						message: Some(
							"transfer_id is already in use by a transfer in the other direction"
								.into(),
						),
					})
					.await;
				return Ok(());
			}
			// 状态机：Planned → Negotiating → Streaming（出站立即开始搬字节）。
			// 迁移失败**不能再丢**：记一条 warn 供诊断；数据流仍照常推进，最终由
			// `finish_transfer` 的幂等语义收口。
			for next in [TransferState::Negotiating, TransferState::Streaming] {
				if let Err(error) = self.transfer_registry.transition(&transfer_id, next) {
					self.log_sink.log_warn(
						"Session",
						&format!(
							"Transfer state transition rejected (outbound): transfer_id={transfer_id}, next={}, error={error}",
							next.as_str()
						),
						Some(&format!(
							"出站传输状态迁移被拒绝: 传输ID={transfer_id}，目标状态={}，错误={error}",
							next.as_str()
						)),
					);
				}
			}

			// 控制面：ContentBegin 先于数据流发送，携带完整区间计划。接收端据此
			// 校验无空洞/无重叠/不超硬上限，并登记每条区间的槽位。
			//
			// 登记已经成功，这条发送**失败必须先收口**再返回，否则注册表槽位
			// （以及将来的 permit）会永久泄漏。
			if let Err(error) = self
				.send_ctrl(CtrlMsg::ContentBegin {
					req_id: transfer_id.clone(),
					item_id: item_id.clone(),
					file_id: file_id.clone(),
					total_bytes,
					sha256: sha256.clone(), // 注意：这是整个文件的 Hash
					mime: mime_val.clone(),
					ranges: ranges.clone(),
				})
				.await
			{
				let _ = self.transfer_finish(
					&transfer_id,
					TransferOutcome::Failed {
						code: crate::api::error::ErrorCode::IoError,
						message: Some(format!("failed to send ContentBegin: {error}")),
					},
				);
				return Err(error);
			}

			self.log_sink.log_info(
				"Session",
				&format!(
					"Outbound transfer started: transfer_id={transfer_id}, total_bytes={total_bytes}, start_offset={start_offset}, ranges={range_count}"
				),
				Some(&format!(
					"出站传输已开始: 传输ID={transfer_id}，字节数={total_bytes}，起点={start_offset}，区间数={range_count}"
				)),
			);

			let job = PayloadPlanJob {
				conn: self.conn.clone(),
				path,
				req_id: transfer_id.clone(),
				item_id,
				file_id,
				sha256,
				mime: mime_val,
				total_bytes,
				ranges,
				budget: self.payload_stream_budget.clone(),
				log_sink: self.log_sink.clone(),
			};
			let tx = self.upload_tx.clone();
			let tid = transfer_id.clone();

			let handle = self.tasks.spawn_named("payload-plan", async move {
				match drive_payload_plan(job).await {
					Ok(bytes) => {
						let _ = tx
							.send(UploadMsg::Done {
								transfer_id: tid,
								bytes,
							})
							.await;
					}
					Err((bytes, err)) => {
						let _ = tx
							.send(UploadMsg::Error {
								transfer_id: tid,
								bytes,
								err,
							})
							.await;
					}
				}
			});

			// t20 B-2：出站传输已在上面登记（无 permit/tmp；`content_cache` 由入站侧
			// 负责，出站不修正 present）。收尾统一走 `TransferRegistry::finish_transfer`。
			self.senders.insert(
				transfer_id,
				SenderState {
					handle: handle.abort_handle(),
					bytes_sent: 0,
					started_ts_ms: now_ms(),
				},
			);
		} else {
			// 找不到文件，发送错误
			self.send_ctrl(CtrlMsg::Error {
				reply_to: Some(transfer_id),
				code: "ITEM_NOT_FOUND".into(),
				message: Some("File content not found in CAS or local path".into()),
			})
			.await?;
		}
		Ok(())
	}

	/// 发起一次"向对端拉取内容"的请求（`ContentGet`）。
	///
	/// `transfer_id` 的来源（§4.5.1 / §4.5.6）：**只应由调用边界生成**。
	/// `cb_ensure_content_cached` 要在同一个调用里把 `transfer_id` 立即返回给壳，
	/// 并让 `CONTENT_CACHED.transfer_id` 与返回值一致；如果 actor 自己再造一个 id，
	/// 这两处必然对不上。`None` 只保留给尚未迁移的旧命令路径（见 `SessionCmd` 的
	/// `RequestTransfer` 文档），新代码一律传 `Some(id)`。
	pub(crate) async fn start_pull_request(
		&mut self,
		item_id: String,
		file_id: Option<String>,
		transfer_id: Option<String>,
		reply_tx: oneshot::Sender<Result<String>>,
	) -> Result<()> {
		let transfer_id = match transfer_id {
			Some(id) => id,
			// TODO(t21/net-owner): 旧 `SessionCmd::RequestTransfer` 迁移完成后，
			// 这里改成 `expect`-free 的必填参数（签名去掉 Option）并删掉本分支。
			None => uuid::Uuid::new_v4().to_string(),
		};
		self.log_sink.log_info(
				"Session",
				&format!("Transfer request initiated: transfer_id={transfer_id}, item_id={item_id}, file_id={file_id:?}"),
				Some(&format!("传输请求已发起: 传输ID={transfer_id}，项目ID={item_id}，文件ID={file_id:?}")),
		);
		self.send_ctrl(CtrlMsg::ContentGet {
			msg_id: Some(transfer_id.clone()),
			item_id,
			file_id,
			offset: Some(0),
		})
		.await?;
		let _ = reply_tx.send(Ok(transfer_id));
		Ok(())
	}

	pub(crate) async fn handle_local_cancel(&mut self, transfer_id: String) -> Result<()> {
		// 1. 尝试作为 Sender 取消
		if let Some(state) = self.senders.remove(&transfer_id) {
			state.handle.abort(); // 杀掉读文件任务
						 // t20 B-2：唯一收口（发 TRANSFER_CANCELLED；permit/tmp/cache 按登记处理）。
			let _ = self.transfer_finish(
				&transfer_id,
				TransferOutcome::Cancelled {
					reason: "User cancelled".into(),
				},
			);
			self.send_ctrl(CtrlMsg::ContentCancel {
				req_id: transfer_id.clone(),
				reason: "User cancelled".into(),
			})
			.await?;
			self.log_sink.log_info(
				"Session",
				&format!("Transfer cancelled: transfer_id={transfer_id}, reason=User cancelled"),
				Some(&format!("传输已取消: 传输ID={transfer_id}，原因=用户取消")),
			);
			return Ok(());
		}

		// 2. 尝试作为 Receiver 取消（finalize 中的 Committing 不在这里处理，
		//    由最终化任务的 30s 超时兜底，避免对端收到已结束传输的 Cancel）。
		if matches!(
			self.receivers.get(&transfer_id),
			Some(ReceiverState::Receiving { .. })
		) {
			self.send_ctrl(CtrlMsg::ContentCancel {
				req_id: transfer_id.clone(),
				reason: "User cancelled".into(),
			})
			.await?;
			self.log_sink.log_info(
				"Session",
				&format!("Transfer cancelled: transfer_id={transfer_id}, reason=User cancelled"),
				Some(&format!("传输已取消: 传输ID={transfer_id}，原因=用户取消")),
			);
			// 调用上面的处理函数清理资源
			self.handle_content_cancel(&transfer_id, "User cancelled");
		}
		Ok(())
	}
}
