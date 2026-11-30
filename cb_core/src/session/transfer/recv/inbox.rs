// cb_core/src/session/transfer/recv/inbox.rs
//
// t52 阶段 1（纯移动，零语义变更）：writer 投递队列（`ReceiverInbox`）、writer 侧消息与
// 独立最终化任务（`finalize_receiver`）。actor 主循环绝不在这些 `.await` 上阻塞。

use super::*;

pub(crate) enum ReceiverTaskMsg {
	Chunk {
		/// 本块在临时文件中的**绝对**偏移。B2 的区间任务各自顺序产出，
		/// 但不同区间会交错推进，writer 必须按偏移定位写入（乱序写）。
		offset: u64,
		data: bytes::Bytes,
		/// 在途字节预算许可：writer 写完（或消息被丢弃）才归还，从而把内存占用
		/// 限制在 [`MAX_INFLIGHT_BYTES_PER_RECEIVER`] 以内。
		permit: OwnedSemaphorePermit,
	},
	Finish {
		/// `ContentBegin.sha256`：整文件 hash（不是区间 hash）。
		expected_sha256: String,
		/// 本传输是否覆盖整个文件（base_offset == 0 且区间并集 == total_bytes）。
		/// 只有完整传输才在 commit 前按顺序重读临时文件校验整文件 hash；
		/// 断点续传（非 0 起点）无法重算整文件 hash，跳过校验并记警告。
		verify_whole_file: bool,
		reply_tx: oneshot::Sender<Result<FinalizeOutcome>>, // 返回最终文件路径与持久化状态
	},
}

/// 最终化成功后的产物。
///
/// - `path`：对外可见的最终路径（materialize 后的视图或 blob 本身）；
/// - `blob_path`：CAS 里已 rename 的 blob（后台补同步按它取 `sync_data`）；
/// - `durability`：本次 commit 是否已同步落盘 / 是否 pending / 是否按 never 跳过。
pub(crate) struct FinalizeOutcome {
	pub(crate) path: PathBuf,
	pub(crate) blob_path: PathBuf,
	pub(crate) durability: DurabilityOutcome,
}

/// 单个入站传输的投递队列（writer Task 之前）。
///
/// 背景：B1 之前所有传输的帧复用同一条双向流，actor 只能逐个 `reader.next()`
/// 读帧；一旦在某个传输的 writer 有界 channel 上 `.await`，整条连接都会被队头
/// 阻塞。因此旧路径必须是非阻塞的 try_send + pending 暂存。
///
/// B1 起每个传输独占一条数据流，接收任务可以安全地等待自己的 writer，因此
/// 正常路径走 [`ReceiverInbox::push_or_wait`]；`try_push` / `flush_pending` 的
/// 非阻塞路径保留给最终化与单元测试，并继续守住
/// [`MAX_PENDING_BYTES_PER_RECEIVER`] 的积压上限：
///
/// 1. 优先 `try_send`；成功即完成，永不等待；
/// 2. channel 满或 12 MiB 在途预算耗尽 → 把块放进 `pending` 并标记 `paused`；
/// 3. `push_or_wait` 在 Paused 后立即 `flush_all`，等待 writer 排空后按原顺序补发；
/// 4. `pending` 超过 4 MiB → 判定 writer 完全跟不上，该传输失败（不丢数据、
///    不静默损坏，也不把内存变成无界）。
pub(crate) struct ReceiverInbox {
	pub(crate) tx: mpsc::Sender<ReceiverTaskMsg>,
	pub(crate) budget: Arc<Semaphore>,
	/// 下一个数据块在临时文件里的绝对偏移。区间内块是顺序到达的，因此只需
	/// 单调前进；不同区间交错写入由 writer 按偏移 seek 处理。
	pub(crate) next_offset: u64,
	pub(crate) pending: VecDeque<(u64, bytes::Bytes)>,
	pub(crate) pending_bytes: usize,
	pub(crate) paused: bool,
}

/// [`ReceiverInbox::try_push`] / [`ReceiverInbox::flush_pending`] 的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PushOutcome {
	/// 已全部进入 writer channel（pending 也清空了）。
	Queued,
	/// 仍有积压，数据已暂存，等 writer 恢复后继续。
	Paused,
	/// pending 预算耗尽，该传输必须中止。
	Overflow,
	/// writer Task 已退出。
	Closed,
}

impl ReceiverInbox {
	pub(crate) fn new(
		tx: mpsc::Sender<ReceiverTaskMsg>,
		budget: Arc<Semaphore>,
		range_offset: u64,
	) -> Self {
		Self {
			tx,
			budget,
			next_offset: range_offset,
			pending: VecDeque::new(),
			pending_bytes: 0,
			paused: false,
		}
	}

	/// 把 pending 中的块按顺序推进 writer channel，**永不 await**。
	pub(crate) fn flush_pending(&mut self) -> PushOutcome {
		while let Some((offset, front)) = self.pending.front() {
			// 块大小受 UPLOAD_CHUNK_BYTES 约束，一定放得进 u32；异常超大值按不可获取处理。
			let len = u32::try_from(front.len()).unwrap_or(u32::MAX);
			let Ok(permit) = self.budget.clone().try_acquire_many_owned(len) else {
				return PushOutcome::Paused;
			};
			let offset = *offset;
			let (_, data) = self.pending.pop_front().expect("front() 刚刚确认队列非空");
			self.pending_bytes -= data.len();
			match self.tx.try_send(ReceiverTaskMsg::Chunk {
				offset,
				data,
				permit,
			}) {
				Ok(()) => {}
				Err(mpsc::error::TrySendError::Full(msg)) => {
					// 槽位又被占满：原样放回队首，保证顺序；许可随消息一起 drop。
					// 本方法只会发送 Chunk 变体，其他变体不可能出现。
					if let ReceiverTaskMsg::Chunk { offset, data, .. } = msg {
						self.pending_bytes += data.len();
						self.pending.push_front((offset, data));
					}
					return PushOutcome::Paused;
				}
				Err(mpsc::error::TrySendError::Closed(_)) => {
					self.pending.clear();
					self.pending_bytes = 0;
					return PushOutcome::Closed;
				}
			}
		}
		self.paused = false;
		PushOutcome::Queued
	}

	/// 非阻塞投递一个数据块：先 flush 旧 pending，再直接入 channel。
	pub(crate) fn try_push(&mut self, data: bytes::Bytes) -> PushOutcome {
		let offset = self.next_offset;
		let len = data.len() as u64;
		let outcome = self.try_push_at(offset, data);
		// writer 已退出时数据没人消费，游标前进与否都无所谓；其余路径的数据
		// 都已进入 channel 或 pending，必须前进。
		if outcome != PushOutcome::Closed {
			self.next_offset = offset.saturating_add(len);
		}
		outcome
	}

	pub(crate) fn try_push_at(&mut self, offset: u64, data: bytes::Bytes) -> PushOutcome {
		if self.paused || !self.pending.is_empty() {
			match self.flush_pending() {
				PushOutcome::Closed => return PushOutcome::Closed,
				PushOutcome::Paused => return self.push_pending(offset, data),
				// 积压已全部推进 channel，可以继续走下面的直发路径。
				PushOutcome::Queued | PushOutcome::Overflow => {}
			}
		}

		let permit_len = u32::try_from(data.len()).unwrap_or(u32::MAX);
		match self.budget.clone().try_acquire_many_owned(permit_len) {
			Ok(permit) => match self.tx.try_send(ReceiverTaskMsg::Chunk {
				offset,
				data,
				permit,
			}) {
				Ok(()) => PushOutcome::Queued,
				Err(mpsc::error::TrySendError::Full(msg)) => {
					// 本方法只会发送 Chunk 变体，其他变体不可能出现。
					if let ReceiverTaskMsg::Chunk { data, .. } = msg {
						self.push_pending(offset, data)
					} else {
						PushOutcome::Paused
					}
				}
				Err(mpsc::error::TrySendError::Closed(_)) => PushOutcome::Closed,
			},
			// 在途字节预算耗尽（writer 慢）：暂存而不是等待。
			Err(_) => self.push_pending(offset, data),
		}
	}

	pub(crate) fn push_pending(&mut self, offset: u64, data: bytes::Bytes) -> PushOutcome {
		if self.pending_bytes.saturating_add(data.len()) > MAX_PENDING_BYTES_PER_RECEIVER {
			return PushOutcome::Overflow;
		}
		self.pending_bytes += data.len();
		self.pending.push_back((offset, data));
		self.paused = true;
		PushOutcome::Paused
	}

	/// 接收任务专用：投递一个数据块，背压满时**等待** writer 排空。
	///
	/// 与 `try_push` 的唯一区别是 Paused 后会调用 [`Self::flush_all`]（允许 await）。
	/// 这条路径只被单条区间数据流的接收任务使用，因此等待只会阻塞本区间，
	/// 不会影响控制流、心跳或其他传输。
	pub(crate) async fn push_or_wait(&mut self, data: bytes::Bytes) -> PushOutcome {
		match self.try_push(data) {
			PushOutcome::Paused => match self.flush_all().await {
				Ok(()) => PushOutcome::Queued,
				Err(_) => PushOutcome::Closed,
			},
			other => other,
		}
	}

	/// 最终化时在**独立任务**里排空 pending（这里允许 await，不占 actor 主循环）。
	///
	/// 必须先把 pending 按序送进 writer，再发 `Finish`，否则会丢块或校验失败。
	pub(crate) async fn flush_all(&mut self) -> std::result::Result<(), String> {
		while let Some((offset, data)) = self.pending.pop_front() {
			self.pending_bytes -= data.len();
			let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
			let permit = self
				.budget
				.clone()
				.acquire_many_owned(len)
				.await
				.map_err(|_| "writer channel closed".to_string())?;
			self.tx
				.send(ReceiverTaskMsg::Chunk {
					offset,
					data,
					permit,
				})
				.await
				.map_err(|_| "writer channel closed".to_string())?;
		}
		self.paused = false;
		Ok(())
	}
}

/// 最终化任务回传给 actor 的完成事件（在 `tokio::select!` 分支里处理）。
pub(crate) struct ReceiverDone {
	pub(crate) transfer_id: String,
	pub(crate) item_id: String,
	pub(crate) file_id: Option<String>,
	pub(crate) expected_sha256: String,
	pub(crate) received_bytes: u64,
	pub(crate) total_bytes: u64,
	pub(crate) started_ts_ms: i64,
	/// `Err((code, message))` 直接映射到 TRANSFER_FAILED。
	pub(crate) result: std::result::Result<FinalizeOutcome, (String, String)>,
}

/// 在独立任务里驱动 writer 完成 flush / close / 校验 / commit / materialize。
///
/// 注意：这里的每一处 `.await` 都在 actor 主循环之外，因此慢磁盘只影响这条传输。
pub(crate) async fn finalize_receiver(
	mut inbox: ReceiverInbox,
	expected_sha256: String,
	verify_whole_file: bool,
) -> std::result::Result<FinalizeOutcome, (String, String)> {
	inbox
		.flush_all()
		.await
		.map_err(|e| ("WRITE_TASK_DEAD".to_string(), e))?;

	let (reply_tx, reply_rx) = oneshot::channel();
	inbox
		.tx
		.send(ReceiverTaskMsg::Finish {
			expected_sha256,
			verify_whole_file,
			reply_tx,
		})
		.await
		.map_err(|_| {
			(
				"WRITE_TASK_DEAD".to_string(),
				"Writer task crashed".to_string(),
			)
		})?;

	match reply_rx.await {
		Ok(Ok(outcome)) => Ok(outcome),
		Ok(Err(e)) => Err(("COMMIT_FAILED".to_string(), e.to_string())),
		Err(_) => Err((
			"COMMIT_TIMEOUT".to_string(),
			"Writer task dropped reply".to_string(),
		)),
	}
}
