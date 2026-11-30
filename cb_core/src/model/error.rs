// cb_core/src/model/error.rs
//! 统一错误码（§4.7.1）：`code` 的**唯一出处**，位于 L0（§4.3.2 允许所有层向下依赖）。
//!
//! - 线格式：`#[serde(rename_all = "SCREAMING_SNAKE_CASE")]` → `ITEM_NOT_FOUND`、
//!   `CONTENT_TOO_LARGE` …；`serde` 形状与旧字符串字段逐字一致（JSON 里是 string）。
//! - 壳侧强类型：三平台外壳按本枚举生成 C# / Swift / Java enum，让 `switch` 可被
//!   编译器查穷尽；`#[non_exhaustive]` 保证新增码不会静默破坏旧外壳。
//! - `retryable` / `affects_session` 由 §4.7.2 的表格决定，**不允许随手填**。
//! - 禁止在别处写错误码字符串字面量（G10 门禁）：新增码只能加到本枚举。
//!
//! 归属（t31 裁决）：本枚举原先放在 L3 `api/error.rs`，导致 `policy`(L1) 反向依赖
//! `api`(L3)（§4.3.2 禁止项 1）。t31 把它下沉到 L0 `model/error.rs`：L0 零内部依赖，
//! 所有层都可直接使用；`api/error.rs` 保留为 `pub use` 兼容壳，
//! `cb_core::api::error::ErrorCode` 路径对 FFI/外壳不变。
use serde::{Deserialize, Serialize};

/// 统一错误码（§4.7.1 的四组：GEN / 生命周期与执行体 / CONN·TLS·AUTH / POLICY / CONTENT）。
///
/// `#[non_exhaustive]`：外壳必须把未知码落到默认分支，而不是编译失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
pub enum ErrorCode {
	// ---- GEN：generic / internal（§4.7.2 D）----
	/// 协议/JSON 消息非法（语法错、缺字段、参数非法）。
	InvalidMessage,
	/// 协议/版本不兼容（§4.7.2 D：断开并进入 Backoff）。
	ProtocolMismatch,
	/// 未分类的内部失败（必须同时发 `CORE_ERROR` 事件）。
	InternalError,

	// ---- 生命周期与执行体（§4.4）----
	/// 命令队列已满，入口层可直接拒绝。
	CoreBusy,
	/// 已进入关闭流程（§4.4.9）：新命令一律拒绝。
	CoreShuttingDown,
	/// 存储执行体繁忙（单写者队列背压）。
	StoreBusy,
	/// 查询超出截止时间。
	QueryTimeout,
	/// 平面降级（某执行体不可用，但 Core 仍存活）。
	PlaneDegraded,
	/// 事件通道背压（关键事件 fail-closed）。
	EventBackpressure,

	// ---- CONN / TLS / AUTH（§4.7.2 A）----
	/// 连接超时。
	ConnTimeout,
	/// 连接被对端/网络关闭。
	ConnClosed,
	/// TLS 握手失败。
	TlsHandshakeFailed,
	/// TLS 证书指纹与已信任值不一致（TOFU 拒绝）。
	TlsPinMismatch,
	/// 账号与对端声明不一致（原 `AUTH_ACCOUNT_UID_MISMATCH`）。
	AuthAccountMismatch,
	/// OPAQUE 认证失败。
	OpaqueFailed,

	// ---- POLICY（§4.7.2 B）----
	/// 权限拒绝（出站/入站 allowlist）。
	PermissionDenied,
	/// 内容超过硬上限（原 `ITEM_TOO_LARGE`）。
	ContentTooLarge,
	/// 触发限流。
	RateLimited,

	// ---- CONTENT（§4.7.2 C）----
	/// 条目不存在。
	ItemNotFound,
	/// 条目已过期。
	ItemExpired,
	/// 内容当前不可用（blob 缺失/对端离线）。
	ContentUnavailable,
	/// 传输被取消。
	TransferCancelled,
	/// 本地 IO 失败。
	IoError,
}

/// 全部变体（测试用来保证 `as_str` 与 serde 名逐字一致）。
#[cfg(test)]
const ALL_CODES: [ErrorCode; 23] = [
	ErrorCode::InvalidMessage,
	ErrorCode::ProtocolMismatch,
	ErrorCode::InternalError,
	ErrorCode::CoreBusy,
	ErrorCode::CoreShuttingDown,
	ErrorCode::StoreBusy,
	ErrorCode::QueryTimeout,
	ErrorCode::PlaneDegraded,
	ErrorCode::EventBackpressure,
	ErrorCode::ConnTimeout,
	ErrorCode::ConnClosed,
	ErrorCode::TlsHandshakeFailed,
	ErrorCode::TlsPinMismatch,
	ErrorCode::AuthAccountMismatch,
	ErrorCode::OpaqueFailed,
	ErrorCode::PermissionDenied,
	ErrorCode::ContentTooLarge,
	ErrorCode::RateLimited,
	ErrorCode::ItemNotFound,
	ErrorCode::ItemExpired,
	ErrorCode::ContentUnavailable,
	ErrorCode::TransferCancelled,
	ErrorCode::IoError,
];

impl ErrorCode {
	/// 线格式（`SCREAMING_SNAKE_CASE`）。
	///
	/// 与 serde 派生名**必须逐字一致**：`wire_names_match_serde` 测试会逐项断言，
	/// 因此这里不是第二份事实源，只是给不需要序列化的调用方（日志/断言/FFI 投影）
	/// 一个常量口径。
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::InvalidMessage => "INVALID_MESSAGE",
			Self::ProtocolMismatch => "PROTOCOL_MISMATCH",
			Self::InternalError => "INTERNAL_ERROR",
			Self::CoreBusy => "CORE_BUSY",
			Self::CoreShuttingDown => "CORE_SHUTTING_DOWN",
			Self::StoreBusy => "STORE_BUSY",
			Self::QueryTimeout => "QUERY_TIMEOUT",
			Self::PlaneDegraded => "PLANE_DEGRADED",
			Self::EventBackpressure => "EVENT_BACKPRESSURE",
			Self::ConnTimeout => "CONN_TIMEOUT",
			Self::ConnClosed => "CONN_CLOSED",
			Self::TlsHandshakeFailed => "TLS_HANDSHAKE_FAILED",
			Self::TlsPinMismatch => "TLS_PIN_MISMATCH",
			Self::AuthAccountMismatch => "AUTH_ACCOUNT_MISMATCH",
			Self::OpaqueFailed => "OPAQUE_FAILED",
			Self::PermissionDenied => "PERMISSION_DENIED",
			Self::ContentTooLarge => "CONTENT_TOO_LARGE",
			Self::RateLimited => "RATE_LIMITED",
			Self::ItemNotFound => "ITEM_NOT_FOUND",
			Self::ItemExpired => "ITEM_EXPIRED",
			Self::ContentUnavailable => "CONTENT_UNAVAILABLE",
			Self::TransferCancelled => "TRANSFER_CANCELLED",
			Self::IoError => "IO_ERROR",
		}
	}

	/// 是否可重试（§4.7.2）。
	///
	/// 表里明确可重试的只有生命周期/队列类（`CORE_BUSY` / `STORE_BUSY` /
	/// `QUERY_TIMEOUT`）与握手超时/连接抖动（TLS/CONN，且仍受 Backoff 控制）；
	/// 权限错误、内容错误、认证失败一律不可自动重试。
	/// `IoError` 等 §4.7.2 未覆盖的码保守取 `false`（由调用方按场景决定）。
	pub const fn retryable(self) -> bool {
		matches!(
			self,
			Self::CoreBusy
				| Self::StoreBusy
				| Self::QueryTimeout
				| Self::ConnTimeout
				| Self::ConnClosed
				| Self::TlsHandshakeFailed
				| Self::TlsPinMismatch
		)
	}

	/// 是否影响会话（§4.7.2：影响则 SessionActor 必须进入 Backoff）。
	///
	/// A 类（握手/认证）与协议不兼容为 `true`；POLICY/CONTENT 类为 `false`
	/// （只让单个请求/Stream 失败）。`InvalidMessage` 按位置决定，默认 `false`，
	/// 由调用方在握手/Control 关键帧处显式覆盖。
	pub const fn affects_session(self) -> bool {
		matches!(
			self,
			Self::ProtocolMismatch
				| Self::ConnTimeout
				| Self::ConnClosed
				| Self::TlsHandshakeFailed
				| Self::TlsPinMismatch
				| Self::AuthAccountMismatch
				| Self::OpaqueFailed
		)
	}
}

impl std::fmt::Display for ErrorCode {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(self.as_str())
	}
}

impl std::error::Error for ErrorCode {}

#[cfg(test)]
mod tests {
	use super::{ErrorCode, ALL_CODES};

	#[test]
	fn wire_names_match_serde() {
		for code in ALL_CODES {
			let json = serde_json::to_string(&code).unwrap();
			assert_eq!(
				json,
				format!("\"{}\"", code.as_str()),
				"as_str 与 serde 名必须逐字一致: {code:?}"
			);
			assert_eq!(code.to_string(), code.as_str());
		}
	}

	#[test]
	fn serde_roundtrip_and_unknown_code_rejected() {
		let code = ErrorCode::ContentTooLarge;
		let json = serde_json::to_string(&code).unwrap();
		assert_eq!(json, "\"CONTENT_TOO_LARGE\"");
		assert_eq!(serde_json::from_str::<ErrorCode>(&json).unwrap(), code);
		assert!(
			serde_json::from_str::<ErrorCode>("\"NOT_A_REAL_CODE\"").is_err(),
			"未知码不得被静默接受"
		);
	}

	#[test]
	fn retryable_follows_the_4_7_2_table() {
		// 可重试：队列/超时类与握手超时/连接抖动。
		for code in [
			ErrorCode::CoreBusy,
			ErrorCode::StoreBusy,
			ErrorCode::QueryTimeout,
			ErrorCode::ConnTimeout,
			ErrorCode::ConnClosed,
			ErrorCode::TlsHandshakeFailed,
			ErrorCode::TlsPinMismatch,
		] {
			assert!(code.retryable(), "应可重试: {code:?}");
		}
		// 不可重试：权限/内容/认证失败一律 false。
		for code in [
			ErrorCode::PermissionDenied,
			ErrorCode::ContentTooLarge,
			ErrorCode::RateLimited,
			ErrorCode::ItemNotFound,
			ErrorCode::ItemExpired,
			ErrorCode::ContentUnavailable,
			ErrorCode::TransferCancelled,
			ErrorCode::AuthAccountMismatch,
			ErrorCode::OpaqueFailed,
			ErrorCode::InternalError,
		] {
			assert!(!code.retryable(), "不得自动重试: {code:?}");
		}
	}

	#[test]
	fn affects_session_follows_the_4_7_2_table() {
		for code in [
			ErrorCode::ProtocolMismatch,
			ErrorCode::ConnTimeout,
			ErrorCode::ConnClosed,
			ErrorCode::TlsHandshakeFailed,
			ErrorCode::TlsPinMismatch,
			ErrorCode::AuthAccountMismatch,
			ErrorCode::OpaqueFailed,
		] {
			assert!(code.affects_session(), "应影响会话: {code:?}");
		}
		for code in [
			ErrorCode::PermissionDenied,
			ErrorCode::ContentTooLarge,
			ErrorCode::RateLimited,
			ErrorCode::ItemNotFound,
			ErrorCode::ItemExpired,
			ErrorCode::ContentUnavailable,
			ErrorCode::TransferCancelled,
			ErrorCode::IoError,
			ErrorCode::InvalidMessage,
			ErrorCode::InternalError,
		] {
			assert!(!code.affects_session(), "不得影响会话: {code:?}");
		}
	}
}
