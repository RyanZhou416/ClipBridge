// cb_core/src/session/transfer/recv.rs
//
// t20 阶段 A（纯移动，零语义变更）：入站传输执行体 —— `ContentBegin` 准入、payload 流接收、
// 区间校验、完整性闸门与 finalize。所有结束路径的收尾仍由 `registry::TransferRegistry::finish_transfer`
// 统一处理（阶段 B 接线）。
//
// t52 阶段 1（纯移动，零语义变更）：按阶段细分为 `recv/` 子模块，本文件只留共享常量/类型
// 与子模块再导出：
//   - `recv/admit.rs`     ContentBegin 准入事实、完整性闸门、缓存标记、越界判定；
//   - `recv/inbox.rs`     writer 投递队列（ReceiverInbox）与最终化任务；
//   - `recv/stream.rs`    数据流头部读写、accept loop、区间接收任务；
//   - `recv/begin.rs`     handle_content_begin（准入 + 启动 writer + 接线）；
//   - `recv/attach.rs`    头部校验、区间接入、数据流路由与区间事件；
//   - `recv/finalize.rs`  ContentEnd → 最终化 → 完成事件；
//   - `recv/lifecycle.rs` 取消/失败收尾、空闲回收与错误码映射。

use super::*;

mod admit;
mod attach;
mod begin;
mod finalize;
mod inbox;
mod lifecycle;
mod stream;

// `begin` / `attach` / `finalize` / `lifecycle` 里绝大多数项是 `impl SessionActor`
// 的方法，靠 inherent impl 解析，不需要再导出；这里只再导出两类东西：
// ① `admit` / `inbox` / `stream` 的共享类型与纯函数（生产代码也用）；
// ② T1 的最终化降级判定（`finalize.rs`）与 T4 的区间接管动作（`attach.rs`）——
//    它们只被各自的模块与 `cfg(test)` 的回归用例使用，因此按测试面导出，
//    避免 `cargo clippy --all-targets -D warnings` 在 lib target 上判为未使用。
pub(crate) use admit::*;
pub(crate) use inbox::*;
pub(crate) use stream::*;

#[cfg(test)]
pub(crate) use attach::{range_stream_action, RangeStreamAction};
#[cfg(test)]
pub(crate) use finalize::{finalize_mark_decision, FinalizeMarkDecision};

/// 单个会话允许同时存在的入站传输数量。
///
/// 每个 receiver 都会占用一个 writer channel、一个 writer Task、一个 tmp 文件 fd
/// 和最多 [`MAX_INFLIGHT_BYTES_PER_RECEIVER`] + [`MAX_PENDING_BYTES_PER_RECEIVER`]
/// 字节的内存，对端可以无限发 `ContentBegin`，因此必须设硬上限（超出的 Begin 直接用
/// `ContentCancel` 拒绝，不分配任何资源）。
pub(crate) const MAX_CONCURRENT_RECEIVERS: usize = 8;

/// 单个入站传输允许同时"在途"（writer channel 中排队 + writer 正在写）的字节数。
///
/// 只限制 channel 槽位数量是不够的：32 个槽位若每槽都是 256 KiB 的分块，单个
/// receiver 就能占 8 MiB。这里用字节信号量计量在途字节，上限 12 MiB：
/// 足以容忍一次完整的 32 槽突发，又不会让慢 writer 把内存撑爆。
/// 8 个 receiver 最坏约 96 MiB 在途。
///
/// 注：B1 起每个传输独占一条数据流，背压由 QUIC 流控 + 本信号量共同承担；
/// 接收任务用 [`ReceiverInbox::push_or_wait`] 等待许可，因此不会丢帧。
pub(crate) const MAX_INFLIGHT_BYTES_PER_RECEIVER: usize = 12 * 1024 * 1024;

/// writer 背压时，接收任务允许暂存的字节数上限。
///
/// B1 起数据流是独立流：接收任务在 writer channel / 在途预算满时可以先等
/// （[`ReceiverInbox::push_or_wait`]），因此正常路径不会产生 pending。这个上限
/// 保留下来作为防御：`try_push` 的同步路径（以及测试）仍把积压限制在
/// 4 MiB = 16 × [`UPLOAD_CHUNK_BYTES`]，超过即判定 writer 完全跟不上并让该传输
/// 失败（`TRANSFER_BACKPRESSURE`），而不是无限增长内存。
///
/// 内存边界（每个 receiver，正常对端）：在途 32 槽 × 256 KiB = 8 MiB（先于
/// 12 MiB 预算触顶）+ 暂存 4 MiB + 当前正在处理的一块 256 KiB ≈ 12.25 MiB；
/// 8 个 receiver ≈ 98 MiB。
pub(crate) const MAX_PENDING_BYTES_PER_RECEIVER: usize = 4 * 1024 * 1024;

/// 接收方空闲超时：超过该时长没有收到任何数据块就取消传输并清理 tmp 文件。
///
/// 对端可以打开传输后保持心跳但不发数据；若不清理，tmp 文件与 fd 会一直泄漏。
/// B1 起也覆盖"数据流已 FIN 但 ContentEnd 一直不来"的情况：FIN 会刷新活动时间，
/// 随后 30s 无事件同样回收。
pub(crate) const RECEIVER_IDLE_TIMEOUT_MS: i64 = 30_000;

/// 数据流头部读取超时：数据流建立后对端必须立刻写头部，否则回收该流。
///
/// 没有这个超时，恶意/卡死的对端可以打开一条 bidi 流后只保持连接，让我们永久
/// 挂着一个读取任务与流句柄。
pub(crate) const PAYLOAD_HEADER_TIMEOUT: Duration = Duration::from_secs(10);

/// 数据流可能早于 `ContentBegin` 到达（控制流与数据流是两条独立 QUIC 流）。
/// 在等待注册的最长时间；超时后视为未知 req_id 并丢弃该数据流。
pub(crate) const PAYLOAD_REGISTRATION_GRACE_MS: i64 = 2_000;

/// `ContentEnd` 已到、但数据流头还没被路由到 receiver 时允许等待的时间。
///
/// 发送端的顺序是"数据流 FIN 之后才发 ContentEnd"，正常情况下 FIN 先到；若
/// `ContentEnd` 先到，说明数据流仍在路上。超过该宽限仍没有数据流即视为
/// 协议错误（`PAYLOAD_STREAM_MISSING`），绝不静默 finalize 一个空文件。
pub(crate) const CONTENT_END_WITHOUT_PAYLOAD_GRACE_MS: i64 = 2_000;

/// 同时等待 `ContentBegin` 注册的数据流上限（每个都持有一个读取任务/流句柄）。
pub(crate) const MAX_PENDING_PAYLOAD_STREAMS: usize = 16;

/// 同时读取头部的数据流上限：头部读取在独立任务里做，避免慢对端阻塞 actor。
pub(crate) const MAX_PAYLOAD_HEADER_READERS: usize = 16;

/// 已取消的 req_id 记忆时长：取消与数据流到达可能交叉，记住一小段时间可以把
/// 迟到的数据流直接判为"已取消"而不是误当成未知传输。
pub(crate) const CANCELLED_PAYLOAD_TTL_MS: i64 = 5_000;

/// 已取消 req_id 的记忆条数上限（防御对端刷任意 req_id 的 `ContentCancel`）。
pub(crate) const MAX_CANCELLED_PAYLOADS: usize = 128;

/// `ContentEnd` 之后 flush / close / 校验 / commit / materialize 的总超时。
///
/// 2 GiB 的最终化本来就可能耗时；但磁盘卡死时不能让它永远占着 writer Task 与 tmp 文件，
/// 超时后该传输以 COMMIT_TIMEOUT 失败并 abort writer Task。
pub(crate) const CONTENT_END_TIMEOUT: Duration = Duration::from_secs(30);

/// `Committing` 占位符的兜底回收时间（最终化任务自身已有 30s 超时，这里只防任务异常消失）。
pub(crate) const FINALIZE_PLACEHOLDER_GRACE_MS: i64 = 35_000;

/// 并发 receiver 上限判定：第 9 个（已存在 8 个时）必须被拒绝。
pub(crate) fn receiver_slot_available(current_receivers: usize) -> bool {
	current_receivers < MAX_CONCURRENT_RECEIVERS
}

/// 接收空闲超时判定。
pub(crate) fn receiver_idle_expired(now: i64, last_activity_ms: i64) -> bool {
	now - last_activity_ms > RECEIVER_IDLE_TIMEOUT_MS
}

/// 入站数据流的实时统计（actor 与接收任务共享）。
///
/// actor 不再亲自读数据，因此空闲超时/进度/最终日志所需的"已收字节数、最后活跃
/// 时间"由接收任务通过原子变量回写。
pub(crate) struct PayloadStats {
	pub(crate) received_bytes: AtomicU64,
	pub(crate) last_activity_ms: AtomicI64,
}

impl PayloadStats {
	pub(crate) fn new(now: i64) -> Arc<Self> {
		Arc::new(Self {
			received_bytes: AtomicU64::new(0),
			last_activity_ms: AtomicI64::new(now),
		})
	}

	pub(crate) fn received_bytes(&self) -> u64 {
		self.received_bytes.load(Ordering::Relaxed)
	}

	pub(crate) fn last_activity_ms(&self) -> i64 {
		self.last_activity_ms.load(Ordering::Relaxed)
	}

	pub(crate) fn record_chunk(&self, bytes: u64, now: i64) {
		self.received_bytes.fetch_add(bytes, Ordering::Relaxed);
		self.last_activity_ms.store(now, Ordering::Relaxed);
	}

	/// 一条区间流失败/重试时，把它已经计入总数但会被重写覆盖的字节扣回。
	///
	/// 只影响进度事件与空闲超时的"已收字节"，不影响文件内容：重试的数据流
	/// 会从同一 offset 重新写一遍。
	pub(crate) fn discard_bytes(&self, bytes: u64) {
		let _ = self
			.received_bytes
			.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
				Some(current.saturating_sub(bytes))
			});
	}

	pub(crate) fn touch(&self, now: i64) {
		self.last_activity_ms.store(now, Ordering::Relaxed);
	}
}

/// 已读到头部、但还没来得及路由（`ContentBegin` 尚未到达）的数据流。
///
/// B2 起同一传输可能有多条数据流先于控制面的 `ContentBegin` 到达，因此
/// `pending_payloads` 的值是 `Vec<PendingPayload>`，而不是单条。
pub(crate) struct PendingPayload {
	pub(crate) header: TransferHeader,
	pub(crate) recv: RecvStream,
	pub(crate) send: SendStream,
	pub(crate) opened_at_ms: i64,
}

/// 头部读取任务 → actor：一条已完成头部的数据流。
pub(crate) struct PayloadOpened {
	pub(crate) header: TransferHeader,
	pub(crate) recv: RecvStream,
	pub(crate) send: SendStream,
}

/// 接收任务 → actor 的完成/失败事件（B2：按区间上报）。
pub(crate) enum PayloadEvent {
	/// 一个区间干净读到 FIN，且本区间收到的字节数 == 计划长度。
	RangeFinished {
		req_id: String,
		offset: u64,
		received: u64,
		/// 本事件来自哪一次"接入代次"（[`RangeAttempt::epoch`]，T4）。
		///
		/// 同一区间允许"旧流作废 → 新流接管"：旧流的迟到事件必须靠代次识别并丢弃，
		/// 否则会被误记到新流上（把还在写的区间提前标成 Finished/Failed）。
		epoch: u64,
	},
	/// 一个区间失败。`retryable=true` 时只标记该区间失败（保留 receiver，
	/// 等发送端降低 N 后重开同一区间）；`false` 时整个传输失败。
	RangeFailed {
		req_id: String,
		offset: u64,
		code: String,
		detail: String,
		retryable: bool,
		/// 同上：被接管（作废）的旧流事件一律按代次丢弃。
		epoch: u64,
	},
}

/// 一个已接入区间数据流的 abort 句柄 + 代次（T4）。
///
/// 代次在**每条新流接管**时递增，用于区分"旧流的迟到事件"与"当前流的结果"：
/// `abort()` 只能终止任务，无法撤回已经排进 `payload_event_tx` 的事件。
pub(crate) struct RangeAttempt {
	pub(crate) epoch: u64,
	pub(crate) handle: tokio::task::AbortHandle,
}

/// 入站传输登记的唯一门禁（T2）：**只有**注册表 `register` 成功才允许把 receiver
/// 放进 `receivers`。
///
/// 历史缺陷：调用方 `let _ = transfer_register(...)` 忽略失败后仍然 `insert`。
/// 同一个 `transfer_id` 可能与**另一方向**（本端同时在发送）的传输碰撞：注册表
/// 已有槽位时 `register` 返回 `false`，而那边正在读文件；收口 `finish_transfer`
/// 只按 id 查找，于是本次传输失败/取消时会把对方的 permit、tmp 与
/// `content_cache.present` 一起收掉（删掉对方在收的 tmp = 数据丢失）。
///
/// 这里把"登记 + 插入"合成一个不可分割的门禁：登记失败时 `receivers` 保持原样，
/// 把 receiver 原样退回，由调用方 abort writer / 回一条非致命取消。
pub(crate) fn register_inbound_transfer(
	registry: &mut TransferRegistry,
	receivers: &mut HashMap<String, ReceiverState>,
	req_id: &str,
	tmp_paths: Vec<PathBuf>,
	receiver: ReceiverState,
) -> std::result::Result<(), Box<ReceiverState>> {
	if registry.register(req_id, None, tmp_paths, None) {
		receivers.insert(req_id.to_string(), receiver);
		Ok(())
	} else {
		// `ReceiverState` 很大：只有拒绝路径需要把它交还调用方做清理，装箱避免
		// 让 `Result` 的 Err 变体把整个枚举尺寸撑大（clippy::result_large_err）。
		Err(Box::new(receiver))
	}
}

/// 定义接收状态
#[allow(dead_code)]
pub(crate) enum ReceiverState {
	Receiving {
		transfer_id: String,
		item_id: String,
		file_id: Option<String>, // 如果是 FileList 中的子文件
		expected_sha256: String,
		mime: String,
		/// writer Task 的入口。B1 起数据由独立接收任务读出来后推进这里，
		/// 最终化时 actor 再用它的 clone 构造 [`ReceiverInbox`] 发 `Finish`。
		tx: mpsc::Sender<ReceiverTaskMsg>,
		/// writer 每写完一块就归还的字节许可（见 [`MAX_INFLIGHT_BYTES_PER_RECEIVER`]）。
		budget: Arc<Semaphore>,
		/// 数据流实时统计（接收任务回写，actor 读取）。
		stats: Arc<PayloadStats>,
		/// writer Task 的 abort 句柄：超时/取消/越界时直接终止并触发 tmp 清理。
		handle: tokio::task::AbortHandle,
		/// 本传输的区间账本（计划来自 `ContentBegin.ranges`，按 offset 精确匹配
		/// 数据流头，跟踪每条区间的 FIN / 失败状态）。
		ranges: ReceiverRanges,
		/// 每个已接入区间的接收任务 abort 句柄（key = 区间 offset）。
		/// 取消/失败时必须 abort 全部区间，不能只停一条。
		range_handles: HashMap<u64, RangeAttempt>,
		/// 下一个可用的区间接入代次（T4：同一区间每次接管都单调递增）。
		next_range_epoch: u64,
		/// 是否已收到 `ContentEnd`（控制面）。
		end_received: bool,
		/// `ContentEnd` 已到但还有区间未 FIN 时的时间戳；用于
		/// `CONTENT_END_WITHOUT_PAYLOAD_GRACE_MS` 宽限后判 `TRANSFER_RANGE_MISSING`。
		end_wait_started_ms: i64,
		total_bytes: u64,
		/// 本次传输适用的硬上限（来自 size_limits，按 item 类型选定）
		hard_cap_bytes: u64,
		/// 传输开始时间（用于结束时只写一条汇总日志，含耗时）
		started_ts_ms: i64,
	},
	// 已触发 Finish，等待落地结果（避免重复 Finish / 重复 End）
	//
	// 该占位符在最终化完成前一直占用 req_id：否则新到的同 req_id ContentBegin
	// 会与仍在 commit 的旧传输竞争同一个 tmp 文件。
	Committing {
		transfer_id: String,
		item_id: String,
		file_id: Option<String>,
		expected_sha256: String,
		mime: String,
		total_bytes: u64,
		started_ts_ms: i64,
		/// 最终化任务开始时间（兜底回收占位符用）
		finalize_started_ms: i64,
	},

	Done {
		transfer_id: String,
		item_id: String,
		file_id: Option<String>,
		sha256: String,
		mime: String,
		total_bytes: u64,
		local_path: Option<String>,
		done_ts_ms: i64,
	},

	Failed {
		transfer_id: String,
		code: String,
		message: String,
		ts_ms: i64,
	},

	Cancelled {
		transfer_id: String,
		reason: String,
		ts_ms: i64,
	},
}
