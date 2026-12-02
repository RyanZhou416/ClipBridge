// cb_core/src/session/transfer/recv/stream.rs
//
// t52 阶段 1（纯移动，零语义变更）：数据流头部读写、accept loop 与单区间接收任务。

use super::*;
use crate::api::events::CoreEvent;

/// 从数据流读取 `TransferHeader`（`[u32 LE len][postcard]`）。
///
/// 长度前缀先做上限校验：绝不按对端声明的巨大长度分配内存。
pub(crate) async fn read_payload_header(recv: &mut RecvStream) -> Result<TransferHeader> {
	let mut len_buf = [0u8; TRANSFER_HEADER_LEN_BYTES];
	recv.read_exact(&mut len_buf)
		.await
		.context("payload header length read failed")?;
	let len = u32::from_le_bytes(len_buf) as usize;
	if len == 0 || len > MAX_TRANSFER_HEADER_BYTES {
		anyhow::bail!("invalid payload header length: {len} (max {MAX_TRANSFER_HEADER_BYTES})");
	}
	let mut body = vec![0u8; len];
	recv.read_exact(&mut body)
		.await
		.context("payload header body read failed")?;
	TransferHeader::decode(&body)
}

/// 在数据流上写入头部（随后由调用方写原始文件字节并 `finish`）。
pub(crate) async fn write_payload_header(
	send: &mut SendStream,
	header: &TransferHeader,
) -> Result<()> {
	let frame = encode_transfer_header_frame(header)?;
	send.write_all(&frame)
		.await
		.context("payload header write failed")
}

/// 每传输数据流的 accept loop（与 actor 并行运行）。
///
/// 它只做一件事：`accept_bi()` → 在独立任务里读头部（带超时与并发上限）→ 把
/// `PayloadOpened` 交给 actor 路由。真正的数据接收由 actor 在路由成功后 spawn
/// 的接收任务完成。
///
/// 头部读取必须放在独立任务里：否则一个打开流后不写头的对端就能把 accept loop
/// 卡住，让同一连接上后续所有数据流都无法接入。
pub(crate) fn spawn_payload_accept_loop(
	conn: Connection,
	opened_tx: mpsc::Sender<PayloadOpened>,
	log_sink: crate::logs::LogSink,
	tasks: crate::runtime::CoreTasks,
) -> tokio::task::AbortHandle {
	// `tasks` 会被下面的 `async move` 捕获（供 accept loop 内部继续派生头部读取任务），
	// 所以派生本任务时先 clone 一个 spawner，避免「借用的同时被 move 走」（E0505）。
	let spawner = tasks.clone();
	let task = spawner.spawn_named("payload-accept-loop", async move {
		// 头部读取任务的并发上限。B1 每个传输只有一条数据流，正常并发 ≤ 8；
		// 留 16 个槽位吸收"已取消/已结束"前后的短暂重叠。
		let readers = Arc::new(Semaphore::new(MAX_PAYLOAD_HEADER_READERS));
		loop {
			let Ok((send, mut recv)) = conn.accept_bi().await else {
				// 连接已关闭 / 会话结束：accept loop 自然退出。
				break;
			};

			let Ok(permit) = readers.clone().try_acquire_owned() else {
				log_sink.log_warn(
					"Session",
					&format!(
						"Rejecting payload stream: {MAX_PAYLOAD_HEADER_READERS} header reads already in flight"
					),
					Some(&format!(
						"拒绝数据流：已有 {MAX_PAYLOAD_HEADER_READERS} 个头部读取任务在处理"
					)),
				);
				let mut send = send;
				let mut recv = recv;
				let _ = send.reset(0u32.into());
				let _ = recv.stop(0u32.into());
				continue;
			};

			let tx = opened_tx.clone();
			let log = log_sink.clone();
			tasks.spawn_named("payload-header-read", async move {
				// 许可在头部读取完成后释放；数据流本身由 actor/接收任务继续持有。
				let _permit = permit;
				match tokio::time::timeout(PAYLOAD_HEADER_TIMEOUT, read_payload_header(&mut recv))
					.await
				{
					Ok(Ok(header)) => {
						// actor 已结束时 send 失败，数据流随闭包结束一起关闭。
						let _ = tx.send(PayloadOpened { header, recv, send }).await;
					}
					Ok(Err(e)) => {
						log.log_warn(
							"Session",
							&format!("Rejected payload stream: invalid header: {e}"),
							Some(&format!("拒绝数据流：头部无效: {e}")),
						);
					}
					Err(_) => {
						log.log_warn(
							"Session",
							&format!(
								"Rejected payload stream: header not received within {}ms",
								PAYLOAD_HEADER_TIMEOUT.as_millis()
							),
							Some(&format!(
								"拒绝数据流：{}ms 内未收到头部",
								PAYLOAD_HEADER_TIMEOUT.as_millis()
							)),
						);
					}
				}
			});
		}
	});
	task.abort_handle()
}

/// 接收端单条**区间**数据流的读取任务（B2）。
///
/// 它把数据流字节聚合成 [`UPLOAD_CHUNK_BYTES`] 大小的块，经
/// [`ReceiverInbox::push_or_wait`] 推进 writer channel（块携带绝对偏移，writer
/// 负责乱序定位写），并维护 [`PayloadStats`] 与进度事件。
///
/// `epoch` 是本次接入的代次（T4）：完成/失败事件都带回去，actor 用它丢弃"已被
/// 同区间新流接管"的旧流迟到事件。
///
/// 失败语义：
/// - 本区间字节数超过 `range_length` / 总大小 / 硬上限：**致命**，整传输失败；
/// - FIN 时字节数不足 `range_length`：**致命**（`TRANSFER_RANGE_UNDERRUN`），
///   绝不把缺字节的区间当成完成；
/// - 网络 reset/连接中断：**可重试**（`retryable=true`），actor 只把该区间标记
///   为 Failed；发送端降 N 后从同一 offset 重写。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn receive_payload_stream(
	mut recv: RecvStream,
	_send: SendStream,
	req_id: String,
	// item_id 仅用于日志/载荷展示（§4.5.6 的 TRANSFER_PROGRESS 不含 item_id）。
	_item_id: String,
	range_offset: u64,
	range_length: u64,
	epoch: u64,
	total_bytes: u64,
	hard_cap_bytes: u64,
	mut inbox: ReceiverInbox,
	stats: Arc<PayloadStats>,
	sink: Arc<dyn CoreEventSink>,
) -> PayloadEvent {
	let mut buf = bytes::BytesMut::with_capacity(UPLOAD_CHUNK_BYTES);
	let mut range_received = 0u64;
	let mut last_progress_emit = 0i64;

	macro_rules! fail {
		($code:expr, $detail:expr, $retryable:expr) => {
			return PayloadEvent::RangeFailed {
				req_id,
				offset: range_offset,
				epoch,
				code: $code.to_string(),
				detail: $detail,
				retryable: $retryable,
			}
		};
	}

	loop {
		// 单次最多读一个分块大小：`Chunk` 边界不代表对端 write 边界，限制上限可以
		// 让聚合缓冲区（≤ 2 个分块）与在途预算保持可预测。
		match recv.read_chunk(UPLOAD_CHUNK_BYTES, true).await {
			Ok(Some(chunk)) => {
				buf.extend_from_slice(&chunk.bytes);
				if buf.len() < UPLOAD_CHUNK_BYTES {
					continue;
				}
				let data = buf.split().freeze();
				let chunk_len = data.len() as u64;

				// 区间越界：本区间声明的 length 是硬边界，多 1 字节都失败。
				if range_received.saturating_add(chunk_len) > range_length {
					fail!(
						"TRANSFER_RANGE_OVERRUN",
						format!(
							"range {range_offset} received={range_received}+{chunk_len}, declared_length={range_length}"
						),
						false
					);
				}
				let absolute_received = range_offset.saturating_add(range_received);
				if let Some(code) =
					chunk_overrun(absolute_received, chunk_len, total_bytes, hard_cap_bytes)
				{
					fail!(
						code,
						format!(
							"absolute_received={absolute_received}+{chunk_len}, declared_total={total_bytes}, hard_cap={hard_cap_bytes}"
						),
						false
					);
				}

				match inbox.push_or_wait(data).await {
					PushOutcome::Queued | PushOutcome::Paused => {}
					PushOutcome::Overflow => fail!(
						"TRANSFER_BACKPRESSURE",
						format!(
							"writer backpressure: pending buffer exceeded {MAX_PENDING_BYTES_PER_RECEIVER} bytes"
						),
						false
					),
					PushOutcome::Closed => fail!(
						"WRITE_TASK_DEAD",
						"writer task exited while receiving payload".to_string(),
						false
					),
				}

				range_received = range_received.saturating_add(chunk_len);
				let now = now_ms();
				stats.record_chunk(chunk_len, now);
				if now - last_progress_emit > 200 {
					// C-1（t38）：类型化进度事件；是否走进度通道由 `CoreEvent::channel()`
					// 决定（`EventSinkProxy` 归一信封），这里不再手拼 JSON。
					crate::session::events::emit(
						&sink,
						&CoreEvent::TransferProgress {
							transfer_id: req_id.clone(),
							bytes_done: stats.received_bytes(),
							bytes_total: total_bytes,
						},
					);
					last_progress_emit = now;
				}
			}
			Ok(None) => {
				// FIN：把最后不足一个分块的尾巴也交给 writer。
				if !buf.is_empty() {
					let data = buf.split().freeze();
					let chunk_len = data.len() as u64;
					if range_received.saturating_add(chunk_len) > range_length {
						fail!(
							"TRANSFER_RANGE_OVERRUN",
							format!(
								"range {range_offset} received={range_received}+{chunk_len}, declared_length={range_length}"
							),
							false
						);
					}
					let absolute_received = range_offset.saturating_add(range_received);
					if let Some(code) =
						chunk_overrun(absolute_received, chunk_len, total_bytes, hard_cap_bytes)
					{
						fail!(
							code,
							format!(
								"absolute_received={absolute_received}+{chunk_len}, declared_total={total_bytes}, hard_cap={hard_cap_bytes}"
							),
							false
						);
					}
					match inbox.push_or_wait(data).await {
						PushOutcome::Queued | PushOutcome::Paused => {
							range_received = range_received.saturating_add(chunk_len);
							stats.record_chunk(chunk_len, now_ms());
						}
						PushOutcome::Overflow => fail!(
							"TRANSFER_BACKPRESSURE",
							format!(
								"writer backpressure: pending buffer exceeded {MAX_PENDING_BYTES_PER_RECEIVER} bytes"
							),
							false
						),
						PushOutcome::Closed => fail!(
							"WRITE_TASK_DEAD",
							"writer task exited while receiving payload".to_string(),
							false
						),
					}
				}
				if range_received != range_length {
					stats.discard_bytes(range_received);
					fail!(
						"TRANSFER_RANGE_UNDERRUN",
						format!(
							"range {range_offset} finished early: received={range_received}, declared_length={range_length}"
						),
						false
					);
				}
				stats.touch(now_ms());
				return PayloadEvent::RangeFinished {
					req_id,
					offset: range_offset,
					received: range_received,
					epoch,
				};
			}
			Err(e) => {
				// 网络错误可重试：把本区间已计入进度的字节扣回，发送端会从
				// 区间起点重写（writer 按偏移覆盖）。
				stats.discard_bytes(range_received);
				fail!(
					"TRANSFER_STREAM_ERROR",
					format!("payload stream reset/closed before FIN: {e}"),
					true
				);
			}
		}
	}
}
