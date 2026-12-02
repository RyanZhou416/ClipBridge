// cb_core/src/session/transfer/recv/attach.rs
//
// t52 阶段 1（纯移动，零语义变更）：头部元数据校验、区间接入、数据流路由与区间事件处理。

use super::*;

/// 一条已通过头部校验的数据流，相对区间计划应执行的动作（T4）。
///
/// 历史缺陷：`route_range_header` 把「已 Attached」也判成 `Duplicate`，
/// `attach_payload` 收到后**静默 return** —— 发送端在网络错误后的合法重试
/// （同一区间重开一条流）会被丢掉，接收端再也等不到该区间的 FIN，只能靠
/// `ContentEnd` 宽限超时把整条传输判死。现在把三种情况分开：
/// - 计划内未接入 / 上次失败：正常接入；
/// - 同区间已有一条流在跑：作废旧流，由新流接管（重试继续）；
/// - 区间已完成：丢弃新流（重写已校验完成的区间会把账本拉回未完成状态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RangeStreamAction {
	/// 正常接入（首次接入，或该区间上次失败后的合法重试）。
	Attach(usize),
	/// 同一区间已有一条流在跑：作废旧流，由新流接管。
	Supersede(usize),
	/// 该区间已完成：丢弃这条流（只记日志，不再静默）。
	FinishedDuplicate(usize),
}

/// 数据流相对区间计划的完整判定（纯函数，供 `attach_payload` 与无 socket 回归共用）。
///
/// "同一区间连续两条流"是 T4 的核心回归：第一条还在跑时第二条必须**接管**，
/// 否则合法重试会被静默丢弃。
pub(crate) fn range_stream_action(
	ranges: &ReceiverRanges,
	offset: u64,
	length: u64,
) -> std::result::Result<RangeStreamAction, (&'static str, String)> {
	match route_range_header(ranges, offset, length) {
		RangeRoute::Attach(index) | RangeRoute::Retry(index) => {
			Ok(RangeStreamAction::Attach(index))
		}
		RangeRoute::Duplicate(index) => match ranges.slots.get(index).map(|slot| slot.state) {
			Some(RangeSlotState::Attached) => Ok(RangeStreamAction::Supersede(index)),
			Some(RangeSlotState::Finished) => Ok(RangeStreamAction::FinishedDuplicate(index)),
			// 防御：actor 单线程，判定与消费在同一临界区内；真出现了也按"接入"处理，
			// 绝不静默丢流。
			_ => Ok(RangeStreamAction::Attach(index)),
		},
		RangeRoute::Overlap => Err((
			"TRANSFER_RANGE_OVERLAP",
			format!("range {offset}+{length} overlaps a planned range"),
		)),
		RangeRoute::LengthMismatch => Err((
			"TRANSFER_RANGE_LENGTH_MISMATCH",
			format!("range at offset {offset} has length {length}, which does not match the plan"),
		)),
		RangeRoute::Unexpected => Err((
			"TRANSFER_RANGE_UNEXPECTED",
			format!("range {offset}+{length} is not part of the declared plan"),
		)),
	}
}

impl SessionActor {
	/// 丢弃所有仍在等待 `ContentBegin` 的数据流（receiver 被拒绝/已存在时）。
	pub(crate) fn drop_pending_payload(&mut self, req_id: &str) {
		if self.pending_payloads.remove(req_id).is_some() {
			self.log_sink.log_warn(
				"Session",
				&format!(
					"Dropping payload streams that will never be registered: transfer_id={req_id}"
				),
				Some(&format!(
					"丢弃无法注册的数据流（传输已被拒绝或已存在）: 传输ID={req_id}"
				)),
			);
		}
	}

	/// 校验数据流头的**元数据**与已登记的 `ContentBegin` 一致。
	///
	/// 区间 offset/length 不在这里比较，而由 [`route_range_header`] 对照
	/// `ContentBegin.ranges` 精确匹配（B2）。这里只守住 item/file/整文件 sha
	/// 三个字段，避免对端用同 req_id 的头部把不同内容拼在一起。
	pub(crate) fn validate_payload_header(
		header: &TransferHeader,
		item_id: &str,
		file_id: Option<&str>,
		expected_sha256: &str,
	) -> std::result::Result<(), String> {
		if header.item_id != item_id {
			return Err(format!(
				"item_id mismatch: header={}, begin={item_id}",
				header.item_id
			));
		}
		if header.file_id.as_deref() != file_id {
			return Err(format!(
				"file_id mismatch: header={:?}, begin={file_id:?}",
				header.file_id
			));
		}
		if header.sha256 != expected_sha256 {
			return Err(format!(
				"sha256 mismatch: header={}, begin={expected_sha256}",
				header.sha256
			));
		}
		Ok(())
	}

	/// 把一条**区间**数据流接入已登记的 receiver：启动该区间的接收任务并登记
	/// abort 句柄与接入代次。同一 req_id 的多个区间可以并发、乱序接入。
	///
	/// - 元数据不一致 → 整传输失败（`TRANSFER_HEADER_MISMATCH`）；
	/// - 区间与计划不匹配 → 重叠/错位/未声明/长度不符，整传输失败；
	/// - 同一区间已有一条流在跑 → 作废旧流、由新流接管（T4：合法重试不丢）；
	/// - 区间已完成 → 丢弃这条流（记 warn，不再静默）。
	pub(crate) async fn attach_payload(&mut self, opened: PayloadOpened) -> Result<()> {
		let req_id = opened.header.req_id.clone();

		// 第一段：只读借用完成校验与路由，避免在借用期间调用 &mut self 方法。
		let routing = {
			let Some(ReceiverState::Receiving {
				item_id,
				file_id,
				expected_sha256,
				ranges,
				..
			}) = self.receivers.get(&req_id)
			else {
				// 调用方已做过路由判定；这里再防御一次（状态可能在 await 间隙变化）。
				return Ok(());
			};
			if let Err(detail) = Self::validate_payload_header(
				&opened.header,
				item_id,
				file_id.as_deref(),
				expected_sha256,
			) {
				Err((
					"TRANSFER_HEADER_MISMATCH",
					format!("payload header rejected: {detail}"),
				))
			} else {
				range_stream_action(ranges, opened.header.offset, opened.header.length)
			}
		};

		let (index, supersede) = match routing {
			Ok(RangeStreamAction::Attach(index)) => (index, false),
			Ok(RangeStreamAction::Supersede(index)) => (index, true),
			Ok(RangeStreamAction::FinishedDuplicate(_)) => {
				// 区间已 FIN 且字节数正确：数据已验证完成，重写只会破坏账本状态。
				self.log_sink.log_warn(
					"Session",
					&format!(
						"Dropping duplicate payload stream for a finished range: transfer_id={req_id}, offset={}, length={}",
						opened.header.offset, opened.header.length
					),
					Some(&format!(
						"丢弃已完成区间的重复数据流: 传输ID={req_id}，偏移={}，长度={}",
						opened.header.offset, opened.header.length
					)),
				);
				return Ok(());
			}
			Err((code, detail)) => {
				self.log_sink.log_error(
					"Session",
					&format!(
						"Rejecting payload range: transfer_id={req_id}, code={code}, detail={detail}"
					),
					Some(&format!(
						"拒绝区间数据流: 传输ID={req_id}，错误码={code}，详情={detail}"
					)),
					Some(code),
				);
				drop(opened);
				self.abort_receiver(&req_id, code, &detail, "invalid payload range")
					.await;
				return Ok(());
			}
		};

		// 第二段：登记 Attached 并启动该区间的接收任务。
		// t20 B-2：第一次接入数据流即进入 Streaming（重复接入幂等）。
		let _ = self
			.transfer_registry
			.transition(&req_id, TransferState::Streaming);
		let sink = self.sink.clone();
		let event_tx = self.payload_event_tx.clone();
		let Some(ReceiverState::Receiving {
			tx,
			budget,
			stats,
			item_id,
			total_bytes,
			hard_cap_bytes,
			ranges,
			range_handles,
			next_range_epoch,
			..
		}) = self.receivers.get_mut(&req_id)
		else {
			return Ok(());
		};
		let range = ranges.slots[index];
		// T4：同一区间的新流接管 —— 作废旧流（abort 后它的读取任务立即结束，连接侧
		// 复位该流），并领取一个**递增**的代次：旧流若已经把事件排进通道，代次不匹配
		// 会被丢弃，绝不会被误记到新流上。
		let epoch = *next_range_epoch;
		*next_range_epoch = next_range_epoch.saturating_add(1);
		if let Some(previous) = range_handles.remove(&range.offset) {
			previous.handle.abort();
			self.log_sink.log_info(
				"Session",
				&format!(
					"Superseded in-flight range stream: transfer_id={req_id}, offset={}, previous_epoch={}, new_epoch={epoch}, retry={supersede}",
					range.offset, previous.epoch
				),
				Some(&format!(
					"已作废仍在跑的旧区间流并交由新流接管: 传输ID={req_id}，偏移={}，旧代次={}，新代次={epoch}，重试={supersede}",
					range.offset, previous.epoch
				)),
			);
		}
		ranges.set_state(index, RangeSlotState::Attached);
		let receiver_task_inbox = ReceiverInbox::new(tx.clone(), budget.clone(), range.offset);
		let stats_clone = stats.clone();
		let item_id_clone = item_id.clone();
		let total = *total_bytes;
		let hard_cap = *hard_cap_bytes;
		let event_req_id = req_id.clone();

		let handle = self
			.tasks
			.spawn_named("payload-range", async move {
				let event = receive_payload_stream(
					opened.recv,
					opened.send,
					event_req_id,
					item_id_clone,
					range.offset,
					range.length,
					epoch,
					total,
					hard_cap,
					receiver_task_inbox,
					stats_clone,
					sink,
				)
				.await;
				// actor 已结束（通道关闭）时忽略；否则由 actor 收尾。
				let _ = event_tx.send(event).await;
			})
			.abort_handle();
		range_handles.insert(range.offset, RangeAttempt { epoch, handle });
		Ok(())
	}

	/// 处理一条已读完头部的入站数据流（actor select 分支）。
	pub(crate) async fn handle_payload_opened(&mut self, opened: PayloadOpened) -> Result<()> {
		let req_id = opened.header.req_id.clone();
		let receiver_exists = matches!(
			self.receivers.get(&req_id),
			Some(ReceiverState::Receiving { .. })
		);
		let commit_in_progress = matches!(
			self.receivers.get(&req_id),
			Some(ReceiverState::Committing { .. })
		);
		let route = route_payload_stream(
			receiver_exists,
			commit_in_progress,
			self.cancelled_payloads.contains_key(&req_id),
		);

		match route {
			PayloadRoute::ReceiverReady => self.attach_payload(opened).await,
			PayloadRoute::AwaitRegistration => {
				// B2：同一 req_id 的多条区间流都可能先于 ContentBegin 到达，
				// 但每个 req_id 最多暂存计划上限条，且同 offset 不得重复。
				let total_pending: usize = self.pending_payloads.values().map(Vec::len).sum();
				if total_pending >= MAX_PENDING_PAYLOAD_STREAMS {
					self.log_sink.log_warn(
						"Session",
						&format!(
							"Rejecting payload stream: {MAX_PENDING_PAYLOAD_STREAMS} streams already waiting for ContentBegin (transfer_id={req_id})"
						),
						Some(&format!(
							"拒绝数据流：已有 {MAX_PENDING_PAYLOAD_STREAMS} 条流在等待 ContentBegin（传输ID={req_id}）"
						)),
					);
					return Ok(());
				}
				let pending = self.pending_payloads.entry(req_id.clone()).or_default();
				if pending.len() >= MAX_PAYLOAD_STREAMS_PER_TRANSFER {
					self.log_sink.log_warn(
						"Session",
						&format!(
							"Rejecting payload stream: {MAX_PAYLOAD_STREAMS_PER_TRANSFER} pending ranges already waiting (transfer_id={req_id})"
						),
						Some(&format!(
							"拒绝数据流：同一传输已有 {MAX_PAYLOAD_STREAMS_PER_TRANSFER} 条待注册区间流（传输ID={req_id}）"
						)),
					);
					return Ok(());
				}
				if pending
					.iter()
					.any(|item| item.header.offset == opened.header.offset)
				{
					self.log_sink.log_warn(
						"Session",
						&format!(
							"Rejecting duplicate pending payload stream: transfer_id={req_id}, offset={}",
							opened.header.offset
						),
						Some(&format!(
							"拒绝重复的待注册数据流: 传输ID={req_id}，偏移={}",
							opened.header.offset
						)),
					);
					return Ok(());
				}
				pending.push(PendingPayload {
					header: opened.header,
					recv: opened.recv,
					send: opened.send,
					opened_at_ms: now_ms(),
				});
				self.log_sink.log_debug(
					"Session",
					&format!(
						"Payload stream arrived before ContentBegin; holding for registration: transfer_id={req_id}"
					),
					Some(&format!(
						"数据流先于 ContentBegin 到达，暂存等待注册: 传输ID={req_id}"
					)),
				);
				Ok(())
			}
			PayloadRoute::Duplicate => {
				self.log_sink.log_warn(
					"Session",
					&format!("Rejecting payload stream while finalizing: transfer_id={req_id}"),
					Some(&format!("拒绝最终化中的重复数据流: 传输ID={req_id}")),
				);
				Ok(())
			}
			PayloadRoute::Cancelled => {
				self.log_sink.log_warn(
					"Session",
					&format!(
						"Rejecting payload stream for cancelled transfer: transfer_id={req_id}"
					),
					Some(&format!("拒绝已取消传输的数据流: 传输ID={req_id}")),
				);
				Ok(())
			}
		}
	}

	/// 处理区间接收任务的完成/失败事件（actor select 分支）。
	pub(crate) async fn handle_payload_event(&mut self, event: PayloadEvent) -> Result<()> {
		match event {
			PayloadEvent::RangeFinished {
				req_id,
				offset,
				received,
				epoch,
			} => {
				let outcome = {
					let Some(ReceiverState::Receiving {
						ranges,
						range_handles,
						end_received,
						..
					}) = self.receivers.get_mut(&req_id)
					else {
						return Ok(());
					};
					// T4：只接受"当前代次"的事件 —— 被新流接管后 abort 的旧流可能早已
					// 把一条完成事件排进通道，代次不匹配就必须丢弃（否则会把新流还在
					// 写的区间提前标成 Finished 并提前 finalize）。
					if range_handles
						.get(&offset)
						.is_none_or(|attempt| attempt.epoch != epoch)
					{
						None
					} else {
						match ranges.slot_at_offset(offset) {
							Some(index)
								if ranges.slots[index].state == RangeSlotState::Attached =>
							{
								if received != ranges.slots[index].length {
									Some(Err((
										"TRANSFER_RANGE_UNDERRUN",
										format!(
											"range {offset} reported {received} bytes, planned {}",
											ranges.slots[index].length
										),
									)))
								} else {
									ranges.set_state(index, RangeSlotState::Finished);
									range_handles.remove(&offset);
									Some(Ok(*end_received && ranges.all_finished()))
								}
							}
							// 重复/迟到事件：忽略（取消后 FIN 可能晚到）。
							_ => None,
						}
					}
				};
				match outcome {
					Some(Ok(true)) => self.begin_finalize(&req_id),
					Some(Err((code, detail))) => {
						self.abort_receiver(&req_id, code, &detail, "range byte count mismatch")
							.await;
					}
					// 区间已完成但 ContentEnd 未到（或还有别的区间未完成/重复事件）：
					// 保持 Receiving，由 ContentEnd / idle sweep 兜底。
					Some(Ok(false)) | None => {}
				}
			}
			PayloadEvent::RangeFailed {
				req_id,
				offset,
				code,
				detail,
				retryable,
				epoch,
			} => {
				// T4：被接管的旧流迟到事件一律忽略（否则会把新流的槽位标成失败，
				// 让一个本来能完成的区间永远等不到 FIN）。
				let current_attempt = matches!(
					self.receivers.get(&req_id),
					Some(ReceiverState::Receiving { range_handles, .. })
						if range_handles.get(&offset).is_some_and(|attempt| attempt.epoch == epoch)
				);
				if !current_attempt {
					self.log_sink.log_debug(
						"Session",
						&format!(
							"Ignoring payload failure from a superseded range stream: transfer_id={req_id}, offset={offset}, epoch={epoch}, code={code}"
						),
						Some(&format!(
							"忽略已被接管的旧区间流的失败事件: 传输ID={req_id}，偏移={offset}，代次={epoch}，错误码={code}"
						)),
					);
					return Ok(());
				}
				if retryable {
					// 只标记该区间失败：发送端会降 N + 冷却 2T 后从同一 offset
					// 重开一条流；这里保留 receiver 的 tmp 文件与其它区间。
					if let Some(ReceiverState::Receiving {
						ranges,
						range_handles,
						..
					}) = self.receivers.get_mut(&req_id)
					{
						if let Some(index) = ranges.slot_at_offset(offset) {
							ranges.set_state(index, RangeSlotState::Failed);
						}
						range_handles.remove(&offset);
					}
					self.log_sink.log_warn(
						"Session",
						&format!(
							"Range stream failed, waiting for retry from sender: transfer_id={req_id}, offset={offset}, code={code}, detail={detail}"
						),
						Some(&format!(
							"区间数据流失败，等待发送端退避后重试: 传输ID={req_id}，偏移={offset}，错误码={code}，详情={detail}"
						)),
					);
				} else {
					self.log_sink.log_error(
						"Session",
						&format!(
							"Transfer aborted by payload range: transfer_id={req_id}, offset={offset}, code={code}, detail={detail}"
						),
						Some(&format!(
							"区间数据流失败，已终止传输: 传输ID={req_id}，偏移={offset}，错误码={code}，详情={detail}"
						)),
						Some(&detail),
					);
					self.abort_receiver(&req_id, &code, &detail, "payload range failed")
						.await;
				}
			}
		}
		Ok(())
	}
}
