#![allow(clippy::disallowed_methods)] // 测试用 SystemTime::now 生成唯一临时目录与时间戳

//! §4.8.7 全符号冒烟：**逐个调用**全部 34 个 `CB_API` 导出，验证「有返回、可解析、无 panic、字符串能释放」。
//!
//! 目的不是替代针对性的行为测试（`ffi.rs` 已覆盖语义），而是保证**没有一个符号是"写了但从未被跑过"**：
//! 日志族、统计、备份、清库等入口都在这里被真实调用一次。
//!
//! 约定：
//! - 每个 `const char*` 返回都必须能解析成 envelope 且含布尔 `ok`；解析后立即 `cb_free_string`（漏释放会在这里暴露为崩溃/泄漏）。
//! - `int` 返回的日志族必须返回 0，并通过出参拿到可解析的 JSON。
//! - 对语义上可能合法的失败（如未知 item 的 `ensure_content_cached`），断言的是**错误结构合规**（`error.code` 是非空字符串），不是"必须成功"。

use super::super::*;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn test_target_dir() -> PathBuf {
	if let Some(p) = std::env::var_os("CARGO_TARGET_DIR") {
		return PathBuf::from(p);
	}
	PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target")
}

fn unique_test_root() -> PathBuf {
	let nanos = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_nanos();
	let thread_id = format!("{:?}", std::thread::current().id())
		.replace("ThreadId(", "")
		.replace(")", "");
	test_target_dir()
		.join("debug")
		.join("clipbridge_tests")
		.join("all_symbols")
		.join(format!("run_{nanos}_{thread_id}"))
}

fn cleanup_dir(p: &PathBuf) {
	if std::env::var_os("CB_TEST_KEEP").is_some() {
		return;
	}
	for _ in 0..10 {
		if !p.exists() || std::fs::remove_dir_all(p).is_ok() {
			return;
		}
		std::thread::sleep(std::time::Duration::from_millis(20));
	}
}

extern "C" fn on_event(_json: *const c_char, _user: *mut c_void) {}

/// 取走并释放一条 `cb_*` 返回的字符串（**每个返回值都必须走这里**，否则就是泄漏）。
fn take_json(p: *const c_char) -> String {
	assert!(!p.is_null(), "cb_* returned a NULL pointer");
	let s = unsafe { CStr::from_ptr(p).to_string_lossy().into_owned() };
	cb_free_string(p);
	s
}

fn envelope(p: *const c_char) -> serde_json::Value {
	let json = take_json(p);
	serde_json::from_str(&json)
		.unwrap_or_else(|e| panic!("envelope is not valid json ({e}): {json}"))
}

/// 断言 envelope 结构合规；返回 `ok` 值。
fn check_envelope(v: &serde_json::Value, what: &str) -> bool {
	let ok = v["ok"]
		.as_bool()
		.unwrap_or_else(|| panic!("{what}: envelope must have boolean `ok`: {v}"));
	if !ok {
		let code = v["error"]["code"].as_str().unwrap_or_default();
		assert!(
			!code.is_empty(),
			"{what}: failed envelope must carry a non-empty error.code: {v}"
		);
	}
	ok
}

fn expect_ok(v: &serde_json::Value, what: &str) {
	assert!(
		check_envelope(v, what),
		"{what}: expected ok=true, got: {v}"
	);
}

fn cstr(s: &str) -> CString {
	CString::new(s).expect("no interior NUL")
}

/// 有界轮询 `cb_list_history`，直到出现第一条历史，返回它的 `item_id`。
///
/// `cb_ingest_local_copy` 是**投递式命令**（§4.5.1）：同步应答只有 `request_id`，
/// 元数据要等 Core 的异步管道落库后才会出现在历史里。所以这里用「每 20ms 轮询一次、
/// 2s 截止」而不是固定 `sleep` 赌时序——机器忙时 5ms 可能不够，而空等 2s 又只是
/// 白白拖慢测试。
fn wait_for_first_item_id(handle: cb_handle) -> String {
	let query = cstr("{\"limit\": 10}");
	let deadline = Instant::now() + Duration::from_secs(2);
	loop {
		let v = envelope(cb_list_history(handle, query.as_ptr()));
		expect_ok(&v, "cb_list_history(poll)");
		if let Some(id) = v["data"]["items"]
			.as_array()
			.and_then(|items| items.first())
			.and_then(|item| item["item_id"].as_str())
		{
			return id.to_owned();
		}
		assert!(
			Instant::now() < deadline,
			"async ingest must persist within 2s: {v}"
		);
		std::thread::sleep(Duration::from_millis(20));
	}
}

#[test]
fn all_exported_symbols_are_callable() {
	let mut called: Vec<&'static str> = Vec::new();

	// ── 1. cb_get_ffi_version（出参风格）─────────────────────────────────────
	let mut major: u32 = 0;
	let mut minor: u32 = 0;
	cb_get_ffi_version(&mut major, &mut minor);
	assert!(major > 0, "ffi major version must be > 0 (got {major})");
	called.push("cb_get_ffi_version");

	// ── 2. cb_init ──────────────────────────────────────────────────────────
	let root = unique_test_root();
	let cfg = cstr(&format!(
		r#"{{"device_id":"dev-1","device_name":"dev1","account_uid":"acct-1",
            "account_password":"test_password","disable_network":true,
            "data_dir":"{}","cache_dir":"{}",
            "app_config":{{"gc_history_max_items":1000000,"gc_cas_max_bytes":1099511627776}}}}"#,
		root.join("data")
			.display()
			.to_string()
			.replace('\\', "\\\\"),
		root.join("cache")
			.display()
			.to_string()
			.replace('\\', "\\\\")
	));
	let v = envelope(cb_init(cfg.as_ptr(), on_event, std::ptr::null_mut()));
	expect_ok(&v, "cb_init");
	let handle: cb_handle = v["data"]["handle"]
		.as_str()
		.expect("data.handle must be a decimal string")
		.parse()
		.expect("data.handle must parse");
	assert_ne!(handle, CB_HANDLE_INVALID);
	called.push("cb_init");

	let now = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.unwrap()
		.as_millis() as i64;

	// ── 3. cb_ingest_local_copy ─────────────────────────────────────────────
	let snap = cstr(&format!(
		r#"{{"type":"ClipboardSnapshot","ts_ms":{now},"kind":"text",
            "share_mode":"default","text":{{"utf8":"hello all-symbols"}}}}"#
	));
	let v = envelope(cb_ingest_local_copy(handle, snap.as_ptr()));
	expect_ok(&v, "cb_ingest_local_copy");
	// §4.5.1 命令语义：同步只返回 request_id（不再同步返回 meta）；业务结果
	// （ITEM_META_ADDED / INGEST_REJECTED）走事件，item_id 从历史里取。
	let request_id = v["data"]["request_id"]
		.as_str()
		.expect("cb_ingest_local_copy must return data.request_id");
	assert_eq!(
		request_id.len(),
		36,
		"request_id must be a UUID: {request_id}"
	);
	assert_eq!(request_id.matches('-').count(), 4);
	called.push("cb_ingest_local_copy");

	// ── 4. cb_list_history（首拉）───────────────────────────────────────────
	let empty = cstr("{}");
	let v = envelope(cb_list_history(handle, empty.as_ptr()));
	expect_ok(&v, "cb_list_history");
	assert!(
		v["data"]["next_seq"].as_u64().is_some(),
		"list_history must carry next_seq"
	);
	called.push("cb_list_history");

	// ingest 是异步落库：有界轮询拿到 item_id（下面 get_item_meta / delete_* 要用）。
	let item_id = wait_for_first_item_id(handle);
	assert!(!item_id.is_empty(), "history item_id must not be empty");

	// ── 5. cb_list_peers ────────────────────────────────────────────────────
	let v = envelope(cb_list_peers(handle, empty.as_ptr()));
	expect_ok(&v, "cb_list_peers");
	assert!(
		v["data"]["peers"].is_array(),
		"list_peers must carry peers array"
	);
	called.push("cb_list_peers");

	// ── 6. cb_get_status ────────────────────────────────────────────────────
	let v = envelope(cb_get_status(handle));
	expect_ok(&v, "cb_get_status");
	assert!(
		!v["data"]["instance_id"]
			.as_str()
			.unwrap_or_default()
			.is_empty(),
		"status must carry instance_id"
	);
	called.push("cb_get_status");

	// ── 7-9. 三个统计查询 ───────────────────────────────────────────────────
	for (name, f) in [
		(
			"cb_query_cache_stats",
			cb_query_cache_stats as extern "C" fn(cb_handle, *const c_char) -> *const c_char,
		),
		("cb_query_net_stats", cb_query_net_stats),
		("cb_query_activity_stats", cb_query_activity_stats),
	] {
		let v = envelope(f(handle, empty.as_ptr()));
		expect_ok(&v, name);
		called.push(name);
	}

	// ── 10-12. item 相关（用上面轮询到的 item_id）─────────────────────────────
	let item_id = item_id.as_str();
	let j = cstr(&serde_json::to_string(item_id).unwrap());
	let v = envelope(cb_get_item_meta(handle, j.as_ptr()));
	expect_ok(&v, "cb_get_item_meta");
	called.push("cb_get_item_meta");

	// ensure_content_cached：文本条目可能没有内容缓存 → 允许失败，但结构必须合规。
	let req = cstr(&serde_json::json!({ "item_id": item_id }).to_string());
	let v = envelope(cb_ensure_content_cached(handle, req.as_ptr()));
	check_envelope(&v, "cb_ensure_content_cached");
	called.push("cb_ensure_content_cached");

	let v = envelope(cb_delete_item_local(handle, j.as_ptr()));
	expect_ok(&v, "cb_delete_item_local");
	called.push("cb_delete_item_local");

	let v = envelope(cb_delete_item_global(handle, j.as_ptr()));
	expect_ok(&v, "cb_delete_item_global");
	called.push("cb_delete_item_global");

	// ── 13. cb_cancel_transfer（未知 id 也应被接受）──────────────────────────
	let bogus = cstr(&serde_json::to_string("00000000-0000-0000-0000-000000000000").unwrap());
	let v = envelope(cb_cancel_transfer(handle, bogus.as_ptr()));
	expect_ok(&v, "cb_cancel_transfer");
	called.push("cb_cancel_transfer");

	// ── 14-15. peer policy 族 ───────────────────────────────────────────────
	let policy = cstr(
		&serde_json::json!({
			"peer_id": "peer-dev-x", "share_to_peer": true, "accept_from_peer": false
		})
		.to_string(),
	);
	let v = envelope(cb_set_peer_policy(handle, policy.as_ptr()));
	expect_ok(&v, "cb_set_peer_policy");
	called.push("cb_set_peer_policy");

	let peer = cstr(&serde_json::json!({ "peer_id": "peer-dev-x" }).to_string());
	let v = envelope(cb_clear_peer_fingerprint(handle, peer.as_ptr()));
	expect_ok(&v, "cb_clear_peer_fingerprint");
	called.push("cb_clear_peer_fingerprint");

	// ── 16-17. 证书 / 缓存清理 ──────────────────────────────────────────────
	let v = envelope(cb_clear_local_cert(handle));
	expect_ok(&v, "cb_clear_local_cert");
	called.push("cb_clear_local_cert");

	let v = envelope(cb_clear_cache(handle));
	expect_ok(&v, "cb_clear_cache");
	called.push("cb_clear_cache");

	// ── 18. cb_run_gc ──────────────────────────────────────────────────────
	// `cb_run_gc` 只接受 Manual | CacheLimit | HistoryLimit（其余返回 INVALID_MESSAGE）。
	let reason = cstr(&serde_json::to_string("Manual").unwrap());
	let v = envelope(cb_run_gc(handle, reason.as_ptr()));
	expect_ok(&v, "cb_run_gc");
	called.push("cb_run_gc");

	// ── 19-27. 日志族（int 返回 + 出参）──────────────────────────────────────
	let component = cstr("all-symbols");
	let category = cstr("test");
	let msg_en = cstr("all symbols smoke");
	let msg_zh = cstr("全符号冒烟");
	let mut out_id: i64 = 0;
	let rc = cb_logs_write(
		handle,
		1,
		component.as_ptr(),
		category.as_ptr(),
		msg_en.as_ptr(),
		msg_zh.as_ptr(),
		std::ptr::null(),
		std::ptr::null(),
		now,
		&mut out_id,
	);
	assert_eq!(rc, 0, "cb_logs_write must return 0");
	assert!(out_id > 0, "cb_logs_write must yield out_id > 0");
	called.push("cb_logs_write");

	let mut out_json: *const c_char = std::ptr::null();
	let rc = cb_logs_query_latest(
		handle,
		0,
		std::ptr::null(),
		10,
		std::ptr::null(),
		&mut out_json,
	);
	assert_eq!(rc, 0, "cb_logs_query_latest must return 0");
	let v = envelope(out_json);
	expect_ok(&v, "cb_logs_query_latest");
	called.push("cb_logs_query_latest");

	let mut out_json: *const c_char = std::ptr::null();
	let rc = cb_logs_query_after_id(
		handle,
		0,
		0,
		std::ptr::null(),
		10,
		std::ptr::null(),
		&mut out_json,
	);
	assert_eq!(rc, 0, "cb_logs_query_after_id must return 0");
	let v = envelope(out_json);
	expect_ok(&v, "cb_logs_query_after_id");
	called.push("cb_logs_query_after_id");

	let mut out_json: *const c_char = std::ptr::null();
	let rc = cb_logs_query_before_id(
		handle,
		i64::MAX,
		0,
		std::ptr::null(),
		10,
		std::ptr::null(),
		&mut out_json,
	);
	assert_eq!(rc, 0, "cb_logs_query_before_id must return 0");
	let v = envelope(out_json);
	expect_ok(&v, "cb_logs_query_before_id");
	called.push("cb_logs_query_before_id");

	let mut out_json: *const c_char = std::ptr::null();
	let rc = cb_logs_query_range(
		handle,
		0,
		now.saturating_add(60_000),
		0,
		std::ptr::null(),
		10,
		0,
		std::ptr::null(),
		&mut out_json,
	);
	assert_eq!(rc, 0, "cb_logs_query_range must return 0");
	let v = envelope(out_json);
	expect_ok(&v, "cb_logs_query_range");
	called.push("cb_logs_query_range");

	let mut out_json: *const c_char = std::ptr::null();
	let rc = cb_logs_stats(handle, &mut out_json);
	assert_eq!(rc, 0, "cb_logs_stats must return 0");
	let v = envelope(out_json);
	expect_ok(&v, "cb_logs_stats");
	called.push("cb_logs_stats");

	let mut out_json: *const c_char = std::ptr::null();
	let rc = cb_logs_source_stats(handle, &mut out_json);
	assert_eq!(rc, 0, "cb_logs_source_stats must return 0");
	let v = envelope(out_json);
	expect_ok(&v, "cb_logs_source_stats");
	called.push("cb_logs_source_stats");

	let mut deleted: i64 = -1;
	let rc = cb_logs_delete_before(handle, 0, &mut deleted);
	assert_eq!(rc, 0, "cb_logs_delete_before must return 0");
	assert!(deleted >= 0, "out_deleted must be >= 0");
	called.push("cb_logs_delete_before");

	let empty_ids = cstr("[]");
	let mut deleted: i64 = -1;
	let rc = cb_logs_delete_by_ids(handle, empty_ids.as_ptr(), &mut deleted);
	assert_eq!(rc, 0, "cb_logs_delete_by_ids must return 0");
	assert_eq!(deleted, 0, "empty id list must delete 0 rows");
	called.push("cb_logs_delete_by_ids");

	// ── 28. cb_export_backup ───────────────────────────────────────────────
	let backup_dir = root.join("backup");
	let req = cstr(
		&serde_json::json!({
			"dest_dir": backup_dir.display().to_string(),
			"include_content": true
		})
		.to_string(),
	);
	let v = envelope(cb_export_backup(handle, req.as_ptr()));
	expect_ok(&v, "cb_export_backup");
	called.push("cb_export_backup");

	// ── 29. cb_restore_backup（F3：pre-init 覆盖式恢复；**无句柄**）─────────────
	// 用刚导出的那份备份（include_content=true → cache/ 齐全，满足完整性要求）恢复
	// 到同级的新目录。目标与运行中的 Core 的 data_dir 不同，因此没有锁竞争。
	//
	// 入参必须是**规范化**路径：恢复会 `rename` 目标目录，所以 `cb_restore_backup`
	// 的路径白名单会拒绝含 `..` 的写法（`parse_cfg` 同一层，fail-closed）。本测试的
	// 根是从 `CARGO_MANIFEST_DIR` 往上拼 `target/` 得来的，天然带 `..`，先 canonicalize。
	let restore_root = root
		.canonicalize()
		.expect("canonicalize the all-symbols test root");
	let restore_cfg = cstr(
		&serde_json::json!({
			"backup_dir": restore_root.join("backup").display().to_string(),
			"data_dir": restore_root.join("restored-data").display().to_string(),
			"cache_dir": restore_root.join("restored-cache").display().to_string(),
		})
		.to_string(),
	);
	let v = envelope(cb_restore_backup(restore_cfg.as_ptr()));
	expect_ok(&v, "cb_restore_backup");
	assert!(
		v["data"].get("handle").is_none(),
		"恢复是静态入口，不得返回句柄: {v}"
	);
	called.push("cb_restore_backup");

	// ── 30. cb_clear_logs_db（放在日志读完之后）──────────────────────────────
	let v = envelope(cb_clear_logs_db(handle));
	expect_ok(&v, "cb_clear_logs_db");
	called.push("cb_clear_logs_db");

	// ── 31. cb_clear_core_db（放在所有数据读完之后）──────────────────────────
	let v = envelope(cb_clear_core_db(handle));
	expect_ok(&v, "cb_clear_core_db");
	called.push("cb_clear_core_db");

	// 清库后应仍可查询（空结果，不崩）。
	let v = envelope(cb_list_history(handle, empty.as_ptr()));
	expect_ok(&v, "cb_list_history(after clear)");
	assert_eq!(
		v["data"]["items"]
			.as_array()
			.map(Vec::as_slice)
			.map(<[_]>::len),
		Some(0),
		"history must be empty after cb_clear_core_db"
	);

	// ── 32. cb_shutdown ────────────────────────────────────────────────────
	let v = envelope(cb_shutdown(handle));
	expect_ok(&v, "cb_shutdown");
	called.push("cb_shutdown");

	// ── 33. cb_free_string 已由 take_json / envelope 对每个返回值实际调用过 ────
	// （这里不构造假指针去调它——它的入参必须是它自己分配出来的指针。
	//  上面每一次 `take_json` 都是一次真实的 cb_free_string 调用，共 20+ 次。）
	called.push("cb_free_string");

	cleanup_dir(&root);

	// 34 个符号全部被真实调用过（cb_free_string 由上面每一次 take_json 完成）。
	called.sort_unstable();
	called.dedup();
	assert_eq!(
		called.len(),
		34,
		"expected to exercise all CB_API symbols, got {}: {called:?}",
		called.len()
	);
}
