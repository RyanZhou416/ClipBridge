// cb_core/src/session/transfer/plan.rs
//
// t20 阶段 A（纯移动 + 标识符改名，零语义变更）：区间规划、流级自适应与路由判定。
// 流级自适应统一以 `StreamAdapt*` 命名（§4.3.5），与连接级 `ConnBackoff` / `DialPolicy` 的
// “backoff” 彻底分开：本文件不出现连接退避语义。

use super::*;

/// 流级自适应（`StreamAdapt`）：控制器输入/结论的唯一决策入口。
///
/// 与连接级 `ConnBackoff`（`session/dial_policy.rs`）语义不同：本类型只决定
/// “一条传输开几条子流、何时上探/回退”，不参与拨号退避。
pub(crate) struct StreamAdapt;

impl StreamAdapt {
	/// **纯函数**：根据一个评估窗口的信号决定下一周期目标流数（ADR-002 §4.2）。
	///
	/// 规则（顺序即优先级）：
	/// 1. 剩余 ≤ 16 MiB → N=1（不探针）；
	/// 2. 丢包 > 1% 或 srtt > 2.5× 基线 → N = max(1, N-1)（退避，不置 ceiling）；
	/// 3. 有待判定探针且 gain > 8% → N+1（继续探；到上限则保持）；
	/// 4. 有待判定探针且 gain ≤ 8% → N-1（至少 1）并置 ceiling；
	/// 5. 无待判定探针且未 ceiling 且 N<6 → N+1（开始探针）；
	/// 6. 其余 → 保持。
	///
	/// `ceiling_reached` 是**粘性**的：一次探针失败后本传输不再上探，因此 LAN
	/// 回环上最多付出一次 300ms 的探针窗口，之后稳定在 N=1，不会来回振荡。
	pub(crate) fn decide(input: StreamAdaptInput) -> StreamAdaptDecision {
		let max_n = MAX_PAYLOAD_STREAMS_PER_TRANSFER as u8;
		let current = input.current_n.clamp(1, max_n);
		let hold = |next_n: u8, ceiling: bool, reason: StreamAdaptReason| StreamAdaptDecision {
			next_n,
			ceiling_reached: ceiling,
			reason,
		};

		if input.remaining_bytes <= PROBE_MIN_REMAINING_BYTES {
			return hold(1, input.ceiling_reached, StreamAdaptReason::SmallTransfer);
		}
		if input.loss_rate > STREAM_ADAPT_LOSS_REDUCE_RATE
			|| input.srtt_ratio > STREAM_ADAPT_SRTT_REDUCE_RATIO
		{
			// 如果这次退避发生在探针窗口（gain=Some），说明"加流"直接引发了丢包 /
			// RTT 膨胀：这比 goodput 更可靠，直接标记 ceiling，避免在劣化后反复探针
			// （滞回）。非探针窗口的偶发丢包只退避 + 冷却，冷却后仍可再探。
			return hold(
				current.saturating_sub(1).max(1),
				input.ceiling_reached || input.gain.is_some(),
				StreamAdaptReason::CongestionReduce,
			);
		}

		match input.gain {
			Some(gain) if gain > STREAM_ADAPT_GAIN_THRESHOLD => {
				if !input.ceiling_reached && current < max_n {
					hold(current + 1, false, StreamAdaptReason::ProbeAccepted)
				} else {
					hold(
						current,
						input.ceiling_reached,
						if input.ceiling_reached {
							StreamAdaptReason::Ceiling
						} else {
							StreamAdaptReason::Hold
						},
					)
				}
			}
			// 探针收益不足：回退并永久标记 ceiling（本传输不再上探）。
			Some(_) => hold(
				current.saturating_sub(1).max(1),
				true,
				StreamAdaptReason::ProbeRejected,
			),
			None if !input.ceiling_reached && current < max_n => {
				hold(current + 1, false, StreamAdaptReason::ProbeStarted)
			}
			None => hold(
				current,
				input.ceiling_reached,
				if input.ceiling_reached {
					StreamAdaptReason::Ceiling
				} else {
					StreamAdaptReason::Hold
				},
			),
		}
	}
}

// C1（ADR-002 §4.3）并发上限的语义边界：**全部是"每连接"上限，不是每 peer**。
//
// 每个 `SessionActor` 恰好绑定一条 QUIC 连接；C1 允许同一 peer 最多
// `CB_QUIC_DATA_ENDPOINTS` 条数据连接，因此一个 peer 的理论并发上限是
// `K × MAX_CONCURRENT_SENDERS` / `K × MAX_CONCURRENT_RECEIVERS`（默认 K=2 => 16）。
// 每传输 6 条子流、每会话 24 条子流同样按连接计。
//
// 为什么不做成"每 peer 汇总上限"：汇总需要跨会话共享一个信号量/计数器，而
// `ContentBegin`/`ContentGet` 的准入判定发生在各自的 actor 主循环里，跨会话锁
// 会把一个慢连接的问题扩散到控制面。当前做法的安全边界是"每 peer K 条连接、
// 每条连接受上述上限约束"；连接池的分配策略（net::data_link）会跳过已满
// `MAX_ACTIVE_TRANSFERS_PER_LINK = 8` 个在途传输的连接，避免把新传输压到饱和链路。
// 详见 `docs/adr/002-adaptive-large-file-transfer.md` 的 C1 落地说明。

/// 冷启动 RTT 分档阈值（ADR-002 §3.3 / §4.8）：低于该值视为 LAN。
///
/// LAN 上单流已接近回环上限（实测 195 MiB/s，4 流同连接 190），因此不需要
/// 6 条等长流：初始计划只额外切一个**小探针区间**（见
/// [`LAN_PROBE_SLICE_MAX_BYTES`]），够执行一次探针，又不会让回退后的多流
/// 长期占着半个文件。
pub(crate) const LAN_RTT_THRESHOLD: Duration = Duration::from_millis(20);

/// LAN 探针区间的上限 / 下限。
///
/// LAN 上控制器最多探针一次，探针流只承载文件尾部的一小段（默认 16 MiB 上限）。
/// 这样即使探针被接受、或回退时探针流还在飞，物理并发也只在很短的窗口内 >1，
/// 不会像"等长 2/3 段"那样让回退后的传输长期停留在多流。
pub(crate) const LAN_PROBE_SLICE_MAX_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) const LAN_PROBE_SLICE_MIN_BYTES: u64 = 2 * 1024 * 1024;

/// 允许上探多流的最小剩余字节数（ADR-002 §4.2 / §4.7）。
///
/// 剩余 ≤ 该值（含边界）时控制器强制 N=1：小传输不值得为探针付出一个评估
/// 窗口的固定成本，而 16 MiB 在 8 MiB 流窗口下也足以填满 2 个 BDP。
pub(crate) const PROBE_MIN_REMAINING_BYTES: u64 = 16 * 1024 * 1024;

/// 探针被接受所需的最小窗口 goodput 增益（8%，ADR-002 §4.2）。
pub(crate) const STREAM_ADAPT_GAIN_THRESHOLD: f64 = 0.08;

/// 触发流数回退的丢包率阈值（1%）。`lost_packets` / `sent_packets` 增量。
pub(crate) const STREAM_ADAPT_LOSS_REDUCE_RATE: f64 = 0.01;

/// 触发流数回退的 srtt 倍数阈值（相对传输开始时的平滑 RTT）。
pub(crate) const STREAM_ADAPT_SRTT_REDUCE_RATIO: f64 = 2.5;

/// 控制器评估周期下限 / 上限：`T = clamp(4 × srtt, 300ms, 2s)`。
pub(crate) const STREAM_ADAPT_MIN_INTERVAL: Duration = Duration::from_millis(300);

pub(crate) const STREAM_ADAPT_MAX_INTERVAL: Duration = Duration::from_secs(2);

/// 一个区间流失败后的最大重试次数（ADR-002 §3.8）。
///
/// 失败后先降低目标并发并冷却 2T，再以更低的 N 重试同一区间；超过次数则让
/// 整个传输失败（用非致命的 `ContentCancel` 通知对端）。
pub(crate) const MAX_RANGE_STREAM_RETRIES: u8 = 3;

/// 数据块发送超时的步进粒度：旧版 64 KiB 分块时代固定使用 500ms。
pub(crate) const CHUNK_SEND_TIMEOUT_STEP_MS: u64 = 500;

/// 每个 [`CHUNK_SEND_TIMEOUT_STEP_MS`] 预算覆盖的分块字节数（即旧分块大小 64 KiB）。
pub(crate) const CHUNK_SEND_TIMEOUT_STEP_BYTES: usize = 64 * 1024;

/// 数据块发送超时的硬上限（4s）。
///
/// 必须严格低于 [`HEARTBEAT_TIMEOUT`]（当前 6s）：chunk 发送发生在 actor 主循环里，
/// 一次卡住的发送会让心跳 tick 最多推迟这么久。4s 留出 2s 余量（至少 1s），
/// 保证不会把本端/对端的心跳判定拖到超时，从而把整条会话误判为死亡。
pub(crate) const CHUNK_SEND_TIMEOUT_CAP: Duration = Duration::from_secs(4);

/// 数据块发送超时：按分块大小缩放，保底 500ms、封顶 [`CHUNK_SEND_TIMEOUT_CAP`]。
///
/// 公式：`max(500ms, 500ms × ceil(chunk_len / 64 KiB))`，即"每 64 KiB（不足按
/// 64 KiB 计）给 500ms 预算，至少给 500ms"。含义：
/// - 64 KiB → 500ms，与旧版行为完全一致；
/// - 256 KiB（[`UPLOAD_CHUNK_BYTES`]）→ 2s，吞吐下限 = 256 KiB / 2s = 128 KiB/s，
///   与旧版 64 KiB / 500ms 的 128 KiB/s 下限相同，分块放大 4 倍不会再误杀慢速链路
///   （移动网络、弱 Wi-Fi、小窗口 WAN）；
/// - 超大分块（如协议允许的 10 MiB 单帧）→ 封顶 4s，仍低于心跳超时。
pub(crate) fn chunk_send_timeout(chunk_len: usize) -> Duration {
	let steps = chunk_len.div_ceil(CHUNK_SEND_TIMEOUT_STEP_BYTES).max(1);
	let millis = (steps as u64).saturating_mul(CHUNK_SEND_TIMEOUT_STEP_MS);
	Duration::from_millis(millis).min(CHUNK_SEND_TIMEOUT_CAP)
}

// ---------------------------------------------------------------------------
// B2 分片计划、流数控制器与接收端区间账本
//
// 全部是纯函数 / 纯数据结构，不需要 socket，因此可以在 actor.rs 的 test 模块
// 里直接覆盖：区间并集不变式、控制器决策（探针/回退/退避/ceiling/小文件），
// 以及接收端乱序完成、重复区间、ContentEnd 时缺段等账本行为。
// ---------------------------------------------------------------------------

/// 把 `[offset, offset+length)` 均分成 `count` 个连续、互不重叠的区间。
///
/// 不变式（单元测试断言）：
/// - `r[0].offset == offset`，`r[i].end() == r[i+1].offset`，最后一条
///   `end() == offset + length`（若 `length > 0`）——无空洞、无重叠、并集等于
///   请求区间；
/// - `count` 被夹到 `[1, MAX_PAYLOAD_STREAMS_PER_TRANSFER]`，且不超过字节数
///   （`length < count` 时每条折叠成 1 字节，保证 `length > 0`）；
/// - 区间长度差 ≤ 1（余数按顺序分给前 `length % count` 条），避免最后一段
///   特别大导致尾部单流化。
///
/// `length == 0` 返回空计划（空文件没有任何数据流）。
pub(crate) fn plan_ranges(offset: u64, length: u64, count: usize) -> Vec<TransferRange> {
	if length == 0 {
		return Vec::new();
	}
	let requested = (count as u64).clamp(1, MAX_PAYLOAD_STREAMS_PER_TRANSFER as u64);
	let count = requested.min(length) as usize;
	let base = length / count as u64;
	let remainder = length % count as u64;

	let mut ranges = Vec::with_capacity(count);
	let mut cursor = offset;
	for index in 0..count {
		let extra = u64::from((index as u64) < remainder);
		let range_len = base + extra;
		ranges.push(TransferRange {
			offset: cursor,
			length: range_len,
		});
		cursor = cursor.saturating_add(range_len);
	}
	ranges
}

/// 传输开始时的区间计划（冷启动值，ADR-002 §3.3 / §4.8）。
///
/// - 剩余 ≤ [`PROBE_MIN_REMAINING_BYTES`]：**单流**，控制器不会探针；
/// - 低 RTT（< 20 ms，LAN）：**2 段**——主区间 + 文件尾部的小探针区间。
///   单流已接近回环上限，多流通常无收益；小探针区间让"探一次、回退"的代价
///   只有十几 MiB，不会像等长 2/3 段那样在回退后仍长期多流；
/// - 否则（WAN）：按 [`MAX_PAYLOAD_STREAMS_PER_TRANSFER`] 个等长区间切好，
///   控制器从 N=1 起步逐步"多领"，每加一条流都有独立窗口。
///
/// 固定区间（而不是传输中动态切分）保证任意时刻的区间并集始终等于请求范围，
/// 不会出现空洞或重叠，也不需要额外的控制面 "缩短区间" 消息。
pub(crate) fn initial_range_plan(
	offset: u64,
	total_bytes: u64,
	srtt: Duration,
) -> Vec<TransferRange> {
	let remaining = total_bytes.saturating_sub(offset);
	if remaining <= PROBE_MIN_REMAINING_BYTES {
		return plan_ranges(offset, remaining, 1);
	}
	if srtt < LAN_RTT_THRESHOLD {
		let probe = (remaining / 8)
			.clamp(LAN_PROBE_SLICE_MIN_BYTES, LAN_PROBE_SLICE_MAX_BYTES)
			.min(remaining - 1)
			.max(1);
		let main = remaining - probe;
		return vec![
			TransferRange {
				offset,
				length: main,
			},
			TransferRange {
				offset: offset.saturating_add(main),
				length: probe,
			},
		];
	}
	plan_ranges(offset, remaining, MAX_PAYLOAD_STREAMS_PER_TRANSFER)
}

/// 校验对端在 `ContentBegin` 里声明的完整区间计划。
///
/// `total_bytes` 是整文件大小；计划必须从**偏移 0** 连续覆盖到 `total_bytes`。
///
/// F6：断点续传（`base_offset > 0`）当前**不支持**。公开 API 从不请求 resume；
/// 在引入“每区间 hash”之前，部分传输无法用 `ContentBegin.sha256` 校验整文件，
/// 旧实现会因此跳过校验直接 commit —— 对端只要知道目标 sha，就能用
/// “0 前缀 + 垃圾”抢先占住 blob，之后真实传输看到目标已存在便保留投毒内容。
/// 因此这里直接拒绝任何非 0 起点，用明确错误码
/// `TRANSFER_RANGE_UNSUPPORTED_OFFSET` 而非静默接受。
///
/// 返回 `Err((error_code, detail))`，调用方直接映射为 TRANSFER_FAILED。
pub(crate) fn validate_range_plan(
	ranges: &[TransferRange],
	total_bytes: u64,
) -> std::result::Result<(), (&'static str, String)> {
	if ranges.len() > MAX_PAYLOAD_STREAMS_PER_TRANSFER {
		return Err((
			"TRANSFER_RANGE_TOO_MANY",
			format!(
				"{} ranges declared, max {}",
				ranges.len(),
				MAX_PAYLOAD_STREAMS_PER_TRANSFER
			),
		));
	}
	let Some(first) = ranges.first() else {
		if total_bytes == 0 {
			return Ok(());
		}
		return Err((
			"TRANSFER_RANGE_EMPTY",
			format!("no ranges declared for {total_bytes}-byte transfer"),
		));
	};
	let base = first.offset;
	if base != 0 {
		return Err((
			"TRANSFER_RANGE_UNSUPPORTED_OFFSET",
			format!(
				"range plan starts at {base}; resume/partial transfers are unsupported until \
				 per-range hashes exist"
			),
		));
	}
	if base >= total_bytes {
		return Err((
			"TRANSFER_RANGE_UNEXPECTED",
			format!("range plan starts at {base}, total_bytes={total_bytes}"),
		));
	}
	let mut cursor = base;
	for (index, range) in ranges.iter().enumerate() {
		if range.length == 0 {
			return Err((
				"TRANSFER_RANGE_GAP",
				format!("range[{index}] at offset {} has zero length", range.offset),
			));
		}
		if range.offset < cursor {
			return Err((
				"TRANSFER_RANGE_OVERLAP",
				format!(
					"range[{index}] starts at {} but previous range ends at {cursor}",
					range.offset
				),
			));
		}
		if range.offset > cursor {
			return Err((
				"TRANSFER_RANGE_GAP",
				format!(
					"range[{index}] starts at {} but a gap exists (expected {cursor})",
					range.offset
				),
			));
		}
		cursor = cursor.saturating_add(range.length);
		if cursor > total_bytes {
			return Err((
				"TRANSFER_RANGE_OVERRUN",
				format!("range[{index}] ends at {cursor}, beyond total_bytes={total_bytes}"),
			));
		}
	}
	if cursor != total_bytes {
		return Err((
			"TRANSFER_RANGE_GAP",
			format!("range plan ends at {cursor}, expected total_bytes={total_bytes}"),
		));
	}
	Ok(())
}

/// 控制器输入（ADR-002 §4.2）。单位：`gain`/`loss_rate`/`srtt_ratio` 为比值，
/// `remaining_bytes` 为尚未发送的字节数。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StreamAdaptInput {
	/// 当前目标并发流数（1..=6）。
	pub(crate) current_n: u8,
	/// `Some(gain)` = 上一次决策刚多开一条流，本窗口要判定该探针的收益；
	/// `None` = 当前没有待判定的探针（稳定期）。
	pub(crate) gain: Option<f64>,
	/// 本窗口丢包率（`lost_packets` 增量 / `sent_packets` 增量）。
	pub(crate) loss_rate: f64,
	/// 本窗口 srtt / 传输起始基线 srtt。
	pub(crate) srtt_ratio: f64,
	/// 尚未发送的字节数。
	pub(crate) remaining_bytes: u64,
	/// 本传输是否已判定"加流没有收益"（ceiling）。true 后不再上探。
	pub(crate) ceiling_reached: bool,
}

/// 决策原因（仅用于日志与单测断言；wire format 不携带）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamAdaptReason {
	/// 剩余 ≤ 16 MiB：强制单流，不再探针。
	SmallTransfer,
	/// 丢包 > 1% 或 srtt > 2.5× 基线：回退一条流并冷却。
	CongestionReduce,
	/// 稳定期多开一条流（开始探针）。
	ProbeStarted,
	/// 上个窗口收益 > 8%：接受并继续上探。
	ProbeAccepted,
	/// 上个窗口收益 ≤ 8%：回退一条流并标记 ceiling。
	ProbeRejected,
	/// ceiling 已标记：保持当前 N。
	Ceiling,
	/// 没有可执行动作：保持当前 N。
	Hold,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StreamAdaptDecision {
	pub(crate) next_n: u8,
	pub(crate) ceiling_reached: bool,
	pub(crate) reason: StreamAdaptReason,
}

/// 控制器评估周期：`clamp(4 × srtt, 300ms, 2s)`（ADR-002 §4.2）。
pub(crate) fn stream_probe_interval(srtt: Duration) -> Duration {
	srtt.saturating_mul(4)
		.max(STREAM_ADAPT_MIN_INTERVAL)
		.min(STREAM_ADAPT_MAX_INTERVAL)
}

/// 单个计划区间的运行状态（接收端账本）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RangeSlotState {
	/// `ContentBegin` 已登记，尚未收到该区间的数据流头。
	Awaiting,
	/// 数据流已接入，接收任务在跑。
	Attached,
	/// 数据流已 FIN 且字节数正确。
	Finished,
	/// 数据流失败（可重试）：保留槽位，等发送端以更低 N 重开同一区间。
	Failed,
}

/// 计划区间 + 运行状态。`offset`/`length` 来自发送端 `ContentBegin.ranges`；
/// 数据流头必须与其中一条**完全一致**才能接入。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RangeSlot {
	pub(crate) offset: u64,
	pub(crate) length: u64,
	pub(crate) state: RangeSlotState,
}

impl RangeSlot {
	pub(crate) fn end(&self) -> u64 {
		self.offset.saturating_add(self.length)
	}
}

/// 一次入站传输的区间账本（actor 状态里的纯数据部分，便于 socket-free 测试）。
///
/// 不变式由 [`validate_range_plan`] 在登记时保证：slots 按 offset 升序、首尾
/// 相接、并集恰好是 `[base_offset, total_bytes)`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReceiverRanges {
	pub(crate) slots: Vec<RangeSlot>,
	pub(crate) base_offset: u64,
	pub(crate) total_bytes: u64,
}

impl ReceiverRanges {
	pub(crate) fn from_plan(plan: &[TransferRange], total_bytes: u64) -> Self {
		let base_offset = plan.first().map_or(0, |range| range.offset);
		Self {
			slots: plan
				.iter()
				.map(|range| RangeSlot {
					offset: range.offset,
					length: range.length,
					state: RangeSlotState::Awaiting,
				})
				.collect(),
			base_offset,
			total_bytes,
		}
	}

	pub(crate) fn planned_bytes(&self) -> u64 {
		self.slots.iter().map(|slot| slot.length).sum()
	}

	/// 本次传输是否覆盖整个文件（起点 0 且区间并集等于 total_bytes）。
	///
	/// 只有完整传输才能在 finalize 时重算整文件 hash；断点续传（非 0 起点）
	/// 只覆盖文件的一部分，无法用 `ContentBegin.sha256` 校验。
	pub(crate) fn is_whole_file(&self) -> bool {
		self.base_offset == 0 && self.planned_bytes() == self.total_bytes
	}

	/// 空计划（空文件）视为"所有区间已完成"。
	pub(crate) fn all_finished(&self) -> bool {
		self.slots
			.iter()
			.all(|slot| slot.state == RangeSlotState::Finished)
	}

	pub(crate) fn find_exact(&self, offset: u64, length: u64) -> Option<usize> {
		self.slots
			.iter()
			.position(|slot| slot.offset == offset && slot.length == length)
	}

	pub(crate) fn slot_at_offset(&self, offset: u64) -> Option<usize> {
		self.slots.iter().position(|slot| slot.offset == offset)
	}

	pub(crate) fn overlaps_any(&self, offset: u64, length: u64) -> bool {
		let candidate = TransferRange { offset, length };
		self.slots.iter().any(|slot| {
			slot.length > 0
				&& candidate.length > 0
				&& slot.offset < candidate.end()
				&& candidate.offset < slot.end()
		})
	}

	pub(crate) fn set_state(&mut self, index: usize, state: RangeSlotState) {
		if let Some(slot) = self.slots.get_mut(index) {
			slot.state = state;
		}
	}
}

/// 数据流头相对区间计划的路由结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RangeRoute {
	/// 计划内、尚未接入：正常运行。
	Attach(usize),
	/// 计划内但之前失败：允许重试（同一 offset/length，从区间起点重写）。
	Retry(usize),
	/// 该区间已接入/已完成：调用方按槽位状态决定「作废旧流接管」或丢弃。
	Duplicate(usize),
	/// 与某个计划区间重叠但不是完整匹配：重叠/错位。
	Overlap,
	/// offset 匹配但 length 不符（例如"区间比声明的长"）。
	LengthMismatch,
	/// 既不在计划内也不与任何区间重叠：未声明区间。
	Unexpected,
}

pub(crate) fn route_range_header(ranges: &ReceiverRanges, offset: u64, length: u64) -> RangeRoute {
	if let Some(index) = ranges.find_exact(offset, length) {
		return match ranges.slots[index].state {
			RangeSlotState::Awaiting => RangeRoute::Attach(index),
			RangeSlotState::Failed => RangeRoute::Retry(index),
			RangeSlotState::Attached | RangeSlotState::Finished => RangeRoute::Duplicate(index),
		};
	}
	if ranges.slot_at_offset(offset).is_some() {
		return RangeRoute::LengthMismatch;
	}
	if ranges.overlaps_any(offset, length) {
		return RangeRoute::Overlap;
	}
	RangeRoute::Unexpected
}

/// `ContentEnd` 的决策：只有**全部计划区间都已完成**才允许 finalize。
///
/// 计划区间还没全 FIN → `WaitForPayload`，由 sweep 在
/// [`CONTENT_END_WITHOUT_PAYLOAD_GRACE_MS`] 之后判 `TRANSFER_RANGE_MISSING`；
/// 绝不提前 commit 一个缺段的临时文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContentEndRoute {
	FinalizeNow,
	WaitForPayload,
	Ignore,
}

pub(crate) fn content_end_route(
	all_ranges_finished: bool,
	end_already_received: bool,
) -> ContentEndRoute {
	if end_already_received {
		return ContentEndRoute::Ignore;
	}
	if all_ranges_finished {
		ContentEndRoute::FinalizeNow
	} else {
		ContentEndRoute::WaitForPayload
	}
}

/// 收到的数据流头对应的接收端实体状态（仅用于决定"暂存 / 接入 / 拒绝"）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PayloadRoute {
	/// 尚未收到 `ContentBegin`：暂存，等待注册（有 `PAYLOAD_REGISTRATION_GRACE_MS` 上限）。
	AwaitRegistration,
	/// 已有 `Receiving` 的 receiver：交给区间路由判定。
	ReceiverReady,
	/// 同一 req_id 已进入最终化：拒绝。
	Duplicate,
	/// 该 req_id 刚被取消：立即拒绝，绝不重新接入。
	Cancelled,
}

pub(crate) fn route_payload_stream(
	receiver_exists: bool,
	commit_in_progress: bool,
	cancelled: bool,
) -> PayloadRoute {
	if cancelled {
		return PayloadRoute::Cancelled;
	}
	if commit_in_progress {
		return PayloadRoute::Duplicate;
	}
	if receiver_exists {
		PayloadRoute::ReceiverReady
	} else {
		PayloadRoute::AwaitRegistration
	}
}
