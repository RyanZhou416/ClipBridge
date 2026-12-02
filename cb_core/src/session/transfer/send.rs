// cb_core/src/session/transfer/send.rs
//
// t20 阶段 A（纯移动，零语义变更）：出站传输执行体 —— `ContentGet` 准入、区间发送、
// 发送侧取消。结束路径同样汇入 `registry::TransferRegistry::finish_transfer`（阶段 B 接线）。
//
// t52 阶段 3（纯移动，零语义变更）：按阶段细分为 `send/` 子模块，本文件只留共享常量/类型与
// 子模块再导出：
//   - `send/range.rs`  单区间发送与失败字节回滚；
//   - `send/job.rs`    PayloadPlanJob + drive_payload_plan（流级自适应）；
//   - `send/actor.rs`  ContentGet / start_pull_request / handle_local_cancel。

use super::*;

mod actor;
mod job;
mod range;

// `send/actor.rs` 只包含 `impl SessionActor` 的方法（靠 inherent impl 解析），不再导出具名项。
pub(crate) use job::*;
pub(crate) use range::*;

/// 单个会话允许同时存在的出站传输数量（与入站 `MAX_CONCURRENT_RECEIVERS` 对称）。
///
/// 每个 `ContentGet` 都会 spawn 一个读文件任务；若不对认证对端设上限，
/// 一个对端就能开出无限上传、耗尽 fd / 内存 / CPU。
pub(crate) const MAX_CONCURRENT_SENDERS: usize = 8;

/// 单个传输最多拆成多少条并行数据流（ADR-002 §4.2 的硬上限 N ≤ 6）。
///
/// 与 [`MAX_CONCURRENT_SENDERS`] 是**两个维度**：前者限制"同时有多少个传输"，
/// 这里限制"一个传输最多开多少条数据流"。接收端在 `ContentBegin` 里用同一个
/// 上限校验区间计划，两端不可能对"最多几条流"产生分歧。
pub(crate) const MAX_PAYLOAD_STREAMS_PER_TRANSFER: usize = 6;

/// 每个会话同时活跃的**出站**数据流上限（独立于 [`MAX_CONCURRENT_SENDERS`]）。
///
/// 8 个并发 sender × 每传输最多 6 条 = 48 条，若不设会话级闸门，多个 WAN
/// 传输同时上探会瞬间打开几十条 QUIC 流（每条都有流控窗口与接收任务）。
/// 24 = 4 个传输同时用满 6 条，足够覆盖正常并发，又给慢速/异常 sender 留出
/// 明确的背压点：拿不到许可的区间任务会等待，而不是无限开流。
pub(crate) const MAX_PAYLOAD_STREAMS_PER_SESSION: usize = 24;

/// 出站内容解析：决定 `ContentGet` 实际读取的路径。
///
/// `files_json` 里的 `local_path` 只对**本机拥有的 item** 可信。远端 item 的
/// `local_path` 在 `Store::insert_remote_item` 入库时已被剥离，但旧库/未来路径
/// 仍可能残留；这里再加一道 owner 校验，非本机 item 一律只走 CAS，避免把
/// 本机任意文件流给对端。
pub(crate) fn resolve_outbound_content_path(
	owner_device_id: Option<&str>,
	local_device_id: &str,
	target_sha: &str,
	local_path: Option<&str>,
	cas: &crate::cas::Cas,
) -> Result<Option<(PathBuf, String)>> {
	let mut final_path = None;

	// 优先级 1: 本地原始文件（仅当 item 属于本机）。
	if owner_device_id == Some(local_device_id) {
		if let Some(lp_str) = local_path {
			let p = PathBuf::from(lp_str);
			if p.exists() {
				final_path = Some((p, target_sha.to_string()));
			}
		}
	}

	// 优先级 2: CAS Blob（远端 item 的唯一合法来源）。
	if final_path.is_none() && !target_sha.is_empty() {
		let blob_path = cas.blob_path(target_sha)?;
		if blob_path.exists() {
			final_path = Some((blob_path, target_sha.to_string()));
		}
	}

	Ok(final_path)
}

/// 并发 sender 上限判定：第 9 个出站传输必须被拒绝（与入站对称）。
pub(crate) fn sender_slot_available(current_senders: usize) -> bool {
	current_senders < MAX_CONCURRENT_SENDERS
}

/// 出站并发闸门：满员时返回要回给对端的非致命拒绝消息，未满时返回 `None`。
///
/// **不会修改 `senders`**：调用方只有在拿到 `None` 且完成后续检查后才插入新条目，
/// 拒绝路径绝不能凭空留下一个 `SenderState`。用 `ContentDenied` 而不是 `Error`：
/// 对端把任何 `Error` 都当作致命错误并断开会话，一次并发拒绝不应引发断连。
pub(crate) fn sender_admission(
	senders: &HashMap<String, SenderState>,
	transfer_id: &str,
) -> Option<CtrlMsg> {
	if sender_slot_available(senders.len()) {
		return None;
	}
	Some(CtrlMsg::ContentDenied {
		req_id: transfer_id.to_string(),
		code: "TOO_MANY_TRANSFERS".into(),
		message: Some(format!(
			"rejecting ContentGet: {MAX_CONCURRENT_SENDERS} concurrent outbound transfers already active"
		)),
	})
}

/// 一条 `ContentGet` 的处理结论（T2 / T3 的唯一判据）。
#[derive(Debug)]
pub(crate) enum ContentGetAdmission {
	/// 允许开始出站传输。
	Accept,
	/// 同一 `transfer_id` 的 `ContentGet` 已在处理：忽略（不 spawn、不覆盖）。
	Duplicate,
	/// 拒绝本次出站传输：`CtrlMsg::ContentDenied` 交给调用方回给对端（非致命）。
	///
	/// 装箱避免 `CtrlMsg` 把枚举尺寸撑大（只有拒绝路径才构造它）。
	Deny(Box<CtrlMsg>),
}

/// 出站 `ContentGet` 的准入判定（纯函数，T2/T3 的回归点）。
///
/// **顺序即优先级**：
/// 1. 同一 id 已在 `senders` → `Duplicate`。旧实现没有这个守卫：第二个
///    `ContentGet` 会覆盖 `senders` 里的 `SenderState`（旧任务的 abort 句柄就此
///    丢失、再也无法取消）并再 spawn 一个读文件任务。
/// 2. 注册表里已有同 id（另一方向的传输）→ `Deny(TRANSFER_ID_CONFLICT)`。旧实现
///    `let _ = transfer_register(..)` 忽略失败仍然 insert：之后 `finish_transfer`
///    只按 id 收口，会把对方正在读/收的 tmp、permit 与 `content_cache.present`
///    一起收掉（接收侧 = 删掉对端正在写的 tmp）。
/// 3. 出站并发已满 → `Deny(TOO_MANY_TRANSFERS)`（该判定从不修改 `senders`）。
/// 4. 否则 `Accept`。
///
/// 注意第 1 条必须排在第 2 条之前：本端自己的出站在注册表里当然有槽位，
/// 把"重复的 ContentGet"判成冲突会回一条无意义的拒绝。
pub(crate) fn content_get_admission(
	senders: &HashMap<String, SenderState>,
	registry_has_id: bool,
	transfer_id: &str,
) -> ContentGetAdmission {
	if senders.contains_key(transfer_id) {
		return ContentGetAdmission::Duplicate;
	}
	if registry_has_id {
		return ContentGetAdmission::Deny(Box::new(CtrlMsg::ContentDenied {
			req_id: transfer_id.to_string(),
			code: "TRANSFER_ID_CONFLICT".into(),
			message: Some(format!(
				"transfer_id {transfer_id} is already in use by a transfer in the other direction"
			)),
		}));
	}
	match sender_admission(senders, transfer_id) {
		Some(denial) => ContentGetAdmission::Deny(Box::new(denial)),
		None => ContentGetAdmission::Accept,
	}
}

/// 定义发送任务的消息。
///
/// B1 起发送任务自己持有数据流（读文件 → 写头 → 写字节 → FIN），不再把分块
/// 交回 actor 主循环，因此 `Chunk` 变体被删除；actor 只负责收尾控制消息
/// （`Done` → `ContentEnd`，`Error` → 取消通知）与汇总日志。
pub(crate) enum UploadMsg {
	Done {
		transfer_id: String,
		bytes: u64,
	},
	Error {
		transfer_id: String,
		bytes: u64,
		err: String,
	},
}

/// 发送中的传输：AbortHandle + 汇总统计。
///
/// 统计只用于传输结束时写**一条**汇总日志。逐块日志已移除：
/// 1GB 传输按 256 KiB 分块会写约 4 千条 SQLite 行，且都在 actor 主循环里同步插入。
pub(crate) struct SenderState {
	pub(crate) handle: tokio::task::AbortHandle,
	pub(crate) bytes_sent: u64,
	pub(crate) started_ts_ms: i64,
}

/// 发送端一个区间的失败分类。
///
/// 只有**网络**错误才值得降 N 后重试同一区间（接收端会保留 Failed 槽位并
/// 覆盖重写）；本地文件读/seek 错误通常是永久性的，直接让传输失败。
pub(crate) enum RangeSendError {
	Network { bytes: u64, message: String },
	Local { bytes: u64, message: String },
}

impl RangeSendError {
	pub(crate) fn bytes(&self) -> u64 {
		match self {
			Self::Network { bytes, .. } | Self::Local { bytes, .. } => *bytes,
		}
	}

	pub(crate) fn message(&self) -> &str {
		match self {
			Self::Network { message, .. } | Self::Local { message, .. } => message,
		}
	}

	pub(crate) fn retryable(&self) -> bool {
		matches!(self, Self::Network { .. })
	}
}
