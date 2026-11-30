// cb_core/src/proto/transfer.rs
//
// 数据面线格式（ADR-002 阶段 B1/B2）：一个传输拆成 N 个互不重叠、连续覆盖的
// 子区间，每个子区间一条独立的 bidi 数据流。每条数据流先写
// `[u32 LE header_len][postcard(TransferHeader)]`，随后直接写该区间的文件字节，
// 最后 FIN；控制面只发 [`super::ctrl::CtrlMsg::ContentBegin`] 的区间计划与
// `ContentEnd`。

use super::codec::{postcard_decode, postcard_encode};
use super::limits::{MAX_TRANSFER_HEADER_BYTES, TRANSFER_HEADER_LEN_BYTES};
use anyhow::Result;
use serde::{Deserialize, Serialize};

/// 一个传输子区间（ADR-002 阶段 B2）。
///
/// 同一次传输的所有 `TransferRange` 必须：
/// - 按 `offset` 严格升序；
/// - 两两不重叠（`offset >= 前一个 end`）；
/// - 连续无空洞，并一直覆盖到 `ContentBegin.total_bytes`；
/// - 数量不超过 `MAX_PAYLOAD_STREAMS_PER_TRANSFER`（6）。
///
/// 每个区间由一条独立 bidi 数据流承载，流头里的 `offset` / `length` 必须与
/// 计划中的某一条**完全一致**（接收端按 offset 精确匹配；不匹配按重叠/空洞/
/// 未声明区间拒绝）。
///
/// 注：`MAX_PAYLOAD_STREAMS_PER_TRANSFER` 目前仍定义在 `session/actor.rs`
/// （G1 拆分只做物理移动，未改 `session/**`）；后续应把它移入
/// [`super::limits`]，使线上常量真正单一出处。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferRange {
	pub offset: u64,
	pub length: u64,
}

impl TransferRange {
	/// 区间结束偏移（不含）。饱和加法：恶意超大 `offset+length` 不会溢出。
	pub fn end(&self) -> u64 {
		self.offset.saturating_add(self.length)
	}

	/// `[self.offset, self.end())` 与另一个区间是否重叠（零长度区间不重叠）。
	pub fn overlaps(&self, other: &TransferRange) -> bool {
		self.length > 0
			&& other.length > 0
			&& self.offset < other.end()
			&& other.offset < self.end()
	}
}

/// 每传输独立数据流的头（ADR-002 阶段 B1，B2 扩展为"每个子区间一条流"）。
///
/// 线格式（由发送端在数据流上写入）：
///
/// ```text
/// [u32 LE header_len][postcard(TransferHeader)][raw payload bytes ...]
/// ```
///
/// 头里携带的字段与控制面的 `ContentBegin` / `ContentGet` 一一对应，因此接收端
/// 即使先收到数据流（控制流与数据流是两条独立的 QUIC 流，交付顺序无法保证）
/// 也能据此完成路由与校验，不会丢信息：
///
/// - `req_id`：等于 `ContentGet.msg_id` / `ContentBegin.req_id`，即 transfer_id；
/// - `offset` / `length`：本子区间在**整个传输**中的起点与长度，必须与
///   `ContentBegin.ranges` 中某一条完全一致（B2）；
/// - `sha256`：与 `ContentBegin.sha256` 相同的**整文件** hash（不是本区间的
///   hash）。区间会乱序完成，因此接收端不逐区间比较整文件 hash，而是在所有区间
///   FIN + `ContentEnd` 之后按偏移顺序重读临时文件、重算整文件 hash 再 commit
///   （见 actor.rs 的 `Finish` 分支与 ADR-002 §4.2 的取舍说明）；
/// - `mime` / `item_id` / `file_id`：与 `ContentBegin` 相同，便于独立核对。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferHeader {
	pub req_id: String,
	pub item_id: String,
	pub file_id: Option<String>,
	/// 本数据流第一个字节在整个传输中的偏移。
	pub offset: u64,
	/// 本数据流头部之后跟随的负载字节数。
	pub length: u64,
	/// 整文件期望 SHA-256（与 `ContentBegin.sha256` 一致）。
	pub sha256: String,
	/// MIME（与 `ContentBegin.mime` 一致）。
	pub mime: String,
}

impl TransferHeader {
	/// 编码为 postcard 字节（不含长度前缀）。
	pub fn encode(&self) -> Result<Vec<u8>> {
		postcard_encode(self)
	}

	/// 从 postcard 字节（不含长度前缀）解码。
	pub fn decode(bytes: &[u8]) -> Result<Self> {
		postcard_decode(bytes)
	}
}

/// 构造数据流头部的完整线格式：`[u32 LE len][postcard]`。
pub fn encode_transfer_header_frame(header: &TransferHeader) -> Result<Vec<u8>> {
	let body = header.encode()?;
	if body.len() > MAX_TRANSFER_HEADER_BYTES {
		anyhow::bail!(
			"transfer header too large: {} > {}",
			body.len(),
			MAX_TRANSFER_HEADER_BYTES
		);
	}
	let mut frame = Vec::with_capacity(TRANSFER_HEADER_LEN_BYTES + body.len());
	frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
	frame.extend_from_slice(&body);
	Ok(frame)
}

/// 解析完整的数据流头部线格式（`[u32 LE len][postcard]`）。
///
/// `frame` 必须恰好包含一个头部（允许后面还有负载字节，但解析只消费头部）。
pub fn decode_transfer_header_frame(frame: &[u8]) -> Result<TransferHeader> {
	if frame.len() < TRANSFER_HEADER_LEN_BYTES {
		anyhow::bail!("transfer header frame too short: {}", frame.len());
	}
	let len = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
	if len == 0 || len > MAX_TRANSFER_HEADER_BYTES {
		anyhow::bail!("invalid transfer header length: {len}");
	}
	let end = TRANSFER_HEADER_LEN_BYTES + len;
	if frame.len() < end {
		anyhow::bail!(
			"transfer header frame truncated: need {end} bytes, got {}",
			frame.len()
		);
	}
	TransferHeader::decode(&frame[TRANSFER_HEADER_LEN_BYTES..end])
}
