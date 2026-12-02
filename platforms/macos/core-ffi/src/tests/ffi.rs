#![allow(clippy::disallowed_methods)] // 测试用 SystemTime::now 生成唯一临时目录名

//! C ABI 端到端测试：世代句柄语义（§4.8.4）、envelope 错误码（§4.8.6）、
//! 废弃符号（§4.8.7）与三类入口的基本路径。
//!
//! 三个平台 crate 共用同一份测试（与导出面一样只写一次，逐字相同）。

use super::super::*;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fs, thread};

fn test_target_dir() -> PathBuf {
	if let Some(p) = std::env::var_os("CARGO_TARGET_DIR") {
		return PathBuf::from(p);
	}
	// core-ffi crate 在 platforms/<os>/core-ffi，workspace target 默认在仓库根目录/target
	PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target")
}

fn unique_test_root(sub: &str) -> PathBuf {
	let nanos = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_nanos();

	// 获取当前线程 ID，确保并发测试绝对不会重名
	let thread_id = format!("{:?}", thread::current().id())
		.replace("ThreadId(", "")
		.replace(")", "");

	test_target_dir()
		.join("debug")
		.join("clipbridge_tests")
		.join(sub)
		// 路径格式：run_时间戳_线程ID
		.join(format!("run_{}_{}", nanos, thread_id))
}

fn cleanup_dir(p: &PathBuf) {
	if std::env::var_os("CB_TEST_KEEP").is_some() {
		// 需要保留现场排查：CB_TEST_KEEP=1 cargo test ...
		return;
	}
	// SQLite WAL / 文件句柄偶尔会延迟释放：重试几次更稳
	for _ in 0..10 {
		if !p.exists() {
			return;
		}
		if fs::remove_dir_all(p).is_ok() {
			return;
		}
		sleep(Duration::from_millis(20));
	}
}

extern "C" fn on_event(_json: *const c_char, _user: *mut c_void) {
	// 测试里先不处理事件
}

/// 事件收件箱：`cb_init` 的回调把每条事件原样存进来（B1 用它核对事件信封）。
#[derive(Default)]
struct EventCapture(std::sync::Mutex<Vec<String>>);

extern "C" fn capture_event(json: *const c_char, user: *mut c_void) {
	if user.is_null() || json.is_null() {
		return;
	}
	// SAFETY: 用例把 `&EventCapture` 作为 `user_data` 传入，并保证它活到
	// `cb_shutdown` 之后；回调只在事件泵线程上同步调用（§4.5.2）。
	let capture = unsafe { &*(user as *const EventCapture) };
	if let Ok(text) = unsafe { CStr::from_ptr(json) }.to_str() {
		capture
			.0
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
			.push(text.to_owned());
	}
}

impl EventCapture {
	/// 取走并清空已捕获的事件（保持顺序）。
	fn take(&self) -> Vec<serde_json::Value> {
		let raw = std::mem::take(
			&mut *self
				.0
				.lock()
				.unwrap_or_else(std::sync::PoisonError::into_inner),
		);
		raw.iter()
			.filter_map(|text| serde_json::from_str(text).ok())
			.collect()
	}

	/// 有界轮询：等第一条 `type == ty` 的事件（10s 上限，不靠固定 sleep 赌时序）。
	fn wait_for(&self, ty: &str) -> serde_json::Value {
		let deadline = Instant::now() + Duration::from_secs(10);
		loop {
			if let Some(event) = self
				.take()
				.into_iter()
				.find(|event| event["type"] == serde_json::json!(ty))
			{
				return event;
			}
			assert!(
				Instant::now() < deadline,
				"event {ty} did not arrive within 10s"
			);
			sleep(Duration::from_millis(10));
		}
	}
}

/// 取走并释放一条 `cb_*` 返回的字符串。
unsafe fn take_json(p: *const c_char) -> String {
	assert!(!p.is_null(), "cb_* returned a NULL pointer");
	let s = CStr::from_ptr(p).to_string_lossy().into_owned();
	cb_free_string(p);
	s
}

/// 解析一条 envelope（顺带释放内存）。
fn envelope(p: *const c_char) -> serde_json::Value {
	let json = unsafe { take_json(p) };
	serde_json::from_str(&json)
		.unwrap_or_else(|e| panic!("envelope is not valid json ({e}): {json}"))
}

/// 取 `cb_list_history` 返回的 `data.items[*].item_id`（保持返回顺序）。
fn history_item_ids(value: &serde_json::Value) -> Vec<String> {
	value["data"]["items"]
		.as_array()
		.expect("data.items should be an array")
		.iter()
		.map(|item| item["item_id"].as_str().expect("item.item_id").to_owned())
		.collect()
}

/// 断言 `cb_ingest_local_copy` 的应答是 §4.5.1 的命令应答并返回 `request_id`。
///
/// 命令语义：同步只表达「是否接受 + 请求 id」，**不再同步返回 `meta`**；条目元数据
/// 是随后由 `ITEM_META_ADDED` 事件（或历史查询）给出的。
fn ingest_request_id(v: &serde_json::Value) -> String {
	assert!(
		v["ok"].as_bool().unwrap_or(false),
		"ingest failed: {}",
		v["error"]
	);
	assert!(
		v["data"].get("meta").is_none(),
		"命令应答不得再同步返回 meta（业务结果走事件）: {v}"
	);
	let request_id = v["data"]["request_id"]
		.as_str()
		.expect("cb_ingest_local_copy must return data.request_id")
		.to_owned();
	assert_eq!(
		request_id.len(),
		36,
		"request_id must be a UUID: {request_id}"
	);
	assert_eq!(
		request_id.matches('-').count(),
		4,
		"request_id must be a UUID: {request_id}"
	);
	request_id
}

/// 有界轮询 `cb_list_history`，直到历史条目达到 `expected` 条，返回该页（**倒序**）。
///
/// ingest 是异步管道：`cb_ingest_local_copy` 返回 `request_id` 时条目通常还没落库
/// （sha256/落库/CAS 在 Core 的 CPU 槽位里跑）。这里**不用固定 `sleep` 赌时序**：
/// 每 20ms 轮询一次，最多等 2s——拿到就继续，超时才失败（并打印当时的页）。
fn wait_for_history_items(h: cb_handle, expected: usize) -> Vec<serde_json::Value> {
	let query =
		CString::new(format!(r#"{{"limit": {}}}"#, expected.max(1))).expect("no interior NUL");

	let deadline = Instant::now() + Duration::from_secs(2);
	loop {
		let v = envelope(cb_list_history(h, query.as_ptr()));
		assert!(
			v["ok"].as_bool().unwrap_or(false),
			"list_history failed while polling for {expected} item(s): {}",
			v["error"]
		);
		let items = v["data"]["items"]
			.as_array()
			.expect("data.items should be an array")
			.clone();
		if items.len() >= expected {
			return items;
		}
		assert!(
			Instant::now() < deadline,
			"history did not reach {expected} item(s) within 2s (saw {}): {v}",
			items.len()
		);
		sleep(Duration::from_millis(20));
	}
}

/// 取一页历史的 `preview.text`（按返回顺序；用来按内容核对条目的存在性）。
fn history_previews(items: &[serde_json::Value]) -> Vec<String> {
	items
		.iter()
		.map(|item| {
			item["preview"]["text"]
				.as_str()
				.expect("preview.text")
				.to_owned()
		})
		.collect()
}

fn now_ms() -> i64 {
	let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
	d.as_millis() as i64
}

fn mk_cfg_json() -> (CString, PathBuf) {
	mk_cfg_json_with_limits("ffi", "{}")
}

/// 同 [`mk_cfg_json`]，但可覆盖 `app_config.size_limits`（`{}` = 全部走默认值）。
///
/// `size_limits` 的字段在 FFI 的 `LimitsDto` 里都是可选的（缺省回落到
/// `SizeLimits::default()`），所以只需要写想改的那几个。
fn mk_cfg_json_with_limits(sub: &str, size_limits_json: &str) -> (CString, PathBuf) {
	let root = unique_test_root(sub);
	let data_dir = root.join("data");
	let cache_dir = root.join("cache");

	let cfg = format!(
		r#"{{
          "device_id":"dev-1",
          "device_name":"dev1",
          "account_uid":"acct-1",
          "account_password":"test_password",
          "disable_network":true,
          "data_dir":"{}",
          "cache_dir":"{}",
          "app_config": {{
              "size_limits": {},
              "gc_history_max_items": 1000000,
              "gc_cas_max_bytes": 1099511627776
          }}
        }}"#,
		data_dir.display().to_string().replace('\\', "\\\\"), // Windows 路径转义
		cache_dir.display().to_string().replace('\\', "\\\\"),
		size_limits_json
	);

	(CString::new(cfg).unwrap(), root)
}

/// `cb_init` 一次并校验返回结构：句柄必须是十进制字符串、非 0，且带 `instance_id`。
fn init_handle_full() -> (cb_handle, String, PathBuf) {
	let (cfg, root) = mk_cfg_json();
	let v = envelope(cb_init(cfg.as_ptr(), on_event, std::ptr::null_mut()));

	if !v["ok"].as_bool().unwrap_or(false) {
		panic!("cb_init failed: {}", v["error"]);
	}

	// §4.8.7：handle 是 u64 的十进制**字符串**（u64 超出 JSON 安全整数范围）。
	let handle_str = v["data"]["handle"]
		.as_str()
		.expect("data.handle must be a decimal string");
	let handle: cb_handle = handle_str.parse().expect("data.handle must parse as u64");
	assert_eq!(
		handle_str.parse::<u64>().expect("canonical decimal"),
		handle,
		"data.handle must be canonical decimal"
	);
	assert_ne!(handle, CB_HANDLE_INVALID, "cb_init must never return 0");

	let instance_id = v["data"]["instance_id"]
		.as_str()
		.expect("data.instance_id must be a string")
		.to_owned();
	assert_eq!(
		instance_id.len(),
		36,
		"instance_id must be a UUID: {instance_id}"
	);
	assert_eq!(instance_id.matches('-').count(), 4);
	assert!(
		v["data"]["event_seq"].as_u64().is_some(),
		"data.event_seq must be a u64"
	);

	(handle, instance_id, root)
}

fn init_handle() -> (cb_handle, PathBuf) {
	let (h, _instance_id, root) = init_handle_full();
	(h, root)
}

/// `cb_init` 一次（带自定义 `size_limits`）并返回世代句柄。
///
/// 只给需要改 `size_limits` 的用例用（硬上限是入口层同步拒绝，见
/// `ffi_ingest_hard_cap_is_rejected_synchronously`）。
fn init_handle_with_limits(sub: &str, size_limits_json: &str) -> (cb_handle, PathBuf) {
	let (cfg, root) = mk_cfg_json_with_limits(sub, size_limits_json);
	let v = envelope(cb_init(cfg.as_ptr(), on_event, std::ptr::null_mut()));
	assert!(
		v["ok"].as_bool().unwrap_or(false),
		"cb_init failed: {}",
		v["error"]
	);
	let handle: cb_handle = v["data"]["handle"]
		.as_str()
		.expect("data.handle must be a decimal string")
		.parse()
		.expect("data.handle must parse as u64");
	assert_ne!(handle, CB_HANDLE_INVALID, "cb_init must never return 0");
	(handle, root)
}

fn shutdown_handle(h: cb_handle) {
	let v = envelope(cb_shutdown(h));
	assert!(
		v["ok"].as_bool().unwrap_or(false),
		"shutdown failed: {}",
		v["error"]
	);
}

// ============================================================================
// 生命周期 / 世代句柄（§4.8.4）
// ============================================================================

#[test]
fn ffi_handle_is_generation_index_not_pointer() {
	let (h1, _id1, root1) = init_handle_full();
	// 句柄是 (index << 32) | generation；低 32 bit 是世代，恒非 0（世代从 1 开始）。
	// 这条不变量正是“句柄不是堆地址”的可验证形式：指针没有这样的编码约束。
	const GENERATION_MASK: u64 = (1 << 32) - 1;
	assert_ne!(
		h1 & GENERATION_MASK,
		0,
		"generation (low 32 bits) must never be 0: {h1}"
	);
	shutdown_handle(h1);
	cleanup_dir(&root1);

	// 释放后再 init 一次：槽位可复用，但世代必须前进 → 旧句柄永不重发。
	let (h2, _id2, root2) = init_handle_full();
	assert_ne!(h1, h2, "a released handle value must never be reissued");
	let stale = envelope(cb_get_status(h1));
	assert_eq!(stale["error"]["code"].as_str(), Some("CORE_SHUTTING_DOWN"));
	shutdown_handle(h2);
	cleanup_dir(&root2);
}

#[test]
fn ffi_invalid_and_stale_handles_are_core_shutting_down() {
	let (h, root) = init_handle();
	assert!(envelope(cb_get_status(h))["ok"].as_bool().unwrap());

	// 空句柄：CB_HANDLE_INVALID 恒非法，且绝不能解引用。
	let zero = envelope(cb_get_status(CB_HANDLE_INVALID));
	assert_eq!(zero["ok"].as_bool(), Some(false));
	assert_eq!(zero["error"]["code"].as_str(), Some("CORE_SHUTTING_DOWN"));
	assert_eq!(zero["error"]["scope"].as_str(), Some("Ffi"));

	shutdown_handle(h);

	// 失效句柄：shutdown 之后所有入口（除 cb_free_string）都是 CORE_SHUTTING_DOWN。
	let stale = envelope(cb_get_status(h));
	assert_eq!(stale["error"]["code"].as_str(), Some("CORE_SHUTTING_DOWN"));
	let stale_peers = envelope(cb_list_peers(h, std::ptr::null()));
	assert_eq!(
		stale_peers["error"]["code"].as_str(),
		Some("CORE_SHUTTING_DOWN")
	);

	cleanup_dir(&root);
}

#[test]
fn ffi_shutdown_is_idempotent() {
	let (h, root) = init_handle();

	// 第一次真正关闭；第二次（以及空句柄）返回同样的成功空 envelope。
	for attempt in 0..2 {
		let v = envelope(cb_shutdown(h));
		assert!(
			v["ok"].as_bool().unwrap_or(false),
			"shutdown attempt {attempt} must stay ok: {}",
			v["error"]
		);
		assert_eq!(
			v["data"],
			serde_json::json!({}),
			"shutdown data must be empty"
		);
	}
	let zero = envelope(cb_shutdown(CB_HANDLE_INVALID));
	assert_eq!(zero["ok"].as_bool(), Some(true));

	cleanup_dir(&root);
}

#[test]
fn ffi_instance_id_changes_between_inits() {
	let (h1, id1, root1) = init_handle_full();
	shutdown_handle(h1);
	cleanup_dir(&root1);

	let (h2, id2, root2) = init_handle_full();
	shutdown_handle(h2);
	cleanup_dir(&root2);

	assert_ne!(id1, id2, "every cb_init must mint a fresh instance_id");
}

#[test]
fn ffi_get_status_reports_instance_id_and_event_seq() {
	let (h, instance_id, root) = init_handle_full();

	let v = envelope(cb_get_status(h));
	assert!(
		v["ok"].as_bool().unwrap_or(false),
		"get_status failed: {}",
		v["error"]
	);
	assert_eq!(
		v["data"]["instance_id"].as_str(),
		Some(instance_id.as_str())
	);
	assert!(
		v["data"]["event_seq"].as_u64().is_some(),
		"get_status must expose an event_seq watermark"
	);
	assert!(v["data"]["device_id"].as_str().is_some());

	shutdown_handle(h);
	cleanup_dir(&root);
}

/// §4.8.1（B1 P0 回归）：**事件信封的 `instance_id` 必须等于 `cb_init` 的返回值**。
///
/// FFI 曾给同一个 Core 发两个 UUID（自造的给 `cb_init`，核心事件 sink 的进事件
/// 信封），外壳（`EventPumpService.cs`）一比就判定“Core 重建”并清空本地投影。
/// 这里用回调捕获一条真实事件，把 `cb_init` / `cb_get_status` / 事件信封三方对齐。
#[test]
fn ffi_event_envelope_instance_id_matches_init_and_status() {
	let capture = EventCapture::default();
	let user = &capture as *const EventCapture as *mut c_void;
	let (cfg, root) = mk_cfg_json();

	let v = envelope(cb_init(cfg.as_ptr(), capture_event, user));
	assert!(
		v["ok"].as_bool().unwrap_or(false),
		"cb_init failed: {}",
		v["error"]
	);
	let instance_id = v["data"]["instance_id"]
		.as_str()
		.expect("data.instance_id must be a string")
		.to_owned();
	let handle: cb_handle = v["data"]["handle"]
		.as_str()
		.expect("data.handle must be a decimal string")
		.parse()
		.expect("data.handle must parse as u64");
	assert_ne!(handle, CB_HANDLE_INVALID, "cb_init must never return 0");

	// `cb_get_status` 也必须报同一个 id（它曾经把真值覆盖成 FFI 的假值）。
	let status = envelope(cb_get_status(handle));
	assert_eq!(
		status["data"]["instance_id"].as_str(),
		Some(instance_id.as_str()),
		"cb_get_status 不得把核心的 instance_id 覆盖成第二个值: {status}"
	);

	// 触发一条事件：本地摄入的结算事件（异步管道）。
	let ts = now_ms();
	let snap = CString::new(format!(
		r#"{{
          "type":"ClipboardSnapshot",
          "ts_ms":{ts},
          "kind":"text",
          "share_mode":"default",
          "text":{{"utf8":"instance id probe"}}
        }}"#
	))
	.unwrap();
	let ack = envelope(cb_ingest_local_copy(handle, snap.as_ptr()));
	assert!(
		ack["ok"].as_bool().unwrap_or(false),
		"ingest failed: {}",
		ack["error"]
	);

	let event = capture.wait_for("ITEM_META_ADDED");
	assert_eq!(
		event["instance_id"].as_str(),
		Some(instance_id.as_str()),
		"事件信封的 instance_id 必须与 cb_init 返回值同源（B1）: {event}"
	);

	shutdown_handle(handle);
	cleanup_dir(&root);
}

// ============================================================================
// 废弃符号（§4.8.7）：符号保留、语义为空操作
// ============================================================================

#[test]
fn ffi_plan_local_ingest_is_deprecated_noop() {
	let (h, root) = init_handle();
	let ts = now_ms();
	let snap = CString::new(format!(
		r#"{{
          "type":"ClipboardSnapshot",
          "ts_ms":{ts},
          "kind":"text",
          "share_mode":"default",
          "text":{{"utf8":"hello"}}
        }}"#
	))
	.unwrap();

	let v = envelope(cb_plan_local_ingest(h, snap.as_ptr()));
	assert!(
		v["ok"].as_bool().unwrap_or(false),
		"deprecated entry must not fail: {}",
		v["error"]
	);
	assert_eq!(v["data"]["deprecated"].as_bool(), Some(true));

	// 无副作用：plan 不得写入任何历史记录。
	let query = CString::new(r#"{"limit": 10}"#).unwrap();
	let hist = envelope(cb_list_history(h, query.as_ptr()));
	assert!(hist["ok"].as_bool().unwrap_or(false));
	assert_eq!(
		hist["data"]["items"].as_array().expect("items array").len(),
		0,
		"deprecated plan must not write anything"
	);

	// 失效句柄仍按 §4.8.4 规则 3 返回 CORE_SHUTTING_DOWN（优先于“废弃入口不报错”）。
	let bad = envelope(cb_plan_local_ingest(CB_HANDLE_INVALID, snap.as_ptr()));
	assert_eq!(bad["error"]["code"].as_str(), Some("CORE_SHUTTING_DOWN"));

	shutdown_handle(h);
	cleanup_dir(&root);
}

#[test]
fn ffi_clear_stats_db_is_deprecated_noop() {
	let (h, root) = init_handle();

	let v = envelope(cb_clear_stats_db(h));
	assert!(
		v["ok"].as_bool().unwrap_or(false),
		"deprecated entry must not fail: {}",
		v["error"]
	);
	assert_eq!(v["data"]["deprecated"].as_bool(), Some(true));

	shutdown_handle(h);
	cleanup_dir(&root);
}

// ============================================================================
// 命令 / 查询基本路径
// ============================================================================

#[test]
fn ffi_ingest_text_smoke() {
	let (h, root) = init_handle();
	let ts = now_ms();
	let snap = CString::new(format!(
		r#"{{
          "type":"ClipboardSnapshot",
          "ts_ms":{ts},
          "kind":"text",
          "share_mode":"default",
          "text":{{"mime":"text/plain","utf8":"hello"}}
        }}"#
	))
	.unwrap();

	let v = envelope(cb_ingest_local_copy(h, snap.as_ptr()));
	// 命令语义（§4.5.1）：同步应答只有 request_id，不再同步返回 meta。
	let request_id = ingest_request_id(&v);
	assert!(!request_id.is_empty(), "request_id must not be empty");

	// 业务结果走事件：异步管道最终会把这条 text 落库，历史里能查到它。
	let items = wait_for_history_items(h, 1);
	assert_eq!(items[0]["kind"].as_str(), Some("text"));
	assert_eq!(items[0]["preview"]["text"].as_str(), Some("hello"));

	shutdown_handle(h);
	cleanup_dir(&root);
}

/// §4.8.6 A：超硬上限是**入口层同步失败**，不是异步受理。
///
/// 契约（由 `Core::submit_local_ingest` 保证，cb_core 侧另有
/// `ingest_hard_cap_is_rejected_at_the_boundary_without_events` 覆盖）：
/// - 命令应答是失败 envelope，**没有** `data.request_id`（边界在投递前就返回了）；
/// - `error.code` 是 §4.7.1 的 `CONTENT_TOO_LARGE`（不是兜底的 `INTERNAL_ERROR`）——
///   `cb_core_ffi::errors` 的投影表负责把 Core 的私有 `IngestError` 码带到 C ABI；
/// - **不投递**，因此不会有 `ITEM_META_ADDED` / `INGEST_REJECTED` 结算事件——
///   这里用「历史始终为空」验证没有落库（有界轮询，不是 `sleep` 赌时序）。
#[test]
fn ffi_ingest_hard_cap_is_rejected_synchronously() {
	let (h, root) = init_handle_with_limits("ffi_hard_cap", r#"{"hard_text_bytes": 16}"#);
	let ts = now_ms();
	let snap = CString::new(format!(
		r#"{{
          "type":"ClipboardSnapshot",
          "ts_ms":{ts},
          "kind":"text",
          "share_mode":"default",
          "text":{{"utf8":"{}"}}
        }}"#,
		"x".repeat(17)
	))
	.unwrap();

	let v = envelope(cb_ingest_local_copy(h, snap.as_ptr()));
	assert_eq!(
		v["ok"].as_bool(),
		Some(false),
		"硬上限必须在入口层同步失败: {v}"
	);
	// 不投递 ⇒ 没有成功载荷（request_id 在硬上限校验之后才生成）。
	assert!(
		v["data"].is_null(),
		"被入口层拒绝的命令不得返回成功载荷: {v}"
	);
	// §4.7.1 / 头文件都承诺「本机 snapshot 超硬上限 → CONTENT_TOO_LARGE」。
	assert_eq!(
		v["error"]["code"].as_str(),
		Some("CONTENT_TOO_LARGE"),
		"硬上限必须在 C ABI 上发稳定码 CONTENT_TOO_LARGE（不是 INTERNAL_ERROR）: {v}"
	);
	// 辅助断言：错误消息保留原始上下文（含同一稳定码），便于日志排查。
	let message = v["error"]["message"]
		.as_str()
		.expect("error.message must be a string");
	assert!(
		message.contains("CONTENT_TOO_LARGE"),
		"错误消息应保留稳定码上下文: {message}"
	);

	// 不投递 ⇒ 历史永远为空：有界窗口内反复确认，而不是等一个 sleep 再断言。
	let query = CString::new(r#"{"limit": 10}"#).unwrap();
	let deadline = Instant::now() + Duration::from_millis(200);
	loop {
		let hist = envelope(cb_list_history(h, query.as_ptr()));
		assert!(
			hist["ok"].as_bool().unwrap_or(false),
			"list_history failed: {}",
			hist["error"]
		);
		assert_eq!(
			hist["data"]["items"].as_array().map(Vec::len),
			Some(0),
			"被入口层拒绝的命令不投递，不得有任何条目落库: {hist}"
		);
		if Instant::now() >= deadline {
			break;
		}
		sleep(Duration::from_millis(20));
	}

	shutdown_handle(h);
	cleanup_dir(&root);
}

#[test]
fn ffi_ingest_file_list_meta() {
	let (h, root) = init_handle();
	let ts = now_ms();
	let snap = CString::new(format!(
		r#"{{
          "type":"ClipboardSnapshot",
          "ts_ms":{ts},
          "kind":"file_list",
          "share_mode":"default",
          "files":[
            {{"rel_name":"a.txt","size_bytes":100,"sha256":null}},
            {{"rel_name":"b.bin","size_bytes":200,"sha256":null}}
          ]
        }}"#
	))
	.unwrap();

	let v = envelope(cb_ingest_local_copy(h, snap.as_ptr()));
	let _request_id = ingest_request_id(&v);

	// 元数据不再随命令应答同步返回：从历史里取（异步管道落库后可见）。
	let items = wait_for_history_items(h, 1);
	assert_eq!(items[0]["kind"].as_str(), Some("file_list"));
	assert_eq!(items[0]["size_bytes"].as_i64(), Some(300));
	assert_eq!(items[0]["preview"]["file_count"].as_u64(), Some(2));

	shutdown_handle(h);
	cleanup_dir(&root);
}

#[test]
fn ffi_list_history_and_get_item() {
	let (h, root) = init_handle();
	let ts = now_ms();

	// 1. 先投递一条数据（命令只返回 request_id，落库是异步的）
	let snap = CString::new(format!(
		r#"{{
          "type":"ClipboardSnapshot",
          "ts_ms":{ts},
          "kind":"text",
          "share_mode":"default",
          "text":{{"utf8":"history_test_item"}}
        }}"#
	))
	.unwrap();

	let v_ingest = envelope(cb_ingest_local_copy(h, snap.as_ptr()));
	let _request_id = ingest_request_id(&v_ingest);

	// 1b. 有界轮询历史拿到 item_id（异步落库完成后才可见）。
	let persisted = wait_for_history_items(h, 1);
	let item_id = persisted[0]["item_id"]
		.as_str()
		.expect("item.item_id")
		.to_owned();
	assert_eq!(persisted[0]["preview"]["text"], "history_test_item");

	// 2. cb_list_history 返回头文件声明的分页结构 {items, deleted, next_seq, has_more}
	let query = CString::new(r#"{"limit": 10}"#).unwrap();
	let v_list = envelope(cb_list_history(h, query.as_ptr()));
	assert!(
		v_list["ok"].as_bool().unwrap_or(false),
		"list_history failed: {}",
		v_list["error"]
	);
	let items = v_list["data"]["items"]
		.as_array()
		.expect("data.items should be an array");
	assert!(!items.is_empty(), "history should not be empty");
	assert_eq!(items[0]["item_id"], item_id, "first item should match");
	assert_eq!(
		v_list["data"]["next_seq"].as_i64(),
		Some(1),
		"首拉必须带 change_seq 水位（next_seq）"
	);
	assert_eq!(v_list["data"]["has_more"].as_bool(), Some(false));
	assert!(
		v_list["data"]["deleted"].as_array().is_some(),
		"分页结果必须带 deleted 数组"
	);
	assert!(
		v_list["data"].get("prev_seq").is_some(),
		"分页结果必须带 prev_seq 字段（number|null）"
	);

	// 3. cb_get_item_meta：支持裸 JSON 字符串
	let id_json = CString::new(serde_json::to_string(&item_id).unwrap()).unwrap();
	let v_get = envelope(cb_get_item_meta(h, id_json.as_ptr()));
	assert!(
		v_get["ok"].as_bool().unwrap_or(false),
		"get_item_meta failed"
	);
	assert_eq!(v_get["data"]["item_id"], item_id);
	assert_eq!(v_get["data"]["preview"]["text"], "history_test_item");

	// 4. 不存在的条目 → ITEM_NOT_FOUND（§4.7.1）
	let missing = CString::new(r#""no-such-item""#).unwrap();
	let v_missing = envelope(cb_get_item_meta(h, missing.as_ptr()));
	assert_eq!(v_missing["error"]["code"].as_str(), Some("ITEM_NOT_FOUND"));

	shutdown_handle(h);
	cleanup_dir(&root);
}

#[test]
fn ffi_after_seq_is_wired_to_core_incremental_queries() {
	let (h, root) = init_handle();
	let ts = now_ms();

	// 三条历史（history_id = 1..=3；升序由 Core 保证）。
	// 命令是异步投递的：job 的完成顺序不保证等于调用顺序，所以 item_id 只能
	// 从历史里按 history_id 取，不能从命令应答里同步拿。
	for text in ["first", "second", "third"] {
		let snap = CString::new(format!(
			r#"{{
              "type":"ClipboardSnapshot",
              "ts_ms":{ts},
              "kind":"text",
              "share_mode":"default",
              "text":{{"utf8":"{text}"}}
            }}"#
		))
		.unwrap();
		let v = envelope(cb_ingest_local_copy(h, snap.as_ptr()));
		assert!(
			v["ok"].as_bool().unwrap_or(false),
			"ingest({text}) failed: {}",
			v["error"]
		);
		// 每次投递都必须拿到一条独立的 request_id（壳靠它与结算事件配对）。
		let _request_id = ingest_request_id(&v);
	}

	// 有界轮询等到三条都落库；首拉是**倒序**页，反过来即 history_id 升序。
	let mut items = wait_for_history_items(h, 3);
	assert_eq!(items.len(), 3, "首拉应返回全部三条历史");
	let mut previews = history_previews(&items);
	previews.sort();
	assert_eq!(
		previews,
		vec!["first".to_owned(), "second".to_owned(), "third".to_owned()],
		"三条命令都必须落库（异步完成顺序不影响内容集合）"
	);
	items.reverse();
	let item_ids: Vec<String> = items
		.iter()
		.map(|item| item["item_id"].as_str().expect("item_id").to_owned())
		.collect();

	// ① 首拉：after_seq 缺省 → 最新一页 + next_seq = MAX(history_id) = 3。
	let first = CString::new(r#"{"limit": 10}"#).unwrap();
	let v_first = envelope(cb_list_history(h, first.as_ptr()));
	assert!(
		v_first["ok"].as_bool().unwrap_or(false),
		"list_history(first) failed: {}",
		v_first["error"]
	);
	assert_eq!(
		v_first["data"]["items"]
			.as_array()
			.expect("data.items array")
			.len(),
		3
	);
	assert_eq!(v_first["data"]["next_seq"].as_i64(), Some(3));
	assert_eq!(v_first["data"]["has_more"].as_bool(), Some(false));
	// A5：`prev_seq` 字段恒存在；首拉没有更旧行时是 null（不是省略字段）。
	assert!(v_first["data"].get("prev_seq").is_some());
	assert!(v_first["data"]["prev_seq"].is_null());
	assert_eq!(
		v_first["data"]["deleted"]
			.as_array()
			.expect("data.deleted array")
			.len(),
		0
	);

	// `after_seq = 0` 与缺省同义（首拉），走的是同一个 Core 入口。
	let zero = CString::new(r#"{"after_seq": 0, "limit": 10}"#).unwrap();
	let v_zero = envelope(cb_list_history(h, zero.as_ptr()));
	assert_eq!(v_zero["data"]["next_seq"], v_first["data"]["next_seq"]);

	// ② 增量：after_seq=1 只返回 history_id > 1 的项（第 2、3 条）。
	let delta = CString::new(r#"{"after_seq": 1, "limit": 10}"#).unwrap();
	let v_delta = envelope(cb_list_history(h, delta.as_ptr()));
	assert!(
		v_delta["ok"].as_bool().unwrap_or(false),
		"list_history(after_seq=1) failed: {}",
		v_delta["error"]
	);
	let delta_ids: Vec<&str> = v_delta["data"]["items"]
		.as_array()
		.expect("data.items array")
		.iter()
		.map(|item| item["item_id"].as_str().expect("item_id"))
		.collect();
	assert_eq!(
		delta_ids,
		vec![item_ids[1].as_str(), item_ids[2].as_str()],
		"增量拉只返回 > after_seq 的项"
	);
	assert_eq!(v_delta["data"]["next_seq"].as_i64(), Some(3));
	// 增量方向的 `prev_seq` 恒为 null（浏览游标只在浏览/首拉方向给）。
	assert!(v_delta["data"]["prev_seq"].is_null());

	// 已追平水位：没有新行，next_seq 保持 after_seq，不推进。
	let caught_up = CString::new(r#"{"after_seq": 3, "limit": 10}"#).unwrap();
	let v_caught_up = envelope(cb_list_history(h, caught_up.as_ptr()));
	assert_eq!(
		v_caught_up["data"]["items"]
			.as_array()
			.expect("data.items array")
			.len(),
		0
	);
	assert_eq!(v_caught_up["data"]["next_seq"].as_i64(), Some(3));

	// ③ 软删除出现在 deleted（且不再出现在 items）。
	let del = CString::new(serde_json::to_string(&item_ids[1]).unwrap()).unwrap();
	let v_del = envelope(cb_delete_item_local(h, del.as_ptr()));
	assert!(
		v_del["ok"].as_bool().unwrap_or(false),
		"delete_item_local failed: {}",
		v_del["error"]
	);

	let v_after_del = envelope(cb_list_history(h, first.as_ptr()));
	let deleted: Vec<&str> = v_after_del["data"]["deleted"]
		.as_array()
		.expect("data.deleted array")
		.iter()
		.map(|id| id.as_str().expect("deleted item id"))
		.collect();
	assert_eq!(deleted, vec![item_ids[1].as_str()]);
	let remaining: Vec<&str> = v_after_del["data"]["items"]
		.as_array()
		.expect("data.items array")
		.iter()
		.map(|item| item["item_id"].as_str().expect("item_id"))
		.collect();
	// A4：首拉是**倒序**页（契约 §4.5.4），软删后 remaining 按 history_id 倒序。
	assert_eq!(
		remaining,
		vec![item_ids[2].as_str(), item_ids[0].as_str()],
		"软删项不得出现在 items（且浏览页保持倒序）"
	);

	// 增量拉同样能看到软删：after_seq=1 覆盖第 2、3 两行。
	let v_delta_del = envelope(cb_list_history(h, delta.as_ptr()));
	assert_eq!(
		v_delta_del["data"]["deleted"]
			.as_array()
			.expect("data.deleted array")
			.len(),
		1
	);

	// ④ 非法 query_json → INVALID_MESSAGE（history / peers 都要）。
	let broken = CString::new("{").unwrap();
	let v_hist_broken = envelope(cb_list_history(h, broken.as_ptr()));
	assert_eq!(
		v_hist_broken["error"]["code"].as_str(),
		Some("INVALID_MESSAGE")
	);

	// after_seq 超出 history_id（SQLite i64）可表示范围：显式失败，不静默截断。
	let overflow = CString::new(r#"{"after_seq": 18446744073709551615, "limit": 10}"#).unwrap();
	let v_overflow = envelope(cb_list_history(h, overflow.as_ptr()));
	assert_eq!(
		v_overflow["error"]["code"].as_str(),
		Some("INVALID_MESSAGE"),
		"after_seq 超出 i64 范围必须显式失败: {v_overflow}"
	);

	// cb_list_peers：after_seq 已接线（不再返回 PROTOCOL_MISMATCH），data 是头文件
	// 声明的 {peers, next_seq}（NULL / {} 等同首拉）。
	let peers_null = envelope(cb_list_peers(h, std::ptr::null()));
	assert!(
		peers_null["ok"].as_bool().unwrap_or(false),
		"null query must be accepted: {}",
		peers_null["error"]
	);
	assert!(
		peers_null["data"]["peers"].as_array().is_some(),
		"data.peers must be an array: {}",
		peers_null["data"]
	);
	assert!(
		peers_null["data"]["next_seq"].as_u64().is_some(),
		"data.next_seq must be a u64: {}",
		peers_null["data"]
	);

	let peers_seq = CString::new(r#"{"after_seq": 7}"#).unwrap();
	let v_peers_seq = envelope(cb_list_peers(h, peers_seq.as_ptr()));
	assert!(
		v_peers_seq["ok"].as_bool().unwrap_or(false),
		"after_seq must be wired for peers: {}",
		v_peers_seq["error"]
	);
	assert_eq!(
		v_peers_seq["data"]["peers"]
			.as_array()
			.expect("data.peers array")
			.len(),
		0,
		"没有设备时增量拉返回空数组"
	);

	let v_peers_broken = envelope(cb_list_peers(h, broken.as_ptr()));
	assert_eq!(
		v_peers_broken["error"]["code"].as_str(),
		Some("INVALID_MESSAGE")
	);

	shutdown_handle(h);
	cleanup_dir(&root);
}

#[test]
fn ffi_before_seq_pages_older_rows_and_moves_prev_seq() {
	let (h, root) = init_handle();
	let ts = now_ms();

	// 五条历史（history_id = 1..=5，插入顺序即 id 顺序）。
	// ingest 是异步投递：job 完成顺序不保证等于调用顺序，因此先从历史里按
	// history_id 取 id（有界轮询），再用它们验证 keyset 分页契约。
	for text in ["h1", "h2", "h3", "h4", "h5"] {
		let snap = CString::new(format!(
			r#"{{
              "type":"ClipboardSnapshot",
              "ts_ms":{ts},
              "kind":"text",
              "share_mode":"default",
              "text":{{"utf8":"{text}"}}
            }}"#
		))
		.unwrap();
		let v = envelope(cb_ingest_local_copy(h, snap.as_ptr()));
		assert!(
			v["ok"].as_bool().unwrap_or(false),
			"ingest({text}) failed: {}",
			v["error"]
		);
		let _request_id = ingest_request_id(&v);
	}

	// 等到五条全部落库；首拉是**倒序**页，反过来即 history_id 升序（插入序）。
	let mut items = wait_for_history_items(h, 5);
	assert_eq!(items.len(), 5, "首拉应返回全部五条历史");
	let mut previews = history_previews(&items);
	previews.sort();
	assert_eq!(
		previews,
		vec![
			"h1".to_owned(),
			"h2".to_owned(),
			"h3".to_owned(),
			"h4".to_owned(),
			"h5".to_owned()
		],
		"五条命令都必须落库（异步完成顺序不影响内容集合）"
	);
	items.reverse();
	let item_ids: Vec<String> = items
		.iter()
		.map(|item| item["item_id"].as_str().expect("item_id").to_owned())
		.collect();

	// ① 首拉（limit=2）：最新一页、倒序；还有更旧行 → prev_seq = 本页最小 id（4）。
	let page1 = CString::new(r#"{"limit": 2}"#).unwrap();
	let v_page1 = envelope(cb_list_history(h, page1.as_ptr()));
	assert!(
		v_page1["ok"].as_bool().unwrap_or(false),
		"list_history(first) failed: {}",
		v_page1["error"]
	);
	assert_eq!(
		history_item_ids(&v_page1),
		vec![item_ids[4].clone(), item_ids[3].clone()],
		"首拉是最新一页且倒序"
	);
	assert_eq!(v_page1["data"]["next_seq"].as_i64(), Some(5));
	assert_eq!(
		v_page1["data"]["prev_seq"].as_i64(),
		Some(4),
		"prev_seq = 本页最小 history_id（下一次 before_seq）"
	);
	assert!(
		v_page1["data"]["prev_seq"].is_number(),
		"prev_seq 是 number|null，不是可选/省略字段"
	);
	assert_eq!(v_page1["data"]["has_more"].as_bool(), Some(true));

	// ② before_seq = prev_seq → 更旧的倒序一页；prev_seq 前移，next_seq 不被推低。
	let page2 = CString::new(r#"{"before_seq": 4, "limit": 2}"#).unwrap();
	let v_page2 = envelope(cb_list_history(h, page2.as_ptr()));
	assert!(
		v_page2["ok"].as_bool().unwrap_or(false),
		"list_history(before_seq=4) failed: {}",
		v_page2["error"]
	);
	assert_eq!(
		history_item_ids(&v_page2),
		vec![item_ids[2].clone(), item_ids[1].clone()],
		"浏览页是倒序"
	);
	assert_eq!(
		v_page2["data"]["prev_seq"].as_i64(),
		Some(2),
		"prev_seq 前移到本页最小 id"
	);
	assert_eq!(v_page2["data"]["has_more"].as_bool(), Some(true));
	assert_eq!(
		v_page2["data"]["next_seq"].as_i64(),
		Some(5),
		"浏览页不得把增量水位推低"
	);

	// 最后一页：没有更旧行 → has_more=false、prev_seq=null（字段仍在）。
	let page3 = CString::new(r#"{"before_seq": 2, "limit": 2}"#).unwrap();
	let v_page3 = envelope(cb_list_history(h, page3.as_ptr()));
	assert_eq!(history_item_ids(&v_page3), vec![item_ids[0].clone()]);
	assert_eq!(v_page3["data"]["has_more"].as_bool(), Some(false));
	assert!(
		v_page3["data"]["prev_seq"].is_null(),
		"没有更旧行时 prev_seq 为 null"
	);
	assert!(
		v_page3["data"].get("prev_seq").is_some(),
		"prev_seq 字段恒存在（null 不是省略）"
	);

	// 三页拼起来正好覆盖全部历史：无重复、无遗漏（keyset 契约）。
	let mut paged: Vec<String> = Vec::new();
	paged.extend(history_item_ids(&v_page1));
	paged.extend(history_item_ids(&v_page2));
	paged.extend(history_item_ids(&v_page3));
	let mut expected = item_ids.clone();
	expected.reverse();
	assert_eq!(
		paged, expected,
		"首拉 + 两次 before_seq 必须无重复地覆盖全部历史"
	);

	// 早于最旧一行：空页（不是错误），游标为 null。
	let too_old = CString::new(r#"{"before_seq": 1, "limit": 2}"#).unwrap();
	let v_too_old = envelope(cb_list_history(h, too_old.as_ptr()));
	assert!(
		v_too_old["ok"].as_bool().unwrap_or(false),
		"before_seq 早于最旧行应为空页（不是错误）: {}",
		v_too_old["error"]
	);
	assert!(history_item_ids(&v_too_old).is_empty());
	assert_eq!(v_too_old["data"]["has_more"].as_bool(), Some(false));
	assert!(v_too_old["data"]["prev_seq"].is_null());

	// ③ 两个游标同时给（都非 0）→ INVALID_MESSAGE，文案说清互斥。
	let both = CString::new(r#"{"after_seq": 1, "before_seq": 3}"#).unwrap();
	let v_both = envelope(cb_list_history(h, both.as_ptr()));
	assert_eq!(
		v_both["error"]["code"].as_str(),
		Some("INVALID_MESSAGE"),
		"after_seq + before_seq 同时给必须失败: {v_both}"
	);
	let message = v_both["error"]["message"]
		.as_str()
		.expect("error.message must be a string");
	assert!(
		message.contains("mutually exclusive"),
		"互斥文案必须说清两个参数互斥: {message}"
	);
	assert!(
		message.contains("after_seq") && message.contains("before_seq"),
		"互斥文案必须点名两个字段: {message}"
	);

	// `after_seq = 0` 是“未指定”，与 before_seq 组合不算同时给（A4 归一化口径）。
	let zero_after = CString::new(r#"{"after_seq": 0, "before_seq": 4, "limit": 2}"#).unwrap();
	let v_zero_after = envelope(cb_list_history(h, zero_after.as_ptr()));
	assert!(
		v_zero_after["ok"].as_bool().unwrap_or(false),
		"after_seq=0 + before_seq 不应判互斥: {}",
		v_zero_after["error"]
	);
	assert_eq!(
		history_item_ids(&v_zero_after),
		vec![item_ids[2].clone(), item_ids[1].clone()]
	);

	// before_seq 与 after_seq 同一套范围校验：超出 i64 → INVALID_MESSAGE，不截断。
	let before_overflow =
		CString::new(r#"{"before_seq": 18446744073709551615, "limit": 2}"#).unwrap();
	let v_before_overflow = envelope(cb_list_history(h, before_overflow.as_ptr()));
	assert_eq!(
		v_before_overflow["error"]["code"].as_str(),
		Some("INVALID_MESSAGE"),
		"before_seq 超出 i64 范围必须显式失败: {v_before_overflow}"
	);

	// ④ 非法 query_json（before_seq 的 DTO 路径）→ INVALID_MESSAGE。
	let broken = CString::new("{\"before_seq\":").unwrap();
	let v_broken = envelope(cb_list_history(h, broken.as_ptr()));
	assert_eq!(v_broken["error"]["code"].as_str(), Some("INVALID_MESSAGE"));

	shutdown_handle(h);
	cleanup_dir(&root);
}

#[test]
fn ffi_run_gc_accepts_known_reasons_and_rejects_unknown() {
	let (h, root) = init_handle();

	for reason in [r#""Manual""#, r#""CacheLimit""#, r#""HistoryLimit""#] {
		let c = CString::new(reason).unwrap();
		let v = envelope(cb_run_gc(h, c.as_ptr()));
		assert!(
			v["ok"].as_bool().unwrap_or(false),
			"run_gc({reason}) failed: {}",
			v["error"]
		);
		assert_eq!(v["data"]["accepted"].as_bool(), Some(true));
	}

	// NULL 视为 Manual
	let v_null = envelope(cb_run_gc(h, std::ptr::null()));
	assert!(v_null["ok"].as_bool().unwrap());

	// 未知 reason → INVALID_MESSAGE（不透传给 Core）
	let bad = CString::new(r#""Whatever""#).unwrap();
	let v_bad = envelope(cb_run_gc(h, bad.as_ptr()));
	assert_eq!(v_bad["error"]["code"].as_str(), Some("INVALID_MESSAGE"));

	shutdown_handle(h);
	cleanup_dir(&root);
}

#[test]
fn ffi_clear_core_db_succeeds() {
	let (h, root) = init_handle();

	// t31 起 cb_core 暴露了 Core::clear_core_db()（走 StoreHandle::run_write），
	// FFI 入口改为真实调用，不再返回 PROTOCOL_MISMATCH。
	let v = envelope(cb_clear_core_db(h));
	assert_eq!(
		v["ok"].as_bool(),
		Some(true),
		"cb_clear_core_db 现在应成功: {v}"
	);

	shutdown_handle(h);
	cleanup_dir(&root);
}

#[test]
fn ffi_logs_write_then_query_latest() {
	let (h, root) = init_handle();

	let component = CString::new("System").unwrap();
	let category = CString::new("Test").unwrap();
	let message_en = CString::new("hello from the ffi test").unwrap();
	let message_zh_cn = CString::new("来自 FFI 测试").unwrap();

	let mut out_id: i64 = -1;
	let rc = cb_logs_write(
		h,
		1,
		component.as_ptr(),
		category.as_ptr(),
		message_en.as_ptr(),
		message_zh_cn.as_ptr(),
		std::ptr::null(),
		std::ptr::null(),
		0,
		&mut out_id,
	);
	assert_eq!(rc, 0, "cb_logs_write must return 0 on success");
	assert!(out_id > 0, "out_id must be the new row id, got {out_id}");

	let mut out_json: *const c_char = std::ptr::null();
	let rc = cb_logs_query_latest(h, 0, std::ptr::null(), 10, std::ptr::null(), &mut out_json);
	assert_eq!(rc, 0, "cb_logs_query_latest must return 0 on success");
	let v = envelope(out_json);
	assert!(
		v["ok"].as_bool().unwrap_or(false),
		"query failed: {}",
		v["error"]
	);
	let entries = v["data"].as_array().expect("data should be an array");
	assert!(
		!entries.is_empty(),
		"the log we just wrote must be readable"
	);

	// 日志入口同样受世代句柄保护。
	let mut bad_json: *const c_char = std::ptr::null();
	let rc = cb_logs_query_latest(
		CB_HANDLE_INVALID,
		0,
		std::ptr::null(),
		10,
		std::ptr::null(),
		&mut bad_json,
	);
	assert_ne!(rc, 0, "invalid handle must fail");
	let v_bad = envelope(bad_json);
	assert_eq!(v_bad["error"]["code"].as_str(), Some("CORE_SHUTTING_DOWN"));

	shutdown_handle(h);
	cleanup_dir(&root);
}
