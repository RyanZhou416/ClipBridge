//! 错误码与 `cb_core::api::error::ErrorCode`（§4.7.1）的对齐层。
//!
//! JSON envelope 的规范实现在 [`crate::envelope`]；这里保留 `error` 模块路径下的
//! `ok_json` / `err_json` 再导出，并负责把内部错误映射为 C 侧稳定错误码。
//!
//! # 单一事实源
//!
//! 错误码的规范来源是 §4.7.1 的 `ErrorCode`（`cb_core::api::error::ErrorCode` 再导出，
//! 定义在 `cb_core/src/model/error.rs`；`#[non_exhaustive]` +
//! `#[serde(rename_all = "SCREAMING_SNAKE_CASE")]`）。本文件**不是**第二份错误码表：
//! [`FfiCode`] 只列出 C ABI 边界现在真的会发出的那个子集，序列化名与 §4.7.1 逐字
//! 一致；`FfiCode::from_core_code` 是唯一的 `ErrorCode -> FfiCode` 投影，未列出的
//! 码仍由 `error_code` 的入口兜底决定（行为不变）。
//!
//! 历史实现里的 `*_FAILED`（`INIT_FAILED` / `LIST_HISTORY_FAILED` / ...）、
//! `PANIC`、`CORE_SHUTDOWN`、`INVALID_UTF8` 都不在 §4.7.1 的枚举内，已全部替换：
//! `CORE_SHUTDOWN` → `CORE_SHUTTING_DOWN`、`PANIC` → `INTERNAL_ERROR`、
//! 其余按 §4.8.6 A 表归到 `INVALID_MESSAGE` / `INTERNAL_ERROR`。

use crate::handle::HandleError;
use cb_core::api::error::{ErrorCode, RestoreReject};

pub use crate::envelope::{err_json, ok_json};

/// C ABI 边界会发出的错误码（§4.7.1 的**子集**投影）。
///
/// 每一条都对应 `ErrorCode` 的一个变体，[`FfiCode::as_str`] 的返回值就是它的
/// `SCREAMING_SNAKE_CASE` 序列化名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfiCode {
	/// `ErrorCode::InvalidMessage`（GEN）：JSON 语法错 / 缺字段 / 参数非法。
	InvalidMessage,
	/// `ErrorCode::ProtocolMismatch`（GEN）：本版本未提供被请求的能力。
	///
	/// A1（`after_seq` 接线）之后 FFI 已经没有发出此码的入口（最后一个占位失败路径
	/// 已删除）；保留变体是因为它属于 §4.7.1 的稳定码表，外壳的错误映射表仍需认识它。
	ProtocolMismatch,
	/// `ErrorCode::CoreBusy`：命令队列/入口已被占用，入口层直接拒绝（§4.7.2 可重试）。
	///
	/// 目前唯一的发出点：`cb_restore_backup` 探测到目标 `data_dir` 的 `core.db` 正被
	/// 运行中的 Core 独占（F3）。恢复是 pre-init 操作，“Core 还在跑”属于**暂时**状态，
	/// 关掉 Core 后重试就能成功，因此 `retryable = true`（§4.7.2 表里唯一允许的边界码）。
	CoreBusy,
	/// `ErrorCode::CoreShuttingDown`：空句柄 / 世代失效 / 已进入关闭流程。
	CoreShuttingDown,
	/// `ErrorCode::ItemNotFound`（CONTENT）：查询的条目不存在。
	ItemNotFound,
	/// `ErrorCode::ContentTooLarge`（POLICY）：本机 snapshot 超**硬上限**。
	///
	/// 它是 `cb_ingest_local_copy` 的**入口层同步失败**码（§4.7.1 / §4.8.6 A）：命令
	/// 不投递、不产生结算事件。`cb_core` 的 `IngestError` 是 crate 私有类型，外部无法
	/// downcast，所以这个码经 `cb_core::api::ingest::ingest_error_code` 取出后由
	/// `ingest_error_to_ffi` 投影到本变体（见 `Self::from_core_code`）。
	ContentTooLarge,
	/// `ErrorCode::InternalError`（GEN）：未分类的内部失败（含被捕获的 panic）。
	InternalError,
}

impl FfiCode {
	/// 线格式（与 §4.7.1 枚举的 `SCREAMING_SNAKE_CASE` 名逐字一致）。
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::InvalidMessage => "INVALID_MESSAGE",
			Self::ProtocolMismatch => "PROTOCOL_MISMATCH",
			Self::CoreBusy => "CORE_BUSY",
			Self::CoreShuttingDown => "CORE_SHUTTING_DOWN",
			Self::ItemNotFound => "ITEM_NOT_FOUND",
			Self::ContentTooLarge => "CONTENT_TOO_LARGE",
			Self::InternalError => "INTERNAL_ERROR",
		}
	}

	/// `retryable` 由 §4.7.2 的表格决定，不允许随手填。
	///
	/// §4.7.2 里可重试的只有 `CORE_BUSY` / `STORE_BUSY` / `QUERY_TIMEOUT`；边界上
	/// 只有 `CORE_BUSY`（`cb_restore_backup` 的目标被占用）会真的发出来，其余两种
	/// 不产生。`CONTENT_TOO_LARGE` 属 POLICY（§4.7.2 B），明确不可自动重试——重发
	/// 同样的内容只会再被拒一次；参数类错误（`INVALID_MESSAGE`）重试也不会变成成功。
	pub const fn retryable(self) -> bool {
		matches!(self, Self::CoreBusy)
	}

	/// `ErrorCode`（§4.7.1）→ C ABI 码的**唯一**投影表。
	///
	/// 只列 C ABI 边界真的会发出的码；未列出的返回 `None`，由调用方保留既有兜底
	/// （句柄错误 → `CORE_SHUTTING_DOWN`、JSON → `INVALID_MESSAGE`、其余 →
	/// `INTERNAL_ERROR`），因此新增投影不会改变其它入口的既有映射。
	///
	/// 目前只有 `ContentTooLarge`：§4.7.1 与三份 `clipbridge_core.h` 都承诺了
	/// 「本机 snapshot 超硬上限 → `CONTENT_TOO_LARGE`」，必须在 C ABI 上真的发得出来。
	pub(crate) const fn from_core_code(code: ErrorCode) -> Option<Self> {
		match code {
			ErrorCode::ContentTooLarge => Some(Self::ContentTooLarge),
			_ => None,
		}
	}
}

/// FFI 内部错误：把“入口层失败”与业务错误区分开（§4.8.6 A）。
///
/// 只在 FFI 内部流转（作为 `anyhow::Error` 的 payload），不会直接序列化。
#[derive(Debug)]
pub(crate) enum FfiError {
	/// 参数 / JSON 错误 → `INVALID_MESSAGE`（可携带上下文，供日志排查）。
	InvalidMessage(String),
	/// 条目不存在 → `ITEM_NOT_FOUND`。
	ItemNotFound,
	/// 直接携带 C ABI 错误码 + 原始上下文消息。
	///
	/// 用于把 `cb_core` 的稳定码穿过 `crate::envelope::ffi_result`：`IngestError` 是
	/// `cb_core` 私有类型（外部无法 downcast 出 `ErrorCode`），只能经
	/// `cb_core::api::ingest::ingest_error_code` 取码，取到的码需要这个载体。
	Coded { code: FfiCode, message: String },
}

impl FfiError {
	/// 参数 / JSON 错误（`serde_json` 等）的构造助手。
	pub(crate) fn invalid(err: impl std::fmt::Display) -> anyhow::Error {
		anyhow::Error::new(Self::InvalidMessage(err.to_string()))
	}

	/// 纯文本参数错误的构造助手。
	pub(crate) fn invalid_msg(msg: impl Into<String>) -> anyhow::Error {
		anyhow::Error::new(Self::InvalidMessage(msg.into()))
	}

	/// 条目不存在的构造助手 → `ITEM_NOT_FOUND`。
	pub(crate) fn item_not_found() -> anyhow::Error {
		anyhow::Error::new(Self::ItemNotFound)
	}

	/// 携带指定 C ABI 码的构造助手（原错误文本进 `message`，不丢上下文）。
	pub(crate) fn coded(code: FfiCode, message: impl Into<String>) -> anyhow::Error {
		anyhow::Error::new(Self::Coded {
			code,
			message: message.into(),
		})
	}

	/// 本错误对应的稳定错误码。
	fn code(&self) -> FfiCode {
		match self {
			Self::InvalidMessage(_) => FfiCode::InvalidMessage,
			Self::ItemNotFound => FfiCode::ItemNotFound,
			Self::Coded { code, .. } => *code,
		}
	}
}

impl std::fmt::Display for FfiError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::InvalidMessage(msg) => write!(f, "{msg}"),
			Self::ItemNotFound => write!(f, "item not found"),
			Self::Coded { message, .. } => write!(f, "{message}"),
		}
	}
}

impl std::error::Error for FfiError {}

/// 把 `Core::submit_local_ingest` 的失败投影成 C ABI 错误（§4.7.1 / §4.8.6 A）。
///
/// **只**改写入 [`FfiCode::from_core_code`] 已有投影的稳定码（目前就是
/// `CONTENT_TOO_LARGE`），其余错误**原样返回**——句柄 / 参数 / serde 的既有映射
/// （[`error_code`]）与兜底 `INTERNAL_ERROR` 都不受影响。
///
/// 为什么需要这一步：`cb_core` 的 `IngestError` 是 crate 私有类型，C ABI 边界无法
/// downcast 出 `ErrorCode`，只能经 `cb_core::api::ingest::ingest_error_code` 取码；
/// 否则硬上限失败会退化成 `INTERNAL_ERROR`，与 §4.7.1 和三份头文件的承诺不一致。
pub(crate) fn ingest_error_to_ffi(error: anyhow::Error) -> anyhow::Error {
	match FfiCode::from_core_code(cb_core::api::ingest::ingest_error_code(&error)) {
		Some(code) => FfiError::coded(code, format!("{error:#}")),
		None => error,
	}
}

/// 把 `anyhow::Error` 映射成 FFI 错误码（句柄 / 参数错误优先于调用方默认码）。
///
/// 沿 `source()` 链查找：`anyhow` 的 `.context(..)` 只把上下文放在外层，真正的原因
/// 在内层，所以必须逐层 downcast，而不能只看最外层。
pub(crate) fn error_code(e: &anyhow::Error, fallback: FfiCode) -> FfiCode {
	classify(e.as_ref()).unwrap_or(fallback)
}

fn classify(err: &(dyn std::error::Error + 'static)) -> Option<FfiCode> {
	let mut cur = Some(err);
	while let Some(err) = cur {
		if err.is::<HandleError>() {
			return Some(FfiCode::CoreShuttingDown);
		}
		// F3：`cb_restore_backup` 的拒绝原因是 `cb_core` 的稳定分类（不新增错误码），
		// 在这里投影成 §4.7.1 的既有码。
		if let Some(reject) = err.downcast_ref::<RestoreReject>() {
			return Some(match reject {
				RestoreReject::Incomplete(_) => FfiCode::InvalidMessage,
				RestoreReject::Busy(_) => FfiCode::CoreBusy,
			});
		}
		if let Some(ffi) = err.downcast_ref::<FfiError>() {
			return Some(ffi.code());
		}
		if err.is::<serde_json::Error>() {
			return Some(FfiCode::InvalidMessage);
		}
		cur = err.source();
	}
	None
}

#[cfg(test)]
mod tests {
	use super::{error_code, ingest_error_to_ffi, FfiCode, FfiError};
	use crate::handle::HandleError;
	use anyhow::Context;
	use cb_core::api::error::{ErrorCode, RestoreReject};

	#[test]
	fn ffi_code_matches_error_code_wire_names() {
		assert_eq!(FfiCode::InvalidMessage.as_str(), "INVALID_MESSAGE");
		assert_eq!(FfiCode::ProtocolMismatch.as_str(), "PROTOCOL_MISMATCH");
		assert_eq!(FfiCode::CoreBusy.as_str(), "CORE_BUSY");
		assert_eq!(FfiCode::CoreShuttingDown.as_str(), "CORE_SHUTTING_DOWN");
		assert_eq!(FfiCode::ItemNotFound.as_str(), "ITEM_NOT_FOUND");
		assert_eq!(FfiCode::ContentTooLarge.as_str(), "CONTENT_TOO_LARGE");
		assert_eq!(FfiCode::InternalError.as_str(), "INTERNAL_ERROR");
		assert!(!FfiCode::InvalidMessage.retryable());
		// §4.7.2：POLICY 类（内容超硬上限）不可自动重试。
		assert!(!FfiCode::ContentTooLarge.retryable());
		// §4.7.2：`CORE_BUSY` 是边界上唯一可重试的码（关掉 Core 再恢复就能成功）。
		assert!(FfiCode::CoreBusy.retryable());
	}

	#[test]
	fn content_too_large_is_the_only_projected_core_code() {
		assert_eq!(
			FfiCode::from_core_code(ErrorCode::ContentTooLarge),
			Some(FfiCode::ContentTooLarge)
		);
		// 其余码保持既有映射（由入口兜底决定），不在这张投影表里。
		for code in [
			ErrorCode::InvalidMessage,
			ErrorCode::CoreShuttingDown,
			ErrorCode::ItemNotFound,
			ErrorCode::InternalError,
			ErrorCode::IoError,
		] {
			assert_eq!(
				FfiCode::from_core_code(code),
				None,
				"不应新增投影: {code:?}"
			);
		}
	}

	#[test]
	fn ingest_error_to_ffi_rewrites_mapped_code_and_keeps_message() {
		// `IngestError` 是 cb_core 私有类型，这里用「带 FfiError::Coded 的等价形态」
		// 验证编解码路径：码会穿过 error_code，消息保留原文上下文。
		let err = FfiError::coded(FfiCode::ContentTooLarge, "snapshot exceeds the hard limit");
		assert_eq!(
			error_code(&err, FfiCode::InternalError),
			FfiCode::ContentTooLarge
		);
		assert_eq!(
			format!("{err:#}"),
			"snapshot exceeds the hard limit",
			"消息必须是原始上下文，不掺码名"
		);
	}

	#[test]
	fn ingest_error_to_ffi_leaves_unmapped_errors_unchanged() {
		// 纯 anyhow 错误 → cb_core 取码兜底是 INTERNAL_ERROR → 不做改写，
		// 既有兜底（INTERNAL_ERROR）保持不变。
		let err = anyhow::anyhow!("disk on fire");
		let mapped = ingest_error_to_ffi(err);
		assert_eq!(
			error_code(&mapped, FfiCode::InternalError),
			FfiCode::InternalError
		);
		assert_eq!(format!("{mapped:#}"), "disk on fire");
	}

	#[test]
	fn handle_error_maps_to_core_shutting_down_through_context() {
		let err = anyhow::Error::new(HandleError::ShuttingDown).context("while querying");
		assert_eq!(
			error_code(&err, FfiCode::InternalError),
			FfiCode::CoreShuttingDown
		);
	}

	/// F3：恢复的两种拒绝原因必须投影成 §4.7.1 的既有码（不新增错误码），
	/// 且 `Busy` 是**可重试**的（关掉 Core 后重试就能成功）。
	#[test]
	fn restore_rejection_maps_to_invalid_message_or_core_busy() {
		let incomplete = anyhow::Error::new(RestoreReject::Incomplete(
			"backup is incomplete: missing core.db".to_string(),
		))
		.context("while restoring");
		assert_eq!(
			error_code(&incomplete, FfiCode::InternalError),
			FfiCode::InvalidMessage
		);

		let busy = anyhow::Error::new(RestoreReject::Busy("database is locked".to_string()))
			.context("while restoring");
		assert_eq!(error_code(&busy, FfiCode::InternalError), FfiCode::CoreBusy);

		// 线格式与 §4.7.2 的 retryable 直接进 envelope。
		let json: serde_json::Value =
			serde_json::from_str(&crate::envelope::err_json(FfiCode::CoreBusy, "locked"))
				.expect("err envelope must be valid json");
		assert_eq!(json["error"]["code"], serde_json::json!("CORE_BUSY"));
		assert_eq!(json["error"]["retryable"], serde_json::json!(true));
	}

	#[test]
	fn json_errors_map_to_invalid_message_through_context() {
		let err = serde_json::from_str::<serde_json::Value>("{")
			.context("invalid query json")
			.expect_err("invalid json must fail");
		assert_eq!(
			error_code(&err, FfiCode::InternalError),
			FfiCode::InvalidMessage
		);
	}

	#[test]
	fn unknown_errors_use_entry_fallback() {
		let err = anyhow::anyhow!("disk on fire");
		assert_eq!(
			error_code(&err, FfiCode::InternalError),
			FfiCode::InternalError
		);
	}
}
