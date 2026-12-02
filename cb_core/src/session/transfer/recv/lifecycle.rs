// cb_core/src/session/transfer/recv/lifecycle.rs
//
// t52 阶段 1（纯移动，零语义变更）：取消/失败收尾、空闲与占位符回收、错误码映射。

use super::*;
use crate::api::events::CoreEvent;

impl SessionActor {
	/// 只取出 `Receiving` 状态；`Committing` 占位符必须留在 map 里，
	/// 否则同 req_id 的新 Begin 会在旧 commit 尚未结束时开写同一个 tmp 文件。
	pub(crate) fn take_receiving(&mut self, req_id: &str) -> Option<ReceiverState> {
		if matches!(
			self.receivers.get(req_id),
			Some(ReceiverState::Receiving { .. })
		) {
			self.receivers.remove(req_id)
		} else {
			None
		}
	}

	/// 立即终止一条接收中的传输：abort writer Task（RAII 删除 tmp 文件）与**全部**
	/// 区间接收任务，上报 TRANSFER_FAILED，并尽力通知对端停止发送（ContentCancel
	/// 是非致命的）。
	pub(crate) async fn abort_receiver(
		&mut self,
		req_id: &str,
		code: &str,
		detail: &str,
		peer_reason: &str,
	) {
		let Some(ReceiverState::Receiving {
			handle,
			range_handles,
			..
		}) = self.take_receiving(req_id)
		else {
			return;
		};
		// 直接 abort 而不是往有界 channel 里 await Cancel：这里同样不能阻塞 actor 主循环。
		// writer Task 的 TempFileGuard 在 drop 时删除 tmp 文件。
		handle.abort();
		// 每个区间的接收任务都持有 RecvStream；必须全部 abort，否则未取消的区间
		// 会继续读数据、继续占 QUIC 流（B1 只有一条流，B2 最多 6 条）。
		// abort/drop 后对端会收到 STOP_SENDING/RESET，write_all 立刻失败。
		for range_handle in range_handles.values() {
			range_handle.handle.abort();
		}
		// 若还有区间流在等待注册（Awaiting），一并丢弃，避免它继续占用流。
		self.pending_payloads.remove(req_id);
		self.record_cancelled_payload(req_id);
		self.emit_transfer_failed(req_id, code, detail);
		let _ = self
			.send_ctrl(CtrlMsg::ContentCancel {
				req_id: req_id.to_string(),
				reason: peer_reason.to_string(),
			})
			.await;
	}

	/// 记录一个已取消/已失败的 req_id，用于立即拒绝迟到的数据流。
	pub(crate) fn record_cancelled_payload(&mut self, req_id: &str) {
		if self.cancelled_payloads.len() >= MAX_CANCELLED_PAYLOADS {
			// 上限保护：清掉最旧的一半，绝不因对端刷 Cancel 而无界增长。
			let mut entries: Vec<(String, i64)> = self
				.cancelled_payloads
				.iter()
				.map(|(k, v)| (k.clone(), *v))
				.collect();
			entries.sort_by_key(|(_, ts)| *ts);
			let remove_count = entries.len() / 2;
			for (k, _) in entries.into_iter().take(remove_count) {
				self.cancelled_payloads.remove(&k);
			}
		}
		self.cancelled_payloads.insert(req_id.to_string(), now_ms());
	}

	/// 回收空闲超时的 receiver：对端开传输后保持心跳却不发数据时，
	/// 不能让它永久占着 tmp 文件与 fd。
	///
	/// B1 起额外回收三类占位符：
	/// - 等待 `ContentBegin` 超过宽限的数据流（未知 req_id）；
	/// - `ContentEnd` 先到、但数据流迟迟不到（协议错误，不 finalize 空文件）；
	/// - 过期的取消 tombstones。
	pub(crate) async fn sweep_idle_receivers(&mut self) {
		let now = now_ms();
		let idle: Vec<String> = self
			.receivers
			.iter()
			.filter_map(|(id, st)| match st {
				ReceiverState::Receiving { stats, .. }
					if receiver_idle_expired(now, stats.last_activity_ms()) =>
				{
					Some(id.clone())
				}
				_ => None,
			})
			.collect();
		for id in idle {
			self.log_sink.log_warn(
				"Session",
				&format!("Receiver idle timeout, cancelling transfer: transfer_id={id}"),
				Some(&format!(
					"接收方空闲超时，正在取消传输: 传输ID={id}，超时={RECEIVER_IDLE_TIMEOUT_MS}ms"
				)),
			);
			self.abort_receiver(
				&id,
				"TRANSFER_IDLE_TIMEOUT",
				"no data chunk received before idle timeout",
				"receiver idle timeout",
			)
			.await;
		}

		// `ContentEnd` 已到、但计划里还有区间没 FIN：超过宽限即判缺段（协议错误或
		// 发送端放弃），绝不挂起等一个永远不会来的 FIN，也绝不 commit 缺段文件。
		let missing_ranges: Vec<(String, String)> = self
			.receivers
			.iter()
			.filter_map(|(id, st)| match st {
				ReceiverState::Receiving {
					ranges,
					end_received: true,
					end_wait_started_ms,
					..
				} if !ranges.all_finished()
					&& now - *end_wait_started_ms > CONTENT_END_WITHOUT_PAYLOAD_GRACE_MS =>
				{
					let missing = ranges
						.slots
						.iter()
						.filter(|slot| slot.state != RangeSlotState::Finished)
						.map(|slot| format!("{}+{}", slot.offset, slot.length))
						.collect::<Vec<_>>()
						.join(",");
					Some((id.clone(), missing))
				}
				_ => None,
			})
			.collect();
		for (id, missing) in missing_ranges {
			self.log_sink.log_error(
				"Session",
				&format!(
					"ContentEnd without all ranges finished (protocol error), aborting transfer: transfer_id={id}, missing_ranges=[{missing}]"
				),
				Some(&format!(
					"收到 ContentEnd 但仍有区间未完成（协议错误），已终止传输: 传输ID={id}，缺失区间=[{missing}]"
				)),
				Some("TRANSFER_RANGE_MISSING"),
			);
			self.abort_receiver(
				&id,
				"TRANSFER_RANGE_MISSING",
				&format!("ContentEnd received but ranges still missing: [{missing}]"),
				"missing payload range",
			)
			.await;
		}

		// 未注册数据流的宽限回收：未知 req_id 或已取消传输。B2 每个 req_id
		// 可能暂存多条区间流，按条回收。
		let mut stale_pending: Vec<String> = Vec::new();
		for (id, pending_streams) in &mut self.pending_payloads {
			let before = pending_streams.len();
			pending_streams
				.retain(|pending| now - pending.opened_at_ms <= PAYLOAD_REGISTRATION_GRACE_MS);
			if pending_streams.len() != before {
				stale_pending.push(id.clone());
			}
		}
		self.pending_payloads
			.retain(|_, pending_streams| !pending_streams.is_empty());
		for id in stale_pending {
			let cancelled = self.cancelled_payloads.contains_key(&id);
			self.log_sink.log_warn(
				"Session",
				&format!(
					"Dropping payload streams without ContentBegin registration: transfer_id={id}, cancelled={cancelled}"
				),
				Some(&format!(
					"丢弃没有 ContentBegin 注册的数据流: 传输ID={id}，已取消={cancelled}"
				)),
			);
		}

		// 取消 tombstones 的 TTL 回收。
		self.cancelled_payloads
			.retain(|_, ts| now - *ts <= CANCELLED_PAYLOAD_TTL_MS);

		// 兜底：最终化任务若异常消失，Committing 占位符不能永久占着 req_id
		// 和并发名额（任务自身已有 CONTENT_END_TIMEOUT，正常路径不会走到这里）。
		let stale: Vec<String> = self
			.receivers
			.iter()
			.filter_map(|(id, st)| match st {
				ReceiverState::Committing {
					finalize_started_ms,
					..
				} if now - *finalize_started_ms > FINALIZE_PLACEHOLDER_GRACE_MS => Some(id.clone()),
				_ => None,
			})
			.collect();
		for id in stale {
			self.log_sink.log_error(
				"Session",
				&format!(
					"Finalizing transfer placeholder expired without result: transfer_id={id}"
				),
				Some(&format!("最终化占位符超时未收到结果，已回收: 传输ID={id}")),
				Some("FINALIZE_PLACEHOLDER_EXPIRED"),
			);
			self.receivers.remove(&id);
			// t20 B-2：占位符被回收也要收口，避免注册表槽位/permit 永久泄漏。
			let _ = self.transfer_finish(
				&id,
				TransferOutcome::Failed {
					code: crate::api::error::ErrorCode::ConnTimeout,
					message: Some("finalize placeholder expired".to_string()),
				},
			);
		}
	}
}

impl SessionActor {
	pub(crate) fn handle_content_cancel(&mut self, req_id: &str, reason: &str) {
		// 只取消 Receiving；正在 finalize 的（Committing）保持占位并交给超时逻辑处理。
		if let Some(ReceiverState::Receiving {
			handle,
			range_handles,
			..
		}) = self.take_receiving(req_id)
		{
			// abort writer Task（TempFileGuard 删除 tmp 文件）与**全部**区间接收任务
			// （drop RecvStream → 对端收到 STOP_SENDING/RESET），不 await 有界 channel。
			handle.abort();
			for range_handle in range_handles.values() {
				range_handle.handle.abort();
			}
			self.pending_payloads.remove(req_id);
			// 取消与数据流到达可能交叉：记一小段时间，迟到的数据流会被立即拒绝。
			self.record_cancelled_payload(req_id);

			// t20 B-2：取消事件 + permit/tmp/cache 收尾统一由注册表完成（幂等）。
			// 未登记（理论上不会发生：Begin 已登记）退化为直接发事件。
			if self.transfer_registry.contains(req_id) {
				let _ = self.transfer_finish(
					req_id,
					TransferOutcome::Cancelled {
						reason: reason.to_string(),
					},
				);
			} else {
				self.transfer_emit_unregistered(CoreEvent::TransferCancelled {
					transfer_id: req_id.to_string(),
				});
			}
		}
	}

	pub(crate) fn emit_transfer_failed(&mut self, tid: &str, code: &str, msg: &str) {
		// 记录传输失败日志（保持旧行为：每条失败路径都留一条诊断）。
		self.log_sink.log_error(
			"Session",
			&format!("Transfer failed: transfer_id={tid}, error={msg}"),
			Some(&format!("传输失败: 传输ID={tid}，错误={msg}")),
			Some(msg),
		);

		let error_code = transfer_error_code(code);
		// t20 B-2：**唯一收口**——已登记的传输由注册表发事件并释放 permit/tmp/修正
		// `content_cache`（重复调用幂等）；未登记的早期拒绝没有槽位可收，仍要发一条
		// `TRANSFER_FAILED` 让壳可见（序列化仍走 `effects.rs`，不重新手拼 JSON）。
		let outcome = TransferOutcome::Failed {
			code: error_code,
			message: Some(msg.to_string()),
		};
		if self.transfer_registry.contains(tid) {
			let _ = self.transfer_finish(tid, outcome);
		} else {
			self.transfer_emit_unregistered(CoreEvent::TransferFailed {
				transfer_id: tid.to_string(),
				code: error_code,
				message: Some(msg.to_string()),
			});
		}
	}
}

/// 旧协议字符串错误码 → §4.7.1 统一错误码。
///
/// 事件载荷只允许 `ErrorCode`（§4.5.6 / §4.7.1）；旧代码里的 `TRANSFER_*` 字符串
/// 继续保留在**协议消息**（`ContentCancel.code` / `ContentError` / 日志）里，事件侧
/// 统一映射。未知码按 `InternalError` 处理（失败绝不能被静默丢弃）。
fn transfer_error_code(code: &str) -> crate::api::error::ErrorCode {
	use crate::api::error::ErrorCode;
	match code {
		"CONN_TIMEOUT" | "COMMIT_TIMEOUT" | "TRANSFER_IDLE_TIMEOUT" => ErrorCode::ConnTimeout,
		"TRANSFER_DISK_FULL" | "COMMIT_FAILED" => ErrorCode::IoError,
		"TRANSFER_CANCELLED" => ErrorCode::TransferCancelled,
		"INVALID_TRANSFER_ID"
		| "TRANSFER_HEADER_MISMATCH"
		| "TRANSFER_RANGE_DUPLICATE"
		| "TRANSFER_RANGE_OVERLAP"
		| "TRANSFER_RANGE_LENGTH_MISMATCH"
		| "TRANSFER_RANGE_UNEXPECTED"
		| "TRANSFER_RANGE_MISSING"
		| "TRANSFER_ID_CONFLICT"
		| "TRANSFER_BACKPRESSURE" => ErrorCode::ProtocolMismatch,
		_ => ErrorCode::InternalError,
	}
}
