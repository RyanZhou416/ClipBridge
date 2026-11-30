//! JSON envelope 与 `catch_unwind` 边界（§4.8.6 / §4.7.1）。
//!
//! 所有 `cb_*` 入口共用这里的结果包装，确保：
//! 1. 返回值永远是 NUL 结尾的 JSON 字符串（[`ret`] 遇到内部 NUL 时退化成固定
//!    envelope，**绝不 panic**）；
//! 2. 任何 panic 都在 C ABI 边界被捕获，转成 `INTERNAL_ERROR` 的失败 envelope，
//!    而不是让 panic 越过 `extern "C"`（那会是进程级 abort/UB）；
//! 3. 失败 envelope 的字段与 §4.8.6 A 表一致：
//!    `{"ok":false,"error":{"code":...,"message":...,"scope":"Ffi","retryable":...}}`。
//!
//! `code` 只能来自 [`FfiCode`]（§4.7.1 `ErrorCode` 的投影，见 [`crate::errors`]）。

use crate::errors::{error_code, FfiCode};
use std::ffi::CString;
use std::os::raw::c_char;

/// `ret` 的最终兜底：字符串里有内部 NUL 时用它，保证 C 侧永远拿到合法 JSON。
const NUL_FALLBACK_ENVELOPE: &str = concat!(
	"{\"ok\":false,\"error\":{\"code\":\"INTERNAL_ERROR\",",
	"\"message\":\"response contained a NUL byte\",\"scope\":\"Ffi\",\"retryable\":false}}"
);

/// 构造失败 envelope：`{"ok":false,"error":{...}}`（§4.8.6 A）。
pub fn err_json(code: FfiCode, message: &str) -> String {
	serde_json::json!({
		"ok": false,
		"error": {
			"code": code.as_str(),
			"message": message,
			"scope": "Ffi",
			"retryable": code.retryable(),
		}
	})
	.to_string()
}

/// 构造成功 envelope：`{"ok":true,"data":...}`。
pub fn ok_json<T: serde::Serialize>(data: T) -> String {
	serde_json::json!({
		"ok": true,
		"data": data
	})
	.to_string()
}

/// 把 Rust `String` 转成 C 侧字符串；**绝不 panic**。
///
/// `CString::new` 只在字符串包含内部 NUL 时失败（例如错误信息里带用户数据），
/// 此时返回固定的错误 envelope —— 用 `expect()` 的话 panic 会越过 `extern "C"`，
/// 而这正是本模块要消除的失败模式。
pub(crate) fn ret(s: String) -> *const c_char {
	match CString::new(s) {
		Ok(cstr) => cstr.into_raw(),
		Err(_) => CString::new(NUL_FALLBACK_ENVELOPE)
			.unwrap_or_default()
			.into_raw(),
	}
}

/// `catch_unwind` 捕获到的 panic payload 类型别名。
pub(crate) type PanicPayload = Box<dyn std::any::Any + Send + 'static>;

/// 捕获 `extern "C"` 边界上的 panic，统一转成错误 envelope，绝不让 panic 越过 C ABI。
pub(crate) fn ffi_result(
	fallback: FfiCode,
	run: Result<anyhow::Result<String>, PanicPayload>,
) -> *const c_char {
	match run {
		Ok(Ok(json)) => ret(json),
		Ok(Err(e)) => ret(err_json(error_code(&e, fallback), &format!("{e:#}"))),
		Err(_) => {
			eprintln!("CRITICAL: Rust panic caught at the ClipBridge C ABI boundary");
			ret(err_json(FfiCode::InternalError, "internal panic"))
		}
	}
}

/// `i32` + JSON 出参型入口（日志查询）的 panic 边界：失败时把 envelope 写入 `out_json`
/// 并返回 1；`out_json` 为 NULL 时只返回错误码。
pub(crate) fn ffi_out_json(
	fallback: FfiCode,
	out_json: *mut *const c_char,
	run: Result<anyhow::Result<String>, PanicPayload>,
) -> i32 {
	let (json, rc) = match run {
		Ok(Ok(json)) => (json, 0),
		Ok(Err(e)) => (err_json(error_code(&e, fallback), &format!("{e:#}")), 1),
		Err(_) => {
			eprintln!("CRITICAL: Rust panic caught at the ClipBridge C ABI boundary");
			(err_json(FfiCode::InternalError, "internal panic"), 1)
		}
	};
	if !out_json.is_null() {
		// SAFETY: 头文件契约要求调用方传入可写的 `const char**` 出参槽位。
		unsafe {
			*out_json = ret(json);
		}
	}
	rc
}

/// `i32` 状态型入口的 panic 边界（无 JSON 出参）。
pub(crate) fn ffi_status(run: Result<anyhow::Result<()>, PanicPayload>) -> i32 {
	match run {
		Ok(Ok(())) => 0,
		Ok(Err(_)) => 1,
		Err(_) => {
			eprintln!("CRITICAL: Rust panic caught at the ClipBridge C ABI boundary");
			1
		}
	}
}

/// `i32` + `*mut i64` 出参型入口（日志删除）的 panic 边界。
pub(crate) fn ffi_out_i64(out: *mut i64, run: Result<anyhow::Result<i64>, PanicPayload>) -> i32 {
	match run {
		Ok(Ok(v)) => {
			if !out.is_null() {
				// SAFETY: 头文件契约要求调用方传入可写的 `long long*` 出参槽位。
				unsafe {
					*out = v;
				}
			}
			0
		}
		Ok(Err(_)) => 1,
		Err(_) => {
			eprintln!("CRITICAL: Rust panic caught at the ClipBridge C ABI boundary");
			1
		}
	}
}

#[cfg(test)]
mod tests {
	use super::{err_json, ok_json};
	use crate::errors::FfiCode;
	use crate::handle::HandleError;

	#[test]
	fn ok_envelope_shape() {
		let json: serde_json::Value = serde_json::from_str(&ok_json(serde_json::json!({ "a": 1 })))
			.expect("ok envelope must be valid json");
		assert_eq!(json["ok"], serde_json::json!(true));
		assert_eq!(json["data"]["a"], serde_json::json!(1));
	}

	#[test]
	fn err_envelope_carries_code_scope_and_retryable() {
		let json: serde_json::Value =
			serde_json::from_str(&err_json(FfiCode::CoreShuttingDown, "gone"))
				.expect("err envelope must be valid json");
		assert_eq!(json["ok"], serde_json::json!(false));
		assert_eq!(
			json["error"]["code"],
			serde_json::json!("CORE_SHUTTING_DOWN")
		);
		assert_eq!(json["error"]["scope"], serde_json::json!("Ffi"));
		assert_eq!(json["error"]["retryable"], serde_json::json!(false));
		assert_eq!(json["error"]["message"], serde_json::json!("gone"));
	}

	#[test]
	fn error_code_is_projected_into_envelope() {
		// 句柄错误必须优先于调用方的默认码（§4.8.6 A）。
		let err = anyhow::Error::new(HandleError::ShuttingDown);
		let code = crate::errors::error_code(&err, FfiCode::InternalError);
		assert_eq!(code, FfiCode::CoreShuttingDown);
	}
}
