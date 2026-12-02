// cb_core/src/session/transfer/recv/begin.rs
//
// t52 阶段 1（纯移动，零语义变更）：`handle_content_begin` —— 准入判定顺序、writer Task
// 启动与数据流接线，逐字保持 t20 的取消安全结构。

use super::*;

// §4.11.2 #9：尺寸准入的唯一实现（不得在传输层再写一份比较）。
use crate::session::admit::{within_hard_cap, Admission};

impl SessionActor {
	// --- M3 Receiver Logic ---
	#[allow(clippy::too_many_arguments)]
	pub(crate) async fn handle_content_begin(
		&mut self,
		req_id: String,
		item_id: String,
		file_id: Option<String>,
		total_bytes: u64,
		file_sha256: String, // 注意：这是整个文件的 Hash（B2 的区间 hash 不在控制面）
		mime: String,
		ranges: Vec<TransferRange>,
	) -> Result<()> {
		// 入站策略：accept_from_peer=false（或对端身份未知）时拒绝接收内容。
		// 用 ContentCancel 而非 Error 通知对端：Error 会被对端视为致命错误并断开会话。
		if !self.inbound_accept_allowed().await? {
			self.log_sink.log_warn(
					"Session",
					&format!("Transfer rejected by accept_from_peer policy: transfer_id={req_id}, item_id={item_id}"),
					Some(&format!("接收策略禁止接收内容: 传输ID={req_id}，项目ID={item_id}")),
			);
			self.drop_pending_payload(&req_id);
			self.send_ctrl(CtrlMsg::ContentCancel {
				req_id,
				reason: "accept_from_peer disabled".into(),
			})
			.await?;
			return Ok(());
		}

		self.log_sink.log_info(
				"Session",
				&format!("Transfer request received: transfer_id={req_id}, item_id={item_id}, file_id={file_id:?}"),
				Some(&format!("传输请求已接收: 传输ID={req_id}，项目ID={item_id}，文件ID={file_id:?}")),
		);

		if self.receivers.contains_key(&req_id) {
			// 幂等处理：如果是重复的 Begin，忽略即可。
			// 但若还残留一条等待注册的同 req_id 数据流，必须丢弃，避免越界占用槽位。
			self.drop_pending_payload(&req_id);
			return Ok(());
		}

		// 1) 并发上限：已存在 MAX_CONCURRENT_RECEIVERS 个接收时直接拒绝，
		//    不分配 channel / Task / tmp 文件，避免对端刷 ContentBegin 撑爆资源。
		if !receiver_slot_available(self.receivers.len()) {
			self.log_sink.log_warn(
					"Session",
					&format!(
						"Too many concurrent transfers, rejected ContentBegin: transfer_id={req_id}, item_id={item_id}, active={}",
						self.receivers.len()
					),
					Some(&format!(
						"并发传输过多，已拒绝该传输请求: 传输ID={req_id}，项目ID={item_id}，当前并发={}",
						self.receivers.len()
					)),
			);
			self.emit_transfer_failed(
				&req_id,
				"TOO_MANY_TRANSFERS",
				&format!(
					"rejecting ContentBegin: {MAX_CONCURRENT_RECEIVERS} concurrent transfers already active"
				),
			);
			self.drop_pending_payload(&req_id);
			self.send_ctrl(CtrlMsg::ContentCancel {
				req_id,
				reason: "too many concurrent transfers".into(),
			})
			.await?;
			return Ok(());
		}

		// 2) 硬上限：对端声明的 total_bytes 超过 size_limits 中对应类型的硬上限时，
		//    在落盘前就拒绝（按 item 实际类型选 text/image/file；FileList 单文件用 file 上限）。
		let item_kind = self
			.inbound_item_kind(&item_id, file_id.as_deref(), &mime)
			.await;
		let hard_cap = hard_cap_bytes(&item_kind, &self.config.app_config.size_limits);
		// §4.11.2 #9：尺寸准入走 `admit.rs` 的唯一实现（`within_hard_cap`），不再内联比较。
		// `total_bytes` 是 u64：超出 i64 范围时按 i64::MAX 处理（必然 > hard_cap → 仍然拒绝）。
		if let Admission::Deny(reason) =
			within_hard_cap(i64::try_from(total_bytes).unwrap_or(i64::MAX), hard_cap)
		{
			self.log_sink.log_warn(
					"Session",
					&format!(
						"Transfer rejected by hard size limit: transfer_id={req_id}, item_id={item_id}, kind={item_kind:?}, declared_bytes={total_bytes}, hard_cap={hard_cap}, reason={}",
						reason.as_str()
					),
					Some(&format!(
						"传输因超出硬上限被拒绝: 传输ID={req_id}，项目ID={item_id}，类型={item_kind:?}，声明字节={total_bytes}，硬上限={hard_cap}"
					)),
			);
			self.emit_transfer_failed(
				&req_id,
				"ITEM_TOO_LARGE",
				&format!(
					"declared total_bytes={total_bytes} exceeds hard cap {hard_cap} for {item_kind:?}"
				),
			);
			self.drop_pending_payload(&req_id);
			self.send_ctrl(CtrlMsg::ContentCancel {
				req_id,
				reason: format!("hard size limit exceeded: {total_bytes} > {hard_cap}"),
			})
			.await?;
			return Ok(());
		}

		// 3) 区间计划（B2）：必须无空洞、无重叠、连续覆盖到文件末尾，且不超过
		//    流数上限。任何不合法计划都在落盘前拒绝，并给出可诊断的错误码。
		if let Err((code, detail)) = validate_range_plan(&ranges, total_bytes) {
			self.log_sink.log_error(
				"Session",
				&format!(
					"Transfer rejected: invalid range plan: transfer_id={req_id}, code={code}, detail={detail}"
				),
				Some(&format!(
					"传输被拒绝：区间计划非法: 传输ID={req_id}，错误码={code}，详情={detail}"
				)),
				Some(code),
			);
			self.emit_transfer_failed(&req_id, code, &detail);
			self.drop_pending_payload(&req_id);
			self.send_ctrl(CtrlMsg::ContentCancel {
				req_id,
				reason: format!("invalid range plan: {detail}"),
			})
			.await?;
			return Ok(());
		}

		// 4) F5.1：内容准入。item 必须存在，且要么内容自证（sha+长度与本地
		//    元数据一致），要么是 owner 推送的、与 files_json 一致的 FileList
		//    子文件。拒绝时只结束本次传输（ContentDenied），不杀会话。
		//
		//    旧实现对 item_id/sha 完全不校验，最终化时 CAS 仍会把 blob 转正；
		//    如果 item 是伪造的，`mark_item_content_cached` 命中 0 行，blob 就
		//    成为永远没有 DB 引用、也永远不会被 LRU GC 回收的孤儿（磁盘耗尽）。
		let remote_device_id = self
			.peer_identity
			.committed()
			.unwrap_or("unknown")
			.to_string();
		let facts = {
			// 【授权关键，保留写连接】`ContentBeginFacts`（owner / item sha / 长度 /
			// FileList 子文件事实）是准入判据：必须读最新已提交的元数据，否则可能
			// 用陈旧 owner/sha 放行一次越权写入。这里绝不使用只读池。
			let store = self.store.clone();
			let item_id_bg = item_id.clone();
			let file_id_bg = file_id.clone();
			tokio::task::spawn_blocking(move || {
				// t19：授权读走 `cb-store` 写连接的命令面（`run_write` 在阻塞池里
				// `blocking_send`，整段仍是一个不可与写交错的临界区）。
				store.run_write(move |s| {
					load_content_begin_facts(s, &item_id_bg, file_id_bg.as_deref())
				})
			})
			.await??
		};
		if let Err((code, detail)) = content_begin_admission(
			facts.as_ref(),
			&remote_device_id,
			file_id.as_deref(),
			&file_sha256,
			total_bytes,
		) {
			self.log_sink.log_warn(
				"Session",
				&format!(
					"ContentBegin denied: transfer_id={req_id}, item_id={item_id}, file_id={file_id:?}, code={code}, detail={detail}, sender={remote_device_id}"
				),
				Some(&format!(
					"拒绝内容传输：传输ID={req_id}，项目ID={item_id}，文件ID={file_id:?}，错误码={code}，详情={detail}，发送方={remote_device_id}"
				)),
			);
			// 让发起方看到本次传输失败（TRANSFER_FAILED），而不是会话级 Error。
			self.emit_transfer_failed(&req_id, code, &detail);
			self.drop_pending_payload(&req_id);
			self.record_cancelled_payload(&req_id);
			self.send_ctrl(CtrlMsg::ContentDenied {
				req_id,
				code: code.into(),
				message: Some(detail),
			})
			.await?;
			return Ok(());
		}

		// 5) F5.3：磁盘剩余空间守卫（best-effort）。在创建 tmp 文件之前拒绝明显
		//    放不下的传输，避免先写一半再因 ENOSPC 失败；拿不到剩余空间时放行，
		//    写盘错误仍由 writer Task 以 COMMIT_FAILED 上报。
		let free_bytes = {
			let cas = self.cas.clone();
			tokio::task::spawn_blocking(move || cas.free_space_bytes()).await?
		};
		if !crate::cas::disk_space_allows(free_bytes, total_bytes) {
			let detail = match free_bytes {
				Some(free) => format!(
					"declared total_bytes={total_bytes}, free={free}, reserve={}",
					crate::cas::DISK_FREE_RESERVE_BYTES
				),
				None => format!("declared total_bytes={total_bytes}, free space unknown"),
			};
			self.log_sink.log_warn(
				"Session",
				&format!(
					"Transfer refused: insufficient disk space: transfer_id={req_id}, item_id={item_id}, {detail}"
				),
				Some(&format!(
					"拒绝传输：磁盘剩余空间不足: 传输ID={req_id}，项目ID={item_id}，{detail}"
				)),
			);
			self.emit_transfer_failed(&req_id, "TRANSFER_DISK_FULL", &detail);
			self.drop_pending_payload(&req_id);
			self.record_cancelled_payload(&req_id);
			self.send_ctrl(CtrlMsg::ContentDenied {
				req_id,
				code: "TRANSFER_DISK_FULL".into(),
				message: Some(detail),
			})
			.await?;
			return Ok(());
		}

		let tmp_path = match self.cas.get_tmp_path(&req_id) {
			Ok(p) => p,
			Err(e) => {
				// 对端传入非法 transfer_id：拒绝本次传输，但保留会话
				self.emit_transfer_failed(&req_id, "INVALID_TRANSFER_ID", &e.to_string());
				self.drop_pending_payload(&req_id);
				return Ok(());
			}
		};
		if let Some(p) = tmp_path.parent() {
			tokio::fs::create_dir_all(p).await?;
		}

		// 启动独立的 Writer Task
		//
		// channel 槽位上限仍是 32（限制单条传输的排队消息数），但真正的内存边界是
		// writer 每写完一块就归还的字节许可（MAX_INFLIGHT_BYTES_PER_RECEIVER）。
		// B1 起 tx/budget 同时保存进 ReceiverState：接收任务与最终化任务都用它们的
		// clone 投递数据，不再由 actor 主循环亲自 read + try_push。
		let (tx, mut rx) = mpsc::channel::<ReceiverTaskMsg>(32);
		let budget = Arc::new(Semaphore::new(MAX_INFLIGHT_BYTES_PER_RECEIVER));

		// Clone 需要的数据传入 Task
		let cas_clone = self.cas.clone();
		let store_clone = self.store.clone();
		let tmp_path_clone = tmp_path.clone();
		let tid = req_id.clone();
		let iid = item_id.clone();
		let fid = file_id.clone();
		let mime_clone = mime.clone();
		// 如果 CAS 中存在该文件，说明是断点续传，需要以 Append 模式打开。
		// `Path::exists` 是同步文件 IO，放进 spawn_blocking，避免运行时线程等磁盘。
		let resume_path = tmp_path.clone();
		let is_resume = tokio::task::spawn_blocking(move || resume_path.exists()).await?;

		let writer_task = self.tasks.spawn_named("transfer-writer", async move {
			// RAII Guard: 任务退出时如果没 commit，自动删除 tmp 文件
			let mut guard = TempFileGuard {
				path: tmp_path_clone.clone(),
				committed: false,
			};

			// 打开文件。B2 使用**定位写**（每块 seek 到自己的绝对 offset），
			// 因此不能用 append 模式（Windows 上 append 会忽略 seek）。续传时
			// 保留已有内容并把长度截到声明值，避免残留尾部字节污染整文件 hash。
			let mut opts = OpenOptions::new();
			opts.write(true).create(true).truncate(!is_resume);

			let file_res = opts.open(&guard.path).await;
			if let Err(e) = file_res {
				eprintln!("[Session] Writer open failed: {e}");
				return;
			}
			// B2：区间是乱序完成的，writer 不能再用 BufWriter 的顺序追加语义；
			// 直接对 File 定位写：每块携带绝对 offset，偏移不连续就 seek。块大小
			// 256 KiB，跨区间 seek 的开销远小于一次网络/磁盘写。
			let mut writer = file_res.unwrap();
			if is_resume {
				let resume_path = guard.path.clone();
				let expected_len = total_bytes;
				let resize = tokio::task::spawn_blocking(move || {
					let file = std::fs::OpenOptions::new().write(true).open(&resume_path)?;
					file.set_len(expected_len)
				})
				.await;
				match resize {
					Ok(Ok(())) => {}
					Ok(Err(e)) => {
						eprintln!("[Session] Writer resize failed: {e}");
						return; // 触发 Drop 删除
					}
					Err(e) => {
						eprintln!("[Session] Writer resize task failed: {e}");
						return;
					}
				}
			}
			// 实际写入的字节数：fsync 策略按“真实大小”而不是对端声明值选择，
			// 这样续传/截断的传输也不会被误判成大文件。
			let mut written_bytes: u64 = 0;
			let mut write_cursor: Option<u64> = None;

			while let Some(msg) = rx.recv().await {
				match msg {
					ReceiverTaskMsg::Chunk {
						offset,
						data,
						permit,
					} => {
						if write_cursor != Some(offset) {
							if let Err(e) = writer.seek(SeekFrom::Start(offset)).await {
								eprintln!("[Session] Write seek failed: {e}");
								return; // 触发 Drop 删除
							}
						}
						if let Err(e) = writer.write_all(&data).await {
							eprintln!("[Session] Write failed: {e}");
							return; // 触发 Drop 删除
						}
						write_cursor = Some(offset.saturating_add(data.len() as u64));
						written_bytes = written_bytes.saturating_add(data.len() as u64);
						// 写完后归还字节许可：actor 看到的"在途字节"因此随磁盘进度下降。
						drop(permit);
					}
					ReceiverTaskMsg::Finish {
						expected_sha256,
						verify_whole_file,
						reply_tx,
					} => {
						// 1. Flush & 关闭文件句柄（校验/commit 用独立句柄重开）
						if writer.flush().await.is_err() {
							return;
						}
						if writer.shutdown().await.is_err() {
							return;
						}
						drop(writer);

						// 2. 按 ADR-002 §3.7 选择持久化动作：
						// - always / large-only 小文件：rename 前 sync_all（本次 commit 内完成）；
						// - large-only 大文件：只 rename，后台 worker 补 sync_data；
						// - never：完全不做 fsync。
						// 同步 fsync 的代价按实测 740 MiB/s 计，大文件尾延迟 0.3–2.6 s，
						// 因此默认策略把 ≥ 8 MiB 的传输改为后台补同步。
						let decision = cas_clone.fsync_policy().decision(written_bytes);

						// 3. 完整性校验 + Commit（移入 spawn_blocking，不占 runtime worker）
						guard.committed = true; // 禁止 Drop 删除，转交控制权
						let guard_path = guard.path.clone(); // Clone path before move

						let commit_res = tokio::task::spawn_blocking(move || {
							// A. 完整性（ADR-002 §4.2 方案二）：所有区间 FIN 后按偏移
							//    顺序重读临时文件、重算整文件 hash，与 ContentBegin.sha256
							//    比对。代价是一次顺序读（NVMe ~4.7 GiB/s）+ 整文件 hash；
							//    换来对整文件拼接顺序的校验（逐区间 hash 无法证明整文件
							//    hash 一致）。
							//
							// G1/D3（§4.11.2 #1 哈希唯一出处）：整文件 hash 统一调用
							// `util::hash::sha256_file`（唯一实现），本模块不再自带分块驱动。
							//
							// F6.2：**没有整文件校验就绝不 commit**。即使将来重新
							// 引入部分传输（base_offset>0），这里也会硬失败并删 tmp，
							// 避免“0 前缀 + 垃圾”占住目标 sha 的投毒。
							let calculated = if verify_whole_file {
								match crate::util::hash::sha256_file(&guard_path) {
									Ok((calculated, _bytes_read)) => Some(calculated),
									Err(error) => {
										let _ = std::fs::remove_file(&guard_path);
										return Err(anyhow::Error::new(error)
											.context("failed to hash received temp file"));
									}
								}
							} else {
								None
							};
							if let Err((code, detail)) = commit_integrity_gate(
								verify_whole_file,
								calculated.as_deref(),
								&expected_sha256,
							) {
								let _ = std::fs::remove_file(&guard_path);
								anyhow::bail!("{code}: {detail}");
							}

							// B. 转正 Blob (CAS)：blob id 来自 ContentBegin 的整文件
							//    hash（与 B1 相同）。
							let commit = cas_clone.commit_tmp_file_with_policy(
								&guard_path,
								&expected_sha256,
								decision,
							)?;

							// C. 决定落地路径 (Materialize)
							let final_path = if let Some(real_fid) = fid {
								// FileList 模式
								// 【保留写连接】这不是授权读取，但它决定刚通过准入的内容
								// 落到哪个 materialize 文件名（持久化结果的一部分）；与
								// ContentBegin 准入读同一份已提交元数据更稳妥。
								let iid_for_fmeta = iid.clone();
								if let Some(fmeta) = store_clone.run_write(move |s| {
									s.get_file_meta(&iid_for_fmeta, &real_fid)
								})? {
									cas_clone.materialize_file(
										&expected_sha256,
										&tid,
										&fmeta.rel_name,
									)?
								} else {
									commit.blob_path.clone()
								}
							} else {
								// Text/Image 模式
								let ext = match mime_clone.as_str() {
									"image/png" => Some("png"),
									"image/jpeg" | "image/jpg" => Some("jpg"),
									_ => None,
								};
								if let Some(extension) = ext {
									cas_clone.materialize_blob(&expected_sha256, extension)?
								} else {
									commit.blob_path.clone()
								}
							};

							Ok::<FinalizeOutcome, anyhow::Error>(FinalizeOutcome {
								path: final_path,
								blob_path: commit.blob_path,
								durability: commit.durability,
							})
						})
						.await;

						// 发送结果回主 Actor
						let res = match commit_res {
							Ok(Ok(outcome)) => Ok(outcome),
							Ok(Err(e)) => Err(e),
							Err(e) => Err(anyhow::Error::new(e)),
						};
						let _ = reply_tx.send(res);
						return; // 任务结束
					}
				}
			}
		});
		// 保留 abort 句柄：ContentEnd 超时 / 取消 / 越界时终止 writer，TempFileGuard 会删 tmp。
		let writer_handle = writer_task.abort_handle();

		// 注意：如果是 Resume，这里的 total_bytes 是整文件大小，区间计划覆盖
		// [base_offset, total_bytes)；整文件 hash 只在 base_offset == 0 时校验。
		let started_ts_ms = now_ms();
		let stats = PayloadStats::new(started_ts_ms);
		let receiver_state = ReceiverState::Receiving {
			transfer_id: req_id.clone(),
			item_id,
			file_id,
			expected_sha256: file_sha256,
			mime,
			tx,
			budget,
			stats,
			handle: writer_handle,
			ranges: ReceiverRanges::from_plan(&ranges, total_bytes),
			range_handles: HashMap::new(),
			next_range_epoch: 0,
			end_received: false,
			end_wait_started_ms: 0,
			total_bytes,
			hard_cap_bytes: hard_cap,
			started_ts_ms,
		};
		// t20 B-2 / T2：**登记与 receiver 插入是一个不可分割的门禁**，收尾统一走
		// `finish_transfer`（事件 / permit / tmp / `content_cache.present` 按顺序处理）。
		// 登记失败（同一 transfer_id 已被另一方向的传输占用）时绝不能 insert：
		// `finish_transfer` 只按 id 收口，会把对方正在读/收的 tmp 与 permit 一起收掉。
		match register_inbound_transfer(
			&mut self.transfer_registry,
			&mut self.receivers,
			&req_id,
			vec![tmp_path.clone()],
			receiver_state,
		) {
			Ok(()) => {
				// 状态机：Planned → Negotiating（区间规划/协商中）。迁移失败**不能再丢**：
				// 记一条 warn 供诊断，收口仍由 `finish_transfer` 的幂等语义兜底。
				if let Err(error) = self
					.transfer_registry
					.transition(&req_id, TransferState::Negotiating)
				{
					self.log_sink.log_warn(
						"Session",
						&format!(
							"Transfer state transition rejected (inbound): transfer_id={req_id}, error={error}"
						),
						Some(&format!(
							"入站传输状态迁移被拒绝: 传输ID={req_id}，错误={error}"
						)),
					);
				}
			}
			Err(rejected) => {
				// T2：同 id 的另一方向传输已占着这个 id —— 本次传输直接拒绝，
				// 但保持会话存活。abort 刚启动的 writer（TempFileGuard 删 tmp），
				// 丢弃暂存数据流，并用非致命的 ContentCancel 通知对端。
				if let ReceiverState::Receiving { handle, .. } = &*rejected {
					handle.abort();
				}
				drop(rejected);
				self.log_sink.log_warn(
					"Session",
					&format!(
						"Transfer rejected: transfer_id already in use by the other direction: transfer_id={req_id}"
					),
					Some(&format!(
						"拒绝传输：该传输ID已被另一方向的传输占用: 传输ID={req_id}"
					)),
				);
				self.drop_pending_payload(&req_id);
				self.send_ctrl(CtrlMsg::ContentCancel {
					req_id,
					reason: "transfer id already in use".into(),
				})
				.await?;
				return Ok(());
			}
		}

		// 数据流可能先于 ContentBegin 到达（控制流/数据流独立交付）。B2 同一传输
		// 可能已暂存多条区间流，注册完成后逐条接入；header 与计划不匹配的会在
		// attach_payload 里按 gap/overlap/unexpected 失败整个传输。
		if let Some(pending_streams) = self.pending_payloads.remove(&req_id) {
			for pending in pending_streams {
				let opened = PayloadOpened {
					header: pending.header,
					recv: pending.recv,
					send: pending.send,
				};
				self.attach_payload(opened).await?;
				if !matches!(
					self.receivers.get(&req_id),
					Some(ReceiverState::Receiving { .. })
				) {
					// attach 失败已终止该传输（剩余暂存流随 drop 关闭）。
					break;
				}
			}
		}
		Ok(())
	}
}
