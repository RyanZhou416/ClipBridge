//! 网络协议原语：ALPN、能力位、协议码表、设备名清洗与 wire 编解码（主文档 §3.3–§3.5）。

pub mod bao;
pub mod opaque;
pub mod pair_ticket;
pub mod wire;
pub mod wire_blob;
pub mod wire_cbor;
pub mod wire_task;

/// `cb/ctrl/1` 控制面 ALPN。
pub const ALPN_CTRL: &[u8] = b"cb/ctrl/1";
/// `cb/blob/1` 数据面 ALPN。
pub const ALPN_BLOB: &[u8] = b"cb/blob/1";
/// 当前协议版本。
pub const PROTOCOL_VERSION: u32 = 1;

/// 多表示剪贴板（BIT0）。
pub const CAP_CLIPBOARD_MULTI_MIME: u64 = 1 << 0;
/// Per-Origin Version Vector 同步（BIT1）。
pub const CAP_OPLOG_VECTOR_SYNC: u64 = 1 << 1;
/// 定向文件任务（BIT2）。
pub const CAP_TASK_TRANSFER: u64 = 1 << 2;
/// 一次请求多个 16 KiB 验证组区间（BIT3）。
pub const CAP_BAO_MULTI_RANGE: u64 = 1 << 3;
/// 快照引导（BIT4）；当前实现必须不置位。
pub const CAP_SNAPSHOT_BOOTSTRAP: u64 = 1 << 4;
/// 当前实现默认置位的能力：BIT0–BIT3（严禁置位 BIT4）。
pub const CAP_DEFAULT: u64 =
	CAP_CLIPBOARD_MULTI_MIME | CAP_OPLOG_VECTOR_SYNC | CAP_TASK_TRANSFER | CAP_BAO_MULTI_RANGE;

/// `device_name` 允许保留的最大 UTF-8 字节数。
pub const MAX_DEVICE_NAME_BYTES: usize = 64;
/// 设备名为空时使用的回退展示名。
pub const DEFAULT_DEVICE_NAME: &str = "ClipBridge Device";

/// `Close` 码（仅用于 `Close`；主文档 §3.4.7）。
pub mod close_code {
	pub const NORMAL: u32 = 0x0100;
	pub const GOING_AWAY: u32 = 0x0101;
	pub const DUPLICATE_SESSION: u32 = 0x0102;
	pub const SESSION_SUPERSEDED: u32 = 0x0103;
	pub const PROTOCOL_ERROR: u32 = 0x0104;
	pub const UNSUPPORTED_VERSION: u32 = 0x0105;
	pub const AUTH_ACCOUNT_MISMATCH: u32 = 0x0106;
	pub const OPAQUE_FAILED: u32 = 0x0107;
	pub const KEY_CONFIRM_FAILED: u32 = 0x0108;
	pub const HANDSHAKE_TIMEOUT: u32 = 0x0109;
	pub const PREAUTH_LIMIT_EXCEEDED: u32 = 0x010A;
	pub const PAIR_TICKET_INVALID: u32 = 0x010B;
	pub const PAIR_TICKET_REPLAYED: u32 = 0x010C;
	pub const TRUST_REVOKED: u32 = 0x010D;
	pub const FRAME_TOO_LARGE: u32 = 0x010E;
	pub const ACCOUNT_PASSWORD_ROTATED: u32 = 0x010F;
}

/// `Error` 码与各专用错误字段（主文档 §3.4.7）。
pub mod error_code {
	pub const BAD_MESSAGE: u32 = 0x0001;
	pub const INTERNAL: u32 = 0x0002;
	pub const RATE_LIMITED: u32 = 0x0003;
	pub const UNSUPPORTED_MESSAGE: u32 = 0x0004;
	pub const CAPABILITY_REQUIRED: u32 = 0x0005;
	pub const POLICY_DENIED: u32 = 0x0006;
	pub const NOT_TRUSTED: u32 = 0x0007;
	pub const SPACE_KEY_REQUIRED: u32 = 0x0008;
	pub const SPACE_KEY_UNWRAP_FAILED: u32 = 0x0009;
	pub const SPACE_KEY_ID_MISMATCH: u32 = 0x000A;
	pub const SPACE_KEY_NOT_NEWER: u32 = 0x000B;
	pub const OPLOG_GAP: u32 = 0x000C;
	pub const OPLOG_APPLY_FAILED: u32 = 0x000D;
	pub const OPLOG_DECRYPT_FAILED: u32 = 0x000E;
	pub const SNAPSHOT_UNSUPPORTED: u32 = 0x000F;
	pub const TASK_DENIED: u32 = 0x0020;
	pub const TASK_CONFLICT: u32 = 0x0021;
	pub const TASK_NO_SPACE: u32 = 0x0022;
	pub const TASK_TOO_LARGE: u32 = 0x0023;
	pub const TASK_OFFLINE: u32 = 0x0024;
	pub const TASK_SOURCE_CHANGED: u32 = 0x0025;
	pub const TASK_VERIFY_FAILED: u32 = 0x0026;
	pub const TASK_UNSUPPORTED: u32 = 0x0027;
	pub const TASK_NOT_FOUND: u32 = 0x0028;
	pub const TASK_LIMIT_EXCEEDED: u32 = 0x0029;
	pub const BLOB_NOT_FOUND: u32 = 0x0030;
	pub const BLOB_RANGE_INVALID: u32 = 0x0031;
	pub const BLOB_VERIFY_FAILED: u32 = 0x0032;
	pub const BLOB_SOURCE_CHANGED: u32 = 0x0033;
	pub const BLOB_LIMIT_EXCEEDED: u32 = 0x0034;
	pub const TRANSFER_ABORTED: u32 = 0x0035;
	pub const TRANSFER_REF_INVALID: u32 = 0x0036;
	pub const BLOB_UNSUPPORTED_BLOCK_SIZE: u32 = 0x0037;
	pub const BLOB_SESSION_INVALID: u32 = 0x0038;
	pub const INVALID_REL_NAME: u32 = 0x0040;
	pub const INVALID_ARGUMENT: u32 = 0x0041;
	pub const TOO_MANY_FILES: u32 = 0x0042;
	pub const PAYLOAD_TOO_LARGE: u32 = 0x0043;
	pub const NOT_IMPLEMENTED: u32 = 0x0044;
}

/// 该 Close 码是否允许退避后自动重连（§3.4.7）。
pub fn close_code_retryable(code: u32) -> bool {
	matches!(
		code,
		close_code::GOING_AWAY
			| close_code::PROTOCOL_ERROR
			| close_code::HANDSHAKE_TIMEOUT
			| close_code::PREAUTH_LIMIT_EXCEEDED
			| close_code::FRAME_TOO_LARGE
	)
}

/// 该 Error 码是否允许退避后自动重试（§3.4.7）。
pub fn error_code_retryable(code: u32) -> bool {
	matches!(
		code,
		error_code::INTERNAL
			| error_code::RATE_LIMITED
			| error_code::SPACE_KEY_REQUIRED
			| error_code::OPLOG_GAP
			| error_code::TASK_NO_SPACE
			| error_code::TASK_OFFLINE
			| error_code::TRANSFER_ABORTED
	)
}

/// 清洗对端展示名：移除控制字符、按 UTF-8 字符边界截断到 64 字节，空时回退默认名。
pub fn sanitize_device_name(raw: &str) -> String {
	let cleaned = sanitize_display_text(raw, MAX_DEVICE_NAME_BYTES);
	if cleaned.is_empty() {
		return DEFAULT_DEVICE_NAME.to_owned();
	}
	cleaned
}

/// 清洗展示文本：移除控制字符并截断到 `max_bytes` 个 UTF-8 字节（不回退）。
pub(crate) fn sanitize_display_text(raw: &str, max_bytes: usize) -> String {
	let mut out = String::with_capacity(max_bytes.min(raw.len()));
	for character in raw.chars() {
		if character.is_control() {
			continue;
		}
		if out.len() + character.len_utf8() > max_bytes {
			break;
		}
		out.push(character);
	}
	out
}
