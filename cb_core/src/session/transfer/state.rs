// cb_core/src/session/transfer/state.rs
//
// §4.4.10 / §4.4.4：单条传输的生命周期状态机。
//
// 迁移背景：t18 把原 `session/actor.rs` 整块搬进 `transfer/mod.rs` 时，传输状态是
// **隐式**的 —— 它散在 `ReceiverState` / `SenderState` / `ItemDeleteDecision` 等几个
// 结构体字段里，没有任何地方能回答"这条 transfer 现在到底在哪个阶段""这个阶段
// 允不允许发 `CONTENT_CACHED`"。后果是所有"结束路径"（正常提交、对端取消、本地
// 取消、超时、写盘失败、越界）各自维护一份收尾代码，漏一处就泄漏 permit / tmp。
//
// 本文件把状态机显式化，`registry.rs` 的 `finish_transfer` 是唯一的结束出口：
//
// ```text
//   Planned ──▶ Negotiating ──▶ Streaming ──▶ Finalizing ──▶ Committed
//      │             │              │              │
//      └─────────────┴──────────────┴──────────────┴──▶ Failed / Cancelled
// ```
//
// 规则（`can_transition_to` 逐条实现，禁止跳级）：
// - 只能前进一级，或从任意非终态跳到 `Failed` / `Cancelled`；
// - 终态（`Committed` / `Failed` / `Cancelled`）**不再接受任何迁移**（幂等收口）。

/// 一条传输的生命周期阶段（§4.4.10）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransferState {
	/// 已登记（本地发起拉取 / 对端 `ContentBegin` 到达），还没协商参数。
	Planned,
	/// 正在协商：区间规划、流数、大小上限。
	Negotiating,
	/// 正在搬字节（收发数据流）。
	Streaming,
	/// 字节已收完，正在 finalize（哈希校验、落库、跨盘搬运）。
	Finalizing,
	/// 成功提交：内容已就绪、`content_cache.present=1`。
	Committed,
	/// 失败（含协议错误、写盘失败、越界、超时）。
	Failed,
	/// 被取消（本地或对端）。
	Cancelled,
}

impl TransferState {
	/// 是否终态：终态不再接受任何迁移，`finish_transfer` 对终态是幂等 no-op。
	#[must_use]
	pub(crate) fn is_terminal(self) -> bool {
		matches!(self, Self::Committed | Self::Failed | Self::Cancelled)
	}

	/// 该阶段的稳定名字（日志/事件用；同时锁死状态名，避免各处自造字符串）。
	#[must_use]
	pub(crate) fn as_str(self) -> &'static str {
		match self {
			Self::Planned => "Planned",
			Self::Negotiating => "Negotiating",
			Self::Streaming => "Streaming",
			Self::Finalizing => "Finalizing",
			Self::Committed => "Committed",
			Self::Failed => "Failed",
			Self::Cancelled => "Cancelled",
		}
	}

	/// 是否允许 `self → next`。
	///
	/// 允许的两类迁移：
	/// 1. 正常推进：`Planned→Negotiating→Streaming→Finalizing→Committed`（每次一级）；
	/// 2. 提前结束：任意**非终态** → `Failed` / `Cancelled`。
	#[must_use]
	pub(crate) fn can_transition_to(self, next: TransferState) -> bool {
		if self.is_terminal() {
			return false;
		}
		if matches!(next, Self::Failed | Self::Cancelled) {
			return true;
		}
		matches!(
			(self, next),
			(Self::Planned, Self::Negotiating)
				| (Self::Negotiating, Self::Streaming)
				| (Self::Streaming, Self::Finalizing)
				| (Self::Finalizing, Self::Committed)
		)
	}
}

/// 一次传输的结束结论（`finish_transfer` 的唯一入参形态）。
///
/// 语义上只允许三种：成功、失败（带 §4.7.1 错误码）、取消。把它做成独立类型而不是
/// `Result`，是为了让"取消"不被误当成错误（它不发 `CORE_ERROR`，只发
/// `TRANSFER_CANCELLED`，且不计入失败统计）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TransferOutcome {
	/// 成功提交：内容已就绪。
	Committed,
	/// 失败：`code` 必须是 §4.7.1 的错误码。
	Failed {
		code: crate::api::error::ErrorCode,
		message: Option<String>,
	},
	/// 取消：`reason` 只用于日志（事件里只有 `transfer_id`）。
	Cancelled { reason: String },
}

impl TransferOutcome {
	/// 该结论对应的终态。
	#[must_use]
	pub(crate) fn terminal_state(&self) -> TransferState {
		match self {
			Self::Committed => TransferState::Committed,
			Self::Failed { .. } => TransferState::Failed,
			Self::Cancelled { .. } => TransferState::Cancelled,
		}
	}

	/// 是否成功（只有成功才允许把 `content_cache.present` 翻成正）。
	#[must_use]
	pub(crate) fn is_success(&self) -> bool {
		matches!(self, Self::Committed)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn forward_progress_is_one_step_at_a_time() {
		assert!(TransferState::Planned.can_transition_to(TransferState::Negotiating));
		assert!(TransferState::Negotiating.can_transition_to(TransferState::Streaming));
		assert!(TransferState::Streaming.can_transition_to(TransferState::Finalizing));
		assert!(TransferState::Finalizing.can_transition_to(TransferState::Committed));
		// 跳级一律拒绝（避免"未协商就 Streaming"这类漏阶段）。
		assert!(!TransferState::Planned.can_transition_to(TransferState::Streaming));
		assert!(!TransferState::Planned.can_transition_to(TransferState::Committed));
		assert!(!TransferState::Streaming.can_transition_to(TransferState::Committed));
	}

	#[test]
	fn any_non_terminal_state_can_fail_or_cancel() {
		for state in [
			TransferState::Planned,
			TransferState::Negotiating,
			TransferState::Streaming,
			TransferState::Finalizing,
		] {
			assert!(
				state.can_transition_to(TransferState::Failed),
				"{state:?} 必须允许直接失败"
			);
			assert!(
				state.can_transition_to(TransferState::Cancelled),
				"{state:?} 必须允许直接取消"
			);
		}
	}

	#[test]
	fn terminal_states_reject_every_transition() {
		for state in [
			TransferState::Committed,
			TransferState::Failed,
			TransferState::Cancelled,
		] {
			assert!(state.is_terminal());
			for next in [
				TransferState::Planned,
				TransferState::Negotiating,
				TransferState::Streaming,
				TransferState::Finalizing,
				TransferState::Committed,
				TransferState::Failed,
				TransferState::Cancelled,
			] {
				assert!(
					!state.can_transition_to(next),
					"终态 {state:?} 不能再迁移到 {next:?}"
				);
			}
		}
	}

	#[test]
	fn only_committed_is_success() {
		assert!(TransferOutcome::Committed.is_success());
		assert!(!TransferOutcome::Cancelled {
			reason: "user".into()
		}
		.is_success());
		assert!(!TransferOutcome::Failed {
			code: crate::api::error::ErrorCode::InternalError,
			message: None
		}
		.is_success());
		assert_eq!(
			TransferOutcome::Failed {
				code: crate::api::error::ErrorCode::InternalError,
				message: None
			}
			.terminal_state(),
			TransferState::Failed
		);
	}
}
