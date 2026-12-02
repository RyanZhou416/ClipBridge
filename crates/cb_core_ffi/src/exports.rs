//! 全部 `#[no_mangle] pub extern "C" fn cb_*` 定义，**只写一次**（§4.8.7 的 34 符号）。
//!
//! 三个平台 cdylib（Windows / macOS / Android）都通过
//! `pub use cb_core_ffi::exports::*;` 复用这份完整表面，因此不存在 feature flag 或
//! 平台子集：34 个符号在三个平台上完全一致，且与 `platforms/*/include/clipbridge_core.h`
//! 逐条对应（头文件是本文件的规范投影，改签名必须同时改头文件）。
//!
//! # 三类入口（§4.5.1 / §4.8.2）
//!
//! | 类 | 语义 | 本文件内的入口 |
//! |---|---|---|
//! | 生命周期 | 版本 / 初始化 / 关闭 / 释放字符串 | [`cb_get_ffi_version`] [`cb_init`] [`cb_shutdown`] [`cb_free_string`] |
//! | 命令 | 校验参数 → 投递 → **立即返回**，业务结果走事件 | [`cb_ingest_local_copy`] [`cb_ensure_content_cached`] [`cb_cancel_transfer`] [`cb_delete_item_local`] [`cb_delete_item_global`] [`cb_set_peer_policy`] [`cb_clear_peer_fingerprint`] [`cb_clear_local_cert`] [`cb_clear_cache`] [`cb_run_gc`] |
//! | 查询 | 有界同步（`QUERY_DEADLINE`，默认 2s），支持 `after_seq` 增量 | [`cb_list_history`] [`cb_get_item_meta`] [`cb_list_peers`] [`cb_get_status`] [`cb_query_cache_stats`] [`cb_query_net_stats`] [`cb_query_activity_stats`] |
//! | 日志 | 唯一的 `int` 返回 + 出参风格（需同时回传行数 / 新 ID） | [`cb_logs_write`] 等 9 个 |
//! | 维护 / 导出 | 备份、**pre-init 恢复**、清库 | [`cb_export_backup`] [`cb_restore_backup`] [`cb_clear_core_db`] [`cb_clear_logs_db`] |
//!
//! # 本地摄入（§4.5.1：命令入口 + 异步管道）
//!
//! [`cb_ingest_local_copy`] 是**投递式命令**，入口层只做三件事：
//! 硬上限预检（`CONTENT_TOO_LARGE` 直接同步失败、**不投递**、因而没有结算事件）→
//! 在边界生成 `request_id` → 投递给 Core 的 CPU 槽位，然后立即返回
//! `{"request_id":"<uuid>"}`。sha256 / 落库 / CAS / 广播 / 隐式 GC 全在 Core 的
//! ingest 管道内完成，调用线程（FFI / 壳线程）绝不做哈希、绝不等落库。
//!
//! 业务结果走事件：`ITEM_META_ADDED{origin:"local"}`（`policy.request_id` 与命令
//! 返回值是同一条 id，外壳不必用事件顺序推断因果）或
//! `INGEST_REJECTED{request_id,code,message}`。
//!
//! # 句柄
//!
//! 所有入口的 `cb_handle` 都是 §4.8.4 的**世代索引**（`(index << 32) | generation`），
//! 不是指针：空值 / 失效 / 已关闭统一由 [`enter`] 检查并返回 `CORE_SHUTTING_DOWN`，
//! 不存在 `Box::from_raw`，也不需要壳侧串行化调用（同一句柄可多线程并发）。
//!
//! # 分页查询（§4.5.4 / §4.5.6）
//!
//! `cb_list_history` 是**双向 keyset**：`after_seq` 向前增量（升序）、`before_seq`
//! 向后浏览（倒序）、两者都不给 = 首拉（倒序）；两个游标互斥，一次只能给一个方向。
//! 两个游标**不同源**（CF2）：`after_seq` 是 `change_seq` 变更序（扫 append-only 的
//! `history_changes`，所以删除/保留策略淘汰也能被增量发现），`before_seq` 是
//! `history_id` 展示序；数值可能重合但语义不同，不可混用。
//! 三个方向都走**同一个** `Core::list_history_page(after_seq, before_seq, limit, filter)`
//! （`cb_core` 侧 A4 交付），不存在“首拉一套、增量另一套”的分叉；原来的占位
//! 失败路径（非 0 `after_seq` → `PROTOCOL_MISMATCH`）已删除。`filter` 是 F2 的四个
//! 过滤字段（`kind` / `device_id` / `from_ms` / `to_ms`），谓词进 SQL，游标语义不变。
//!
//! `cb_list_peers` 的 `after_seq` 走 `Core::list_peers_page(after_seq)`（内存投影，
//! 零往返），`None` / `Some(0)` 的首拉与增量同样共用一个入口。
//!
//! `cb_clear_core_db` 由 `Core::clear_core_db()` 接通。

use cb_core::api::{Core, CoreEventSink};
use std::os::raw::{c_char, c_void};
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub use crate::handle::{cb_handle, OnEventFn, CB_HANDLE_INVALID};

use crate::envelope::{ffi_out_i64, ffi_out_json, ffi_result, ffi_status, ok_json};
use crate::errors::{ingest_error_to_ffi, FfiCode, FfiError};
use crate::handle::{enter, register, shutdown, FfiSink};
use crate::marshal::{
	cstr_to_str, parse_cfg, parse_item_id, parse_restore_cfg, parse_snapshot,
	ActivityStatsQueryDto, CacheStatsQueryDto, ClearFingerprintDto, EnsureContentDto,
	HistoryQueryDto, NetStatsQueryDto, PeerPolicyDto, ShareMode,
};

/// FFI ABI major（与头文件 `CB_FFI_ABI_MAJOR` 一致；不同即不兼容）。
pub const CB_FFI_ABI_MAJOR: u32 = 1;

/// FFI ABI minor（向后兼容的增量；与头文件 `CB_FFI_ABI_MINOR` 一致）。
pub const CB_FFI_ABI_MINOR: u32 = 0;

// ============================================================================
// 生命周期（4 个符号）
// ============================================================================

/// 获取 FFI ABI 版本，用于壳侧兼容性检查（纯本地，常数时间）。
#[no_mangle]
pub extern "C" fn cb_get_ffi_version(major: *mut u32, minor: *mut u32) {
	let _ = panic::catch_unwind(AssertUnwindSafe(|| {
		// SAFETY: 头文件契约要求出参是可写的 `uint32_t*`（允许传 NULL）。
		unsafe {
			if !major.is_null() {
				*major = CB_FFI_ABI_MAJOR;
			}
			if !minor.is_null() {
				*minor = CB_FFI_ABI_MINOR;
			}
		}
	}));
}

/// 初始化核心并返回世代句柄（§4.8.1 / §4.8.4）。
///
/// 成功：`{"ok":true,"data":{"handle":"<u64 十进制字符串>","instance_id":"<uuid>","event_seq":<u64>}}`
/// - `handle` 是**不透明整数**（`u64` 超出 JSON 安全整数范围，故用十进制字符串），
///   外壳必须按无符号 64 位解析，不得解引用、不得持久化、不得跨进程传递；
/// - `instance_id` 是**核心事件 sink 的实例标识**（与事件信封里的 `instance_id`
///   是同一个值，B1 单一来源），每次 `cb_init` 都不同；外壳持久化上次值，不一致就
///   丢弃本地投影并全量重查（替代旧外壳手写的 `_coreLifecycleEpoch`）；
/// - `event_seq` 是本行返回时刻的事件水位（正常 init 不产生事件，因此通常是 0）。
///
/// 失败：`INVALID_MESSAGE`（cfg_json 语法/字段错）或 `INTERNAL_ERROR`（路径/DB 不可用）。
/// `INTERNAL_ERROR.message` 形如
/// `core init failed at step \`store.open\`: ...; rollback: init-rollback.store-host, ...`
/// （H3：`Core::try_init` 在返回前已逆序回滚已建立的执行体，外壳修好权限后可直接重试）。
#[no_mangle]
pub extern "C" fn cb_init(
	cfg_json: *const c_char,
	on_event: OnEventFn,
	user_data: *mut c_void,
) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let cfg_s = cstr_to_str(cfg_json)?;
		let cfg = parse_cfg(cfg_s)?;

		// 事件水位与句柄共享同一计数器（见 `FfiSink::emit`）。
		let event_seq = Arc::new(AtomicU64::new(0));
		let sink: Arc<dyn CoreEventSink> = Arc::new(FfiSink {
			cb: on_event,
			user: user_data,
			event_seq: Arc::clone(&event_seq),
		});
		// H3：走可失败入口。`InitError` 不新增错误码，按 §4.7.1 投影成
		// `INTERNAL_ERROR`（`ffi_result` 的 fallback），`step` / 回滚摘要只进 message。
		let core = Core::try_init(cfg, sink).map_err(|error| anyhow::anyhow!("{error}"))?;

		// §4.8.1（B1 单一来源）：`instance_id` 只能发**核心**的值——事件信封里的
		// 就是它。过去这里用 FFI 自造的第二个 UUID，外壳（`EventPumpService.cs`）
		// 一比就判定“Core 重建”并清空本地投影。
		let instance_id = core.instance_id().to_owned();
		let handle = register(core, Arc::clone(&event_seq))?;
		// init 期间 Core 可能已经发过事件（例如 CORE_PHASE），所以这里报告真实水位
		// 而不是写死 0：外壳用它作为“已见事件”的起点，宁大勿小。
		let event_seq_now = event_seq.load(Ordering::Acquire);

		Ok(ok_json(serde_json::json!({
			"handle": handle.to_string(),
			"instance_id": instance_id,
			"event_seq": event_seq_now,
		})))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 关闭句柄：**幂等**（§4.8.4 规则 4）。
///
/// 第一次真正执行关闭并释放槽位（`generation += 1`，所有旧句柄随之失效），
/// 之后任何调用（含空句柄 `CB_HANDLE_INVALID`）同样返回成功空 envelope：
/// `{"ok":true,"data":{}}`。返回后不再有任何事件回调（§4.5.2）。
///
/// **有界同步**（§4.8.6）：返回前串完六阶段关闭（每阶段有 deadline）并等
/// 事件泵 `Quiet`，最坏耗时小于 `sum(阶段 deadline) + Quiet`（典型 < 2 s）。
/// 它不保证“立即返回”，但保证“一定返回”——外壳若不想阻塞自己的线程，请在
/// 后台线程调用；不要把它当成投递式关闭。
#[no_mangle]
pub extern "C" fn cb_shutdown(h: cb_handle) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		// 无效/失效/已释放的句柄返回 `false`，按幂等语义仍算成功。
		let _transitioned = shutdown(h);
		Ok(ok_json(serde_json::json!({})))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 释放由本库分配的 C 字符串（纯本地）。
///
/// 只接受本库 `cb_*` 返回值或 `out_json` 出参；空指针安全；调用后指针不得再次使用。
/// 禁止用 `free()` / `CoTaskMemFree()` 释放（见 §4.8.3）。
#[no_mangle]
pub extern "C" fn cb_free_string(s: *const c_char) {
	// 释放本身不应 panic；万一 panic（例如指针异常触发的 drop），也不能让它越过 C ABI。
	let _ = panic::catch_unwind(AssertUnwindSafe(|| {
		if s.is_null() {
			return;
		}
		// SAFETY: 契约要求 `s` 来自本库的 `CString::into_raw`，且只释放一次。
		unsafe {
			drop(std::ffi::CString::from_raw(s as *mut c_char));
		}
	}));
}

// ============================================================================
// 命令（10 个符号）：校验参数 → 投递 → 立即返回，业务结果走事件（§4.5.1）
// ============================================================================

/// 命令：本机复制（**投递后立即返回**，业务结果走事件）。
///
/// 成功：`{"ok":true,"data":{"request_id":"<uuid>"}}`。入口层转发给
/// [`Core::submit_local_ingest`]，它只做硬上限预检、在边界生成 `request_id`、
/// 把作业投递到 Core 的 CPU 槽位，然后立刻返回：`sha256` / 落库 / CAS / 广播 /
/// 隐式 GC 全部在 Core 的 ingest 管道内完成，**调用线程绝不算哈希、绝不等落库**。
///
/// 业务结果走事件（§4.5.1 / §4.5.6）：
/// - 成功：`ITEM_META_ADDED{origin:"local"}`，`policy.request_id` 与本次返回的
///   `request_id` 是同一条 id；
/// - 失败：`INGEST_REJECTED{request_id,code,message}`（`code` 是 §4.7.1 的稳定码）。
///
/// 硬上限（`CONTENT_TOO_LARGE`）是**入口层同步失败**（§4.8.6 A）：此时命令**不投递**，
/// 因此没有任何结算事件，错误 envelope 里也没有 `request_id`；`error.code` 是
/// §4.7.1 的 `CONTENT_TOO_LARGE`（由 `ingest_error_to_ffi` 把 Core 的稳定码投影到
/// C ABI 码表，其余错误码的映射不变）。
///
/// `snapshot.share_mode`（B1）：`default` / `force` 照常广播元数据；`local_only`
/// **只落本地**——内容照常进历史/CAS 并结算同一条事件，`policy.broadcast_meta` 为
/// `false`，且 Core 不向网络投递 `BroadcastMeta`。它**不是**拒绝。
#[no_mangle]
pub extern "C" fn cb_ingest_local_copy(
	h: cb_handle,
	snapshot_json: *const c_char,
) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let snap_s = cstr_to_str(snapshot_json)?;
		let (snap, share_mode) = parse_snapshot(snap_s)?;

		let force = matches!(share_mode, ShareMode::Force);
		// B1（P0）：`share_mode = local_only` **必须真的不广播**。旧实现只把 `Force`
		// 映射进 `force`、把 `LocalOnly` 当 `Default`，于是“仅本地”的内容照常出网。
		// 这里把它投影成管道闸门（`broadcast_meta`），内容仍照常落库/结算。
		let broadcast_meta = share_mode_broadcasts_meta(share_mode);

		// 命令语义：Core 只做硬上限预检 + 边界生成 id + 投递，随即返回。
		// 失败时把 Core 的稳定码投影到 C ABI 码表；未覆盖的码原样透传
		// （`ffi_result` 的既有兜底不变）。
		let request_id = entry
			.core()
			.submit_local_ingest_with(snap, force, broadcast_meta)
			.map_err(ingest_error_to_ffi)?;
		Ok(ok_json(serde_json::json!({ "request_id": request_id })))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// `snapshot.share_mode` → 元数据广播闸门（B1 / §4.5.1）。
///
/// `local_only`：内容照常落库/进 CAS/结算事件，但**不**向网络投递 `BroadcastMeta`
/// （管道闸门在投递之前，见 `cb_core` 的 `submit_local_ingest_with`）。`force` 只
/// 影响软上限确认，不改变广播语义。
fn share_mode_broadcasts_meta(mode: ShareMode) -> bool {
	!matches!(mode, ShareMode::LocalOnly)
}

/// 命令：请求正文落地（Lazy Fetch）。
///
/// `transfer_id` 在边界生成并立即返回；结果走 `CONTENT_CACHED` /
/// `TRANSFER_FAILED` / `TRANSFER_CANCELLED` 事件。
#[no_mangle]
pub extern "C" fn cb_ensure_content_cached(h: cb_handle, req_json: *const c_char) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;

		let json_str = cstr_to_str(req_json)?;
		let dto: EnsureContentDto = serde_json::from_str(json_str)
			.map_err(|e| FfiError::invalid_msg(format!("invalid req_json: {e}")))?;

		let transfer_id = entry
			.core()
			.ensure_content_cached(&dto.item_id, dto.file_id.as_deref())?;

		Ok(ok_json(serde_json::json!({ "transfer_id": transfer_id })))
	}));
	ffi_result(FfiCode::InternalError, run)
}

/// 命令：取消传输。`transfer_id_json` 是 JSON 字符串（如 `"uuid"`）。
#[no_mangle]
pub extern "C" fn cb_cancel_transfer(
	h: cb_handle,
	transfer_id_json: *const c_char,
) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;

		let json_str = cstr_to_str(transfer_id_json)?;
		let tid: String = serde_json::from_str(json_str)
			.map_err(|e| FfiError::invalid_msg(format!("invalid transfer_id_json: {e}")))?;

		entry.core().cancel_transfer(&tid);
		Ok(ok_json(serde_json::json!({ "accepted": true })))
	}));
	ffi_result(FfiCode::InternalError, run)
}

/// 命令：删除条目（仅本机）。
#[no_mangle]
pub extern "C" fn cb_delete_item_local(h: cb_handle, item_id_json: *const c_char) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let json_str = cstr_to_str(item_id_json)?;
		let item_id = parse_item_id(json_str)?;
		entry.core().delete_item_local(&item_id)?;
		Ok(ok_json(serde_json::json!({ "accepted": true })))
	}));
	ffi_result(FfiCode::InternalError, run)
}

/// 命令：删除条目（全局）。
#[no_mangle]
pub extern "C" fn cb_delete_item_global(
	h: cb_handle,
	item_id_json: *const c_char,
) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let json_str = cstr_to_str(item_id_json)?;
		let item_id = parse_item_id(json_str)?;
		entry.core().delete_item_global(&item_id)?;
		Ok(ok_json(serde_json::json!({ "accepted": true })))
	}));
	ffi_result(FfiCode::InternalError, run)
}

/// 命令：设置单个设备的共享策略。
///
/// `policy_json`：`{"peer_id":"device_uuid","share_to_peer":true,"accept_from_peer":false}`；
/// 成功后 Core 发 `PEER_CHANGED` 事件。
#[no_mangle]
pub extern "C" fn cb_set_peer_policy(h: cb_handle, policy_json: *const c_char) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let policy_str = cstr_to_str(policy_json)?;

		let req: PeerPolicyDto = serde_json::from_str(policy_str)
			.map_err(|e| FfiError::invalid_msg(format!("invalid policy_json: {e}")))?;
		entry
			.core()
			.set_peer_policy(&req.peer_id, req.share_to_peer, req.accept_from_peer)?;

		Ok(ok_json(serde_json::json!({ "accepted": true })))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 命令：清除设备指纹（用于重新配对，解决 `TLS_PIN_MISMATCH`）。
///
/// `peer_id_json`：`{"peer_id":"device_uuid"}`
#[no_mangle]
pub extern "C" fn cb_clear_peer_fingerprint(
	h: cb_handle,
	peer_id_json: *const c_char,
) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let json_str = cstr_to_str(peer_id_json)?;

		let req: ClearFingerprintDto = serde_json::from_str(json_str)
			.map_err(|e| FfiError::invalid_msg(format!("invalid peer_id_json: {e}")))?;
		entry.core().clear_peer_fingerprint(&req.peer_id)?;

		Ok(ok_json(serde_json::json!({ "accepted": true })))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 命令：清除本地证书（重新生成后需要重新配对所有设备）。
#[no_mangle]
pub extern "C" fn cb_clear_local_cert(h: cb_handle) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		entry.core().clear_local_cert()?;
		Ok(ok_json(serde_json::json!({ "accepted": true })))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 命令：清空缓存（CAS blobs、物化视图等）；元数据行保留，仅把 `present` 置 0。
#[no_mangle]
pub extern "C" fn cb_clear_cache(h: cb_handle) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		entry.core().clear_cache()?;
		Ok(ok_json(serde_json::json!({ "accepted": true })))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 命令：主动触发一次 GC（§4.8.7 目标态新增）。
///
/// `reason_json`：`"Manual"` | `"CacheLimit"` | `"HistoryLimit"`（JSON 字符串，
/// 允许传 NULL = `"Manual"`）。**现状**：`Core::run_gc` 是同步的，因此本次调用会
/// 同步做完 GC；目标态改为投递执行体后立即返回 `{"accepted":true}`。
#[no_mangle]
pub extern "C" fn cb_run_gc(h: cb_handle, reason_json: *const c_char) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let reason = parse_gc_reason(reason_json)?;
		entry.core().run_gc(&reason)?;
		Ok(ok_json(serde_json::json!({ "accepted": true })))
	}));

	ffi_result(FfiCode::InternalError, run)
}

// ============================================================================
// 查询（7 个符号）：有界同步，支持 after_seq 增量 / before_seq 回看（§4.5.4 C）
// ============================================================================

/// 查询：历史记录分页（`after_seq` 增量 / `before_seq` 回看，双向 keyset）。
///
/// `query_json`：`{after_seq?:u64, before_seq?:u64, limit?:u32, kind?, device_id?,
/// from_ms?, to_ms?}`（`limit` 缺省 20，Core 侧夹在 `1..=500`；未知字段忽略，
/// §4.5.3）。两个游标**互斥**，一次只能给一个方向；`0` 与缺省同义（都表示“未指定”），
/// 所以 `after_seq:0 + before_seq:n` 不算同时给，不会被误判互斥。
///
/// 三个方向（§4.5.4 / A4 契约 / CF2）：
/// - `after_seq = Some(n)`（`n != 0`）：**增量**，扫 append-only 变更日志
///   `history_changes`，返回 `change_seq > n` 的**升序**页；
/// - `before_seq = Some(n)`（`n != 0`）：**历史浏览**（LoadMore），返回
///   `history_id < n` 的**倒序**页；
/// - 两者都未给：**首拉**，返回最新一页（**倒序**）。三个方向共用
///   `Core::list_history_page`，没有第二套路径，也不会静默退化成“每次全量重拉”。
///
/// **游标契约**（§4.5.6 / §4.8.8 / CF2）：增量方向下一次的 `after_seq` =
/// 本页 `next_seq`（**`change_seq` 水位**：本页扫到的最大 `change_seq`，没有新变更
/// 时保持调用方水位；首拉/浏览页把它取成账号 `MAX(change_seq)`，不会推低）；浏览
/// 方向下一次的 `before_seq` = 本页 `prev_seq`（本页最小 `history_id`）。
///
/// **两个序列不可混用**：`change_seq` 是变更日志序号（`insert` 与 `delete` 各推进
/// 一次），`history_id` 是插入序（删旧条目不给它分配新序号，所以**做不了增量**——
/// “删掉 id 小于水位的旧条目”对消费者永远不可见，这正是 CF2 换掉它的原因）。
/// 另外 `change_seq` / `history_id` 都**不是**事件信封里的 `seq`：那个只是“有新数据”
/// 的唤醒信号（事件泵计数器，硬删除也不会推进它），**不能**当游标用。
///
/// 返回 `data: {items:[ItemMeta], deleted:[item_id], next_seq:u64,
/// prev_seq:u64|null, has_more:bool}`（与头文件逐字一致）。`prev_seq` 用
/// `number|null` 表达（**字段恒存在**，不省略）：无更旧行或增量方向为 `null`；
/// `has_more` 是**该方向**是否还有下一页。
///
/// `deleted` 的覆盖面（按方向不同源）：
/// - 增量方向：来自 `history_changes.kind=delete`，**可以包含已被保留策略硬删、
///   `history` 里已经没有的 `item_id`**（这是“删除对增量消费者不可见”缺陷的修复）；
///   同一 `item_id` 的多条变更在本页折叠成**当前终态**，只出现在 `items` 或
///   `deleted` 之一，绝不同时出现在两边。
/// - 首拉/浏览方向：仍来自 `history.is_deleted=1`（只有软删，且行仍在 `history` 里）。
///
/// **已知边界（TTL 窗口）**：变更日志按 `CHANGE_LOG_TTL_MS`（`cb_core::runtime::budget`，
/// 默认 7 天）由维护线程分批裁剪，因此增量只保证**窗口内**的变更；落后超过窗口的
/// 消费者，其水位以下的删除记录已不存在，必须做一次全量对账（首拉 + 本地差集）。
/// `clear_core_db` 是整库重置、不逐条记变更，外壳据 `instance_id` 变化做全量重建。
///
/// **过滤字段（F2，全部可省略）**：`kind` / `device_id` / `from_ms` / `to_ms` 作用在
/// **`items` 侧**（`items.kind` / `items.owner_device_id` / `items.created_ts_ms`），
/// 谓词进 SQL，因此**不改变**三个方向的游标语义：`has_more` / `prev_seq` / `next_seq`
/// 仍描述“匹配行”。时间范围是**闭区间** `from_ms..=to_ms`（含两端；`from_ms == to_ms`
/// 是合法单点，`from_ms > to_ms` 不是）。非法取值返回 `INVALID_MESSAGE`（**不静默
/// 忽略**）：未知 `kind`（合法值只有 `text` / `image` / `file_list`）、空 `device_id`、
/// `from_ms > to_ms`、字段类型不对。过滤生效时增量方向的 `next_seq` 只推进到本页
/// **最后一条匹配变更**（被过滤掉的变更下次重扫，幂等、不漏行）；`items` 行已被
/// 保留策略/TTL 硬删的历史行无法参与 kind/设备/时间判定，**不会**出现在带过滤的
/// `deleted` 里（不带过滤时照旧报出）。
///
/// 两个游标超出 `i64`（SQLite INTEGER）可表示范围时返回 `INVALID_MESSAGE`，不静默
/// 截断成“等于 `i64::MAX`”那种会漏行的语义；两者同时给（都 `!= 0`）也返回
/// `INVALID_MESSAGE`。
#[no_mangle]
pub extern "C" fn cb_list_history(h: cb_handle, query_json: *const c_char) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;

		let json_str = cstr_to_str(query_json)?;
		let dto: HistoryQueryDto = serde_json::from_str(json_str)
			.map_err(|e| FfiError::invalid_msg(format!("invalid query json: {e}")))?;

		let after_seq = history_cursor(dto.after_seq, "after_seq")?;
		let before_seq = history_cursor(dto.before_seq, "before_seq")?;

		// 互斥必须在 FFI 入口判定：Core 的互斥错误是普通 `anyhow::Error`，落到
		// `ffi_result` 的兜底是 INTERNAL_ERROR；而这是**调用方参数错误**，必须是
		// INVALID_MESSAGE（§4.8.6 A 表）。归一化（`0` → 未指定）已在前一步完成。
		if after_seq.is_some() && before_seq.is_some() {
			return Err(FfiError::invalid_msg(
				"after_seq and before_seq are mutually exclusive (互斥): after_seq = incremental \
				 (newer rows, ascending), before_seq = history browsing (older rows, descending); \
				 specify at most one direction per call",
			));
		}

		// 过滤字段同样在入口 fail-closed（未知 kind / 空 device_id / from_ms > to_ms
		// 都是 INVALID_MESSAGE）：静默忽略会让外壳以为“筛过了”，实际拿到全量。
		let filter = dto.filter()?;
		let limit = dto.limit;
		let page = entry
			.core()
			.list_history_page(after_seq, before_seq, limit, &filter)?;
		Ok(ok_json(page))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 查询：单条元数据。
///
/// `item_id_json`：JSON 字符串或 `{"item_id":"..."}`；不存在时返回
/// `{"ok":false,"error":{"code":"ITEM_NOT_FOUND",...}}`。
#[no_mangle]
pub extern "C" fn cb_get_item_meta(h: cb_handle, item_id_json: *const c_char) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;

		// 支持直接传字符串，或者包含 item_id 的对象
		let json_str = cstr_to_str(item_id_json)?;
		let item_id = parse_item_id(json_str)?;

		match entry.core().get_item_meta(&item_id)? {
			Some(meta) => Ok(ok_json(meta)),
			None => Err(FfiError::item_not_found()),
		}
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 查询：当前在线设备列表（`after_seq` 增量）。
///
/// `query_json`：`{after_seq?:u64}`（可传 NULL / `{}` / 空串，等同首拉）。
///
/// 返回 `data: {peers:[PeerStatus], next_seq:u64}`（与头文件逐字一致）。`next_seq`
/// 是设备投影的事件水位，外壳把它当作下一次的 `after_seq`；`after_seq` 之后没有
/// 变化的设备不会出现在 `peers` 里（离线用 `state` 表达，对端没有删除语义）。
///
/// 增量走 `Core::list_peers_page`（只读内存投影，零 SQL / 零往返），首拉与增量共用
/// 同一入口。Core 侧多返回的 `deleted` / `has_more` 是给未来“对端删除”语义预留的
/// 实现字段，**不投影到 C ABI**：线格式以头文件为准，避免外壳依赖未声明字段。
#[no_mangle]
pub extern "C" fn cb_list_peers(h: cb_handle, query_json: *const c_char) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let after_seq = parse_after_seq(query_json)?;

		let page = entry.core().list_peers_page(after_seq)?;
		Ok(ok_json(serde_json::json!({
			"peers": page["peers"].clone(),
			"next_seq": page["next_seq"].clone(),
		})))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 查询：核心状态。
///
/// `data` 在既有字段（`status` / `device_id` / ...）之外补 §4.8.1 的实例标识：
/// - `instance_id`：本次 `cb_init` 的实例标识（与 `cb_init` 返回值一致）；
/// - `event_seq`：已转发给外壳的事件条数（单调递增的水位）。
///
/// 目标态的首部字段 `phase` / `health` / `counts` 依赖 runtime-owner 的
/// `Core::status()`；本版本**不伪造**这些字段，外壳按 §4.5.3
/// “未识别字段必须忽略 / 缺省字段自行兜底”处理。
#[no_mangle]
pub extern "C" fn cb_get_status(h: cb_handle) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;

		let mut status = entry.core().get_status()?;
		if let Some(obj) = status.as_object_mut() {
			// `instance_id` 从 `CoreHandle` 读到的**就是**核心自己的值（B1 单一来源），
			// 这里只是把它钉在 C ABI 的固定字段上，不再覆盖成 FFI 自造的 id。
			obj.insert(
				"instance_id".to_owned(),
				serde_json::json!(entry.instance_id()),
			);
			obj.insert("event_seq".to_owned(), serde_json::json!(entry.event_seq()));
		}

		Ok(ok_json(status))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 查询：缓存统计（`{start_ts_ms?, end_ts_ms?, bucket_sec?}`，0/0 表示 Core 选默认窗口）。
#[no_mangle]
pub extern "C" fn cb_query_cache_stats(h: cb_handle, query_json: *const c_char) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let query_str = cstr_to_str(query_json)?;

		let query: CacheStatsQueryDto = serde_json::from_str(query_str)
			.map_err(|e| FfiError::invalid_msg(format!("invalid query_json: {e}")))?;

		// 统计从 core.db / content_cache 现算；JSON 形状与旧 stats_store 版本一致。
		let data =
			entry
				.core()
				.query_cache_stats(query.start_ts_ms, query.end_ts_ms, query.bucket_sec)?;

		Ok(ok_json(data))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 查询：网络统计（无线字节计数器返回显式 0 点，不伪造吞吐趋势）。
#[no_mangle]
pub extern "C" fn cb_query_net_stats(h: cb_handle, query_json: *const c_char) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let query_str = cstr_to_str(query_json)?;

		let query: NetStatsQueryDto = serde_json::from_str(query_str)
			.map_err(|e| FfiError::invalid_msg(format!("invalid query_json: {e}")))?;

		let data =
			entry
				.core()
				.query_net_stats(query.start_ts_ms, query.end_ts_ms, query.bucket_sec)?;

		Ok(ok_json(data))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 查询：活动统计（从 history 行现算，桶宽/窗口沿用请求）。
#[no_mangle]
pub extern "C" fn cb_query_activity_stats(
	h: cb_handle,
	query_json: *const c_char,
) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let query_str = cstr_to_str(query_json)?;

		let query: ActivityStatsQueryDto = serde_json::from_str(query_str)
			.map_err(|e| FfiError::invalid_msg(format!("invalid query_json: {e}")))?;

		let data = entry.core().query_activity_stats(
			query.start_ts_ms,
			query.end_ts_ms,
			query.bucket_sec,
		)?;

		Ok(ok_json(data))
	}));

	ffi_result(FfiCode::InternalError, run)
}

// ============================================================================
// 日志（9 个符号）：全库唯一的 `int` 返回 + 出参风格（§4.8.7）
//
// 约定：返回 0 = 成功（out_* 为结果），非 0 = 失败（out_json 为 error envelope）。
// 日志**不走事件**（不做 LOG_WRITTEN，见 §4.5.6 约束 1）。
// ============================================================================

/// 写入日志（多语言版本），`out_id` 返回新日志 id。
///
/// `ts_utc <= 0` 时用当前时间；大于 0 时按传入时间戳写入（供暂存日志回写）。
#[no_mangle]
pub extern "C" fn cb_logs_write(
	h: cb_handle,
	level: i32,
	component: *const c_char,
	category: *const c_char,
	message_en: *const c_char,
	message_zh_cn: *const c_char,
	exception: *const c_char,
	props_json: *const c_char,
	ts_utc: i64,
	out_id: *mut i64,
) -> i32 {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<()> {
		let entry = enter(h)?;
		let component_s = cstr_to_str(component)?;
		let category_s = cstr_to_str(category)?;
		let message_en_s = cstr_to_str(message_en)?;
		let message_zh_cn_s = if message_zh_cn.is_null() {
			None
		} else {
			Some(cstr_to_str(message_zh_cn)?)
		};
		let exception_s = if exception.is_null() {
			None
		} else {
			Some(cstr_to_str(exception)?)
		};
		let props_json_s = if props_json.is_null() {
			None
		} else {
			Some(cstr_to_str(props_json)?)
		};

		// 如果 ts_utc <= 0，使用当前时间；否则使用提供的时间戳（用于暂存日志回写）
		let ts_utc = if ts_utc <= 0 {
			cb_core::util::now_ms()
		} else {
			ts_utc
		};

		let id = entry.core().with_log_store(|log_store| {
			log_store.write_multilang(
				ts_utc,
				level,
				component_s,
				category_s,
				message_en_s,
				message_zh_cn_s,
				exception_s,
				props_json_s,
			)
		})?;

		if !out_id.is_null() {
			// SAFETY: 头文件契约要求出参是可写的 `long long*`（允许传 NULL）。
			unsafe {
				*out_id = id;
			}
		}
		Ok(())
	}));

	ffi_status(run)
}

/// 查询增量日志（`after_id`）。
#[no_mangle]
pub extern "C" fn cb_logs_query_after_id(
	h: cb_handle,
	after_id: i64,
	level_min: i32,
	like: *const c_char,
	limit: i32,
	lang: *const c_char,
	out_json: *mut *const c_char,
) -> i32 {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let like_s = optional_cstr(like)?;
		let lang_s = optional_cstr(lang)?;

		let entries = entry.core().with_log_store(|log_store| {
			log_store.query_after_id(after_id, level_min, like_s, limit, lang_s)
		})?;

		Ok(ok_json(entries))
	}));

	ffi_out_json(FfiCode::InternalError, out_json, run)
}

/// 查询最新的日志（从新到旧排序，用于初始加载）。
#[no_mangle]
pub extern "C" fn cb_logs_query_latest(
	h: cb_handle,
	level_min: i32,
	like: *const c_char,
	limit: i32,
	lang: *const c_char,
	out_json: *mut *const c_char,
) -> i32 {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let like_s = optional_cstr(like)?;
		let lang_s = optional_cstr(lang)?;

		let entries = entry
			.core()
			.with_log_store(|log_store| log_store.query_latest(level_min, like_s, limit, lang_s))?;

		Ok(ok_json(entries))
	}));

	ffi_out_json(FfiCode::InternalError, out_json, run)
}

/// 查询 `before_id` 之前的日志（用于向上滚动加载更早的日志）。
#[no_mangle]
pub extern "C" fn cb_logs_query_before_id(
	h: cb_handle,
	before_id: i64,
	level_min: i32,
	like: *const c_char,
	limit: i32,
	lang: *const c_char,
	out_json: *mut *const c_char,
) -> i32 {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let like_s = optional_cstr(like)?;
		let lang_s = optional_cstr(lang)?;

		let entries = entry.core().with_log_store(|log_store| {
			log_store.query_before_id(before_id, level_min, like_s, limit, lang_s)
		})?;

		Ok(ok_json(entries))
	}));

	ffi_out_json(FfiCode::InternalError, out_json, run)
}

/// 查询时间范围内的日志。
#[no_mangle]
pub extern "C" fn cb_logs_query_range(
	h: cb_handle,
	start_ms: i64,
	end_ms: i64,
	level_min: i32,
	like: *const c_char,
	limit: i32,
	offset: i32,
	lang: *const c_char,
	out_json: *mut *const c_char,
) -> i32 {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let like_s = optional_cstr(like)?;
		let lang_s = optional_cstr(lang)?;

		let entries = entry.core().with_log_store(|log_store| {
			log_store.query_range(start_ms, end_ms, level_min, like_s, limit, offset, lang_s)
		})?;

		Ok(ok_json(entries))
	}));

	ffi_out_json(FfiCode::InternalError, out_json, run)
}

/// 获取日志统计。
#[no_mangle]
pub extern "C" fn cb_logs_stats(h: cb_handle, out_json: *mut *const c_char) -> i32 {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let stats = entry.core().with_log_store(|log_store| log_store.stats())?;

		Ok(ok_json(stats))
	}));

	ffi_out_json(FfiCode::InternalError, out_json, run)
}

/// 获取来源统计（component 和 category 的列表及计数）。
#[no_mangle]
pub extern "C" fn cb_logs_source_stats(h: cb_handle, out_json: *mut *const c_char) -> i32 {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		let stats = entry
			.core()
			.with_log_store(|log_store| log_store.get_source_stats())?;

		Ok(ok_json(stats))
	}));

	ffi_out_json(FfiCode::InternalError, out_json, run)
}

/// 删除指定时间之前的日志，`out_deleted` 返回删除条数。
#[no_mangle]
pub extern "C" fn cb_logs_delete_before(
	h: cb_handle,
	cutoff_ms: i64,
	out_deleted: *mut i64,
) -> i32 {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<i64> {
		let entry = enter(h)?;
		let deleted = entry
			.core()
			.with_log_store(|log_store| log_store.delete_before(cutoff_ms))?;
		Ok(deleted)
	}));

	ffi_out_i64(out_deleted, run)
}

/// 按 ID 列表删除日志，`out_deleted` 返回删除条数。
#[no_mangle]
pub extern "C" fn cb_logs_delete_by_ids(
	h: cb_handle,
	ids_json: *const c_char,
	out_deleted: *mut i64,
) -> i32 {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<i64> {
		let entry = enter(h)?;
		let ids_json_str = cstr_to_str(ids_json)?;
		let ids: Vec<i64> = serde_json::from_str(ids_json_str)
			.map_err(|e| FfiError::invalid_msg(format!("invalid ids_json: {e}")))?;

		let deleted = entry
			.core()
			.with_log_store(|log_store| log_store.delete_by_ids(&ids))?;
		Ok(deleted)
	}));

	ffi_out_i64(out_deleted, run)
}

// ============================================================================
// 维护 / 导出（4 个符号）
// ============================================================================

/// `cb_export_backup` 请求 DTO。
///
/// 入参：`{"dest_dir":"D:\\ClipBridgeBackups\\2026-01-01","include_content":false}`
/// - `dest_dir` 必填，必须是空目录或不存在的路径；
/// - `include_content` 缺省 false（只导出元数据与日志）。
#[derive(serde::Deserialize)]
struct ExportBackupDto {
	dest_dir: String,
	#[serde(default)]
	include_content: bool,
}

/// 维护：导出本机数据为备份目录（恢复入口是同级的 [`cb_restore_backup`]）。
///
/// 成功：`{"ok":true,"data":{"dest":"...","core_db_bytes":...,"logs_db_bytes":...,
/// "content_bytes":...,"items":...,"history":...,"created_at_ms":...}}`。
/// 目标必须是空目录或不存在；语义与形状**未因恢复入口而改变**（`data` 仍是
/// `BackupInfo`，见三份头文件）。
#[no_mangle]
pub extern "C" fn cb_export_backup(h: cb_handle, request_json: *const c_char) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;

		let json_str = cstr_to_str(request_json)?;
		let req: ExportBackupDto = serde_json::from_str(json_str)
			.map_err(|e| FfiError::invalid_msg(format!("invalid backup request json: {e}")))?;

		let info = entry
			.core()
			.export_backup(Path::new(&req.dest_dir), req.include_content)?;

		Ok(ok_json(info))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 维护：清空核心数据库（`history`/`items`/`content_cache`/`trusted_peers`/`peer_rules`）。
///
/// 走 `Core::clear_core_db()`（内部经 `StoreHandle` 命令面，§4.3.3：FFI 不触碰
/// `Inner`）。语义：**设备需重新配对**（身份表按设计清空），与 v2 的“整库重建”
/// 相比只清行、不重建 schema。
#[no_mangle]
pub extern "C" fn cb_clear_core_db(h: cb_handle) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		// 句柄语义优先：失效句柄仍然是 CORE_SHUTTING_DOWN。
		let entry = enter(h)?;
		entry.core().clear_core_db()?;
		Ok(ok_json(serde_json::json!({ "ok": true })))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 维护：清空日志数据库。
#[no_mangle]
pub extern "C" fn cb_clear_logs_db(h: cb_handle) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let entry = enter(h)?;
		entry
			.core()
			.with_log_store(|log_store| log_store.clear_logs_db())?;
		Ok(ok_json(serde_json::json!({ "ok": true })))
	}));

	ffi_result(FfiCode::InternalError, run)
}

/// 维护：**pre-init** 覆盖式灾难恢复（F3：备份 → 目标目录的原子替换）。
///
/// **没有 `cb_handle`**：与 [`cb_init`] 同级的静态入口。恢复必须在 Core 未运行时
/// （`cb_init` 之前 / `cb_shutdown` 之后）执行——它会把 `data_dir` 整个换掉，
/// 运行中的执行体脚下的地板不能换。因此本入口不注册句柄、不启动 runtime、不发任何事件。
///
/// `cfg_json`：`{"backup_dir":"...","data_dir":"...","cache_dir":"...","overwrite":false}`
/// - `backup_dir`：`cb_export_backup` 产出的目录。完整性要求 `core.db` 可打开且
///   `user_version` 在支持范围内、`logs.db` 存在；`cache/` 内容镜像**可选**——
///   `include_content=false` 的元数据-only 备份同样可恢复（“有元数据、无内容”是合法
///   状态：恢复后 `content_cache.present` 由 `cb_init` 的启动对账改成 0，正文可按需
///   从对端重拉）；
/// - `data_dir` / `cache_dir`：目标目录（与 `cb_init` 的同名字段一致；真实布局里
///   `cache_dir` 就在 `data_dir` 之下）；
/// - `overwrite`：目标 `data_dir` 已有数据时必须显式 `true`，否则拒绝（缺省 `false`）。
///
/// 成功：`{"ok":true,"data":{"data_dir":"...","cache_dir":"...","core_db_bytes":N,
/// "logs_db_bytes":N,"content_bytes":N,"replaced_existing":bool,"created_at_ms":N}}`。
/// `content_bytes` 是实际合并进 `cache_dir` 的 CAS 字节数（元数据-only 恢复为 0）。
///
/// 失败（**都不动目标目录**，除非明确说明）：
/// - `INVALID_MESSAGE`：`cfg_json` 语法/字段错、路径未过白名单（穿越/空白/根路径）、
///   备份缺 `core.db`/`logs.db`（或 `core.db` 打不开、`user_version` 超出
///   `1..=SCHEMA_VERSION`、`cache` 存在但不是目录）、目标已有数据但没给 `overwrite`；
/// - `CORE_BUSY`（`retryable=true`，§4.7.2）：目标 `core.db` 正被运行的 Core 独占；
///   只探测、不强删、不半途覆盖——关掉 Core 后重试即可；
/// - `INTERNAL_ERROR`：路径/IO 层面的真实失败（例如目录不可写）。
///
/// 原子性：先复制到 `data_dir` 同级的 `*.restore-partial`，再 `rename` 原子替换，
/// 发布失败会把旧目录 `rename` 回原位；不存在“半新半旧”的目录。内容缓存
/// （`cache/{blobs,files,downloads}`）存在时**尽力合并**（CAS 按 sha256 寻址、幂等），
/// 缺失由 `cb_init` 的启动对账改成 `present=0`，不影响持久数据的正确性。
#[no_mangle]
pub extern "C" fn cb_restore_backup(cfg_json: *const c_char) -> *const c_char {
	let run = panic::catch_unwind(AssertUnwindSafe(|| -> anyhow::Result<String> {
		let cfg_s = cstr_to_str(cfg_json)?;
		// 路径白名单与 `cb_init` 共用同一个边界（`parse_cfg` 的同一层），见 `marshal`。
		let cfg = parse_restore_cfg(cfg_s)?;

		let info = cb_core::api::restore_backup(
			&cfg.backup_dir,
			&cfg.data_dir,
			&cfg.cache_dir,
			cfg.overwrite,
		)?;
		Ok(ok_json(info))
	}));

	ffi_result(FfiCode::InternalError, run)
}

// ============================================================================
// 内部辅助
// ============================================================================

/// 可选出参：NULL → `None`，否则按 UTF-8 借出。
fn optional_cstr<'a>(p: *const c_char) -> anyhow::Result<Option<&'a str>> {
	if p.is_null() {
		Ok(None)
	} else {
		Ok(Some(cstr_to_str(p)?))
	}
}

/// 把 C ABI 的 `u64` 历史游标投影成 `history_id`（SQLite INTEGER / i64）。
///
/// `None` 与 `Some(0)` 都是“未指定”（首拉 / 另一方向），与 Core 的 `after_seq`
/// 归一化口径一致；超出 `i64` 可表示范围 → `INVALID_MESSAGE`，不静默截断成
/// `i64::MAX`（那会把“游标越界”伪装成“没有更新/更旧的行”，静默漏数据）。
fn history_cursor(value: Option<u64>, field: &'static str) -> anyhow::Result<Option<i64>> {
	match value {
		None | Some(0) => Ok(None),
		Some(seq) => i64::try_from(seq).map(Some).map_err(|_| {
			FfiError::invalid_msg(format!("{field} out of range for history_id: {seq}"))
		}),
	}
}

/// 解析 `cb_list_peers` 的 `query_json`，只关心 `after_seq`（其余字段忽略，§4.5.3）。
///
/// NULL / 空串 / `{}` / `{"after_seq":null}` 都表示首拉（`None`）；非数字一律
/// `INVALID_MESSAGE`，不静默当成 0。
///
/// **顶层必须是 JSON 对象**（B1 入参 fail-closed）：`[1,2]` / `"x"` / `null` 这类
/// 形态以前会被 `value.get("after_seq")` 静默当成首拉，把“调用方传错参数”伪装成
/// “没有增量”，于是外壳永远拿不到新设备。
fn parse_after_seq(query_json: *const c_char) -> anyhow::Result<Option<u64>> {
	let Some(raw) = optional_cstr(query_json)? else {
		return Ok(None);
	};
	if raw.trim().is_empty() {
		return Ok(None);
	}
	let value: serde_json::Value = serde_json::from_str(raw)
		.map_err(|e| FfiError::invalid_msg(format!("invalid query_json: {e}")))?;
	let Some(object) = value.as_object() else {
		return Err(FfiError::invalid_msg(
			"invalid query_json: expected a JSON object (e.g. {\"after_seq\":123})",
		));
	};
	match object.get("after_seq") {
		None | Some(serde_json::Value::Null) => Ok(None),
		Some(serde_json::Value::Number(n)) => n
			.as_u64()
			.map(Some)
			.ok_or_else(|| FfiError::invalid_msg("after_seq must be a non-negative integer")),
		Some(_) => Err(FfiError::invalid_msg(
			"after_seq must be a non-negative integer",
		)),
	}
}

/// 解析 `cb_run_gc` 的 `reason_json`：`"Manual"` / `"CacheLimit"` / `"HistoryLimit"`。
///
/// 允许传 NULL（= `"Manual"`），也接受裸标识符（便于命令行/调试）；其他值一律
/// `INVALID_MESSAGE`，不把未知 reason 透传给 Core（避免出现“无主”的 GC 分类）。
fn parse_gc_reason(reason_json: *const c_char) -> anyhow::Result<String> {
	let Some(raw) = optional_cstr(reason_json)? else {
		return Ok("Manual".to_owned());
	};
	let raw = raw.trim();
	if raw.is_empty() {
		return Ok("Manual".to_owned());
	}
	let reason = if raw.starts_with('"') {
		serde_json::from_str::<String>(raw)
			.map_err(|e| FfiError::invalid_msg(format!("invalid reason_json: {e}")))?
	} else {
		raw.to_owned()
	};
	let valid = matches!(reason.as_str(), "Manual" | "CacheLimit" | "HistoryLimit");
	if !valid {
		return Err(FfiError::invalid_msg(format!(
			"invalid gc reason: {reason} (expected Manual|CacheLimit|HistoryLimit)"
		)));
	}
	Ok(reason)
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::ffi::{CStr, CString};
	use std::path::{Path, PathBuf};

	extern "C" fn noop_event(_json: *const c_char, _user: *mut c_void) {}

	fn temp_root(tag: &str) -> PathBuf {
		// 时间只有 `cb_core::util::time` 一个来源（§4.11.2 #5：禁止直接
		// `SystemTime::now`）；再加进程 id 与尝试序号，避免并行/重复运行撞名。
		let root = std::env::temp_dir().join(format!(
			"cb-ffi-init-{tag}-{}-{}",
			std::process::id(),
			cb_core::util::now_ms()
		));
		std::fs::create_dir_all(&root).expect("temp root");
		root
	}

	fn cfg_json(data_dir: &Path, cache_dir: &Path) -> CString {
		let json = serde_json::json!({
			"device_id": "dev-ffi",
			"device_name": "dev",
			"account_uid": "acct-ffi",
			"account_password": "test_password",
			"disable_network": true,
			"data_dir": data_dir.to_string_lossy(),
			"cache_dir": cache_dir.to_string_lossy(),
		})
		.to_string();
		CString::new(json).expect("cfg json has no NUL")
	}

	/// `CString` 包装（测试里每一次 `cb_*` 入参都要有稳定的生命周期）。
	fn cstr(s: &str) -> CString {
		CString::new(s).expect("test input has no NUL")
	}

	fn envelope(ptr: *const c_char) -> serde_json::Value {
		assert!(!ptr.is_null(), "cb_* returned NULL");
		let json = unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() };
		cb_free_string(ptr);
		serde_json::from_str(&json)
			.unwrap_or_else(|e| panic!("invalid envelope json ({e}): {json}"))
	}

	/// 事件收件箱：`cb_init` 的回调把每条事件原样存进来（B1 用它对账事件信封）。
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
		/// 取走并清空当前已捕获的事件（保持顺序）。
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
			let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
			loop {
				if let Some(event) = self
					.take()
					.into_iter()
					.find(|event| event["type"] == serde_json::json!(ty))
				{
					return event;
				}
				assert!(
					std::time::Instant::now() < deadline,
					"event {ty} did not arrive within 10s"
				);
				std::thread::sleep(std::time::Duration::from_millis(10));
			}
		}
	}

	/// `cb_init` 一次（带事件捕获）并返回 `(handle, instance_id, root)`。
	///
	/// `capture` 必须由调用方持有并**按引用**传入：回调里存的是它的地址，按值返回
	/// 会把这个局部变量搬走、留下悬垂指针（测试进程直接 AccessViolation）。
	fn init_with_capture(capture: &EventCapture, tag: &str) -> (cb_handle, String, PathBuf) {
		let root = temp_root(tag);
		let cfg = cfg_json(&root.join("data"), &root.join("cache"));
		let user = capture as *const EventCapture as *mut c_void;

		let init = envelope(cb_init(cfg.as_ptr(), capture_event, user));
		assert_eq!(init["ok"], serde_json::json!(true), "cb_init: {init}");
		let instance_id = init["data"]["instance_id"]
			.as_str()
			.expect("data.instance_id must be a string")
			.to_owned();
		let handle: cb_handle = init["data"]["handle"]
			.as_str()
			.expect("data.handle must be a decimal string")
			.parse()
			.expect("data.handle must parse as u64");
		(handle, instance_id, root)
	}

	/// 构造一条 `snapshot_json`（文本，可指定 `share_mode`）。
	fn text_snapshot(text: &str, share_mode: &str) -> CString {
		let json = serde_json::json!({
			"type": "ClipboardSnapshot",
			"ts_ms": cb_core::util::now_ms(),
			"kind": "text",
			"share_mode": share_mode,
			"text": { "utf8": text },
		})
		.to_string();
		CString::new(json).expect("snapshot json has no NUL")
	}

	/// 同上，但 `ts_ms` 由调用方钉死（F2 的时间范围过滤需要可预期的
	/// `items.created_ts_ms`，不能靠 `now_ms` 赌两次调用不在同一毫秒）。
	fn text_snapshot_at(text: &str, ts_ms: i64) -> CString {
		let json = serde_json::json!({
			"type": "ClipboardSnapshot",
			"ts_ms": ts_ms,
			"kind": "text",
			"share_mode": "local_only",
			"text": { "utf8": text },
		})
		.to_string();
		CString::new(json).expect("snapshot json has no NUL")
	}

	/// `cb_list_history(handle, query_json)` 的 JSON 形参包装。
	fn list_history(handle: cb_handle, query: serde_json::Value) -> serde_json::Value {
		let raw = CString::new(query.to_string()).expect("query json has no NUL");
		envelope(cb_list_history(handle, raw.as_ptr()))
	}

	/// `data.items[]` 的 item_id（保持返回顺序）。
	fn item_ids(page: &serde_json::Value) -> Vec<String> {
		page["data"]["items"]
			.as_array()
			.unwrap_or_else(|| panic!("data.items 必须是数组: {page}"))
			.iter()
			.map(|item| {
				item["item_id"]
					.as_str()
					.expect("items[].item_id")
					.to_owned()
			})
			.collect()
	}

	/// B1（P0 回归）：`cb_init` 的 `instance_id`、`cb_get_status` 的同名字段与
	/// **事件信封**的 `instance_id` 必须是同一个值。
	///
	/// 旧实现给同一个 Core 发了两个 UUID（FFI 自造的给 `cb_init`，核心 sink 的进
	/// 事件信封），外壳（`EventPumpService.cs`）一比就判定“Core 重建”并清空投影。
	#[test]
	fn cb_init_and_event_envelope_share_one_instance_id() {
		let capture = EventCapture::default();
		let (handle, instance_id, root) = init_with_capture(&capture, "instance-id");

		let status = envelope(cb_get_status(handle));
		assert_eq!(
			status["data"]["instance_id"].as_str(),
			Some(instance_id.as_str()),
			"cb_get_status 不得把核心的 instance_id 覆盖成第二个值: {status}"
		);

		// 触发一条事件：本地摄入的结算事件（异步管道）。
		let snapshot = text_snapshot("instance id probe", "default");
		let ack = envelope(cb_ingest_local_copy(handle, snapshot.as_ptr()));
		assert_eq!(ack["ok"], serde_json::json!(true), "ingest: {ack}");

		let event = capture.wait_for("ITEM_META_ADDED");
		assert_eq!(
			event["instance_id"].as_str(),
			Some(instance_id.as_str()),
			"事件信封的 instance_id 必须与 cb_init 返回值同源（B1）"
		);

		assert_eq!(envelope(cb_shutdown(handle))["ok"], serde_json::json!(true));
		let _ = std::fs::remove_dir_all(&root);
	}

	/// B1（P0 回归）：`share_mode = "local_only"` 的摄入**被受理**（不是拒绝），
	/// 且结算事件把“没有出网”投影成 `policy.broadcast_meta = false`；`default`
	/// 则是 `true`。
	#[test]
	fn local_only_share_mode_skips_metadata_broadcast() {
		let capture = EventCapture::default();
		let (handle, _instance_id, root) = init_with_capture(&capture, "local-only");

		for (share_mode, expected) in [("local_only", false), ("default", true)] {
			let snapshot = text_snapshot(&format!("share-mode probe {share_mode}"), share_mode);
			let ack = envelope(cb_ingest_local_copy(handle, snapshot.as_ptr()));
			assert_eq!(
				ack["ok"],
				serde_json::json!(true),
				"share_mode={share_mode} 必须被受理（local_only 只是不广播，不是拒绝）: {ack}"
			);

			let event = capture.wait_for("ITEM_META_ADDED");
			assert_eq!(
				event["payload"]["policy"]["broadcast_meta"],
				serde_json::json!(expected),
				"share_mode={share_mode} 的结算事件必须投影 broadcast_meta={expected}"
			);
		}

		assert_eq!(envelope(cb_shutdown(handle))["ok"], serde_json::json!(true));
		let _ = std::fs::remove_dir_all(&root);
	}

	/// B1：`share_mode` → 广播闸门的映射表（`local_only` 是唯一例外）。
	#[test]
	fn share_mode_maps_local_only_to_no_broadcast() {
		assert!(!share_mode_broadcasts_meta(ShareMode::LocalOnly));
		assert!(share_mode_broadcasts_meta(ShareMode::Default));
		assert!(share_mode_broadcasts_meta(ShareMode::Force));
	}

	/// B1（入参 fail-closed）：`cb_list_peers` 的顶层不是 JSON 对象时必须
	/// `INVALID_MESSAGE`——不能静默当首拉，把“参数传错”伪装成“没有增量”。
	#[test]
	fn cb_list_peers_rejects_non_object_query_json() {
		let capture = EventCapture::default();
		let (handle, _instance_id, root) = init_with_capture(&capture, "peers-query");

		for bad in [r#"[1,2]"#, r#""after_seq""#, "null", "42"] {
			let query = CString::new(bad).expect("query has no NUL");
			let v = envelope(cb_list_peers(handle, query.as_ptr()));
			assert_eq!(
				v["ok"],
				serde_json::json!(false),
				"query {bad} 必须被拒绝: {v}"
			);
			assert_eq!(
				v["error"]["code"],
				serde_json::json!("INVALID_MESSAGE"),
				"query {bad}: {v}"
			);
		}

		// NULL / 空串 / `{}` 仍然是首拉（不改变既有契约）。
		assert_eq!(
			envelope(cb_list_peers(handle, std::ptr::null()))["ok"],
			serde_json::json!(true)
		);
		let empty = CString::new("{}").expect("query has no NUL");
		assert_eq!(
			envelope(cb_list_peers(handle, empty.as_ptr()))["ok"],
			serde_json::json!(true)
		);

		assert_eq!(envelope(cb_shutdown(handle))["ok"], serde_json::json!(true));
		let _ = std::fs::remove_dir_all(&root);
	}

	/// F2（§4.8.8）：`cb_list_history` 的四个过滤字段端到端生效（`kind` /
	/// `device_id` / 闭区间 `from_ms..=to_ms`），非法取值一律 `INVALID_MESSAGE`
	/// —— fail-closed，绝不静默忽略成“全量”。
	#[test]
	fn cb_list_history_applies_filters_and_rejects_invalid_values() {
		let capture = EventCapture::default();
		let (handle, _instance_id, root) = init_with_capture(&capture, "history-filters");
		let base = cb_core::util::now_ms();

		// 3 条 text，`created_ts_ms` 精确可控：base / base+1000 / base+2000。
		let mut item_by_ts: Vec<(i64, String)> = Vec::new();
		for (i, text) in ["filter a", "filter b", "filter c"].iter().enumerate() {
			let ts = base + i64::try_from(i).expect("small index") * 1_000;
			let snapshot = text_snapshot_at(text, ts);
			let ack = envelope(cb_ingest_local_copy(handle, snapshot.as_ptr()));
			assert_eq!(ack["ok"], serde_json::json!(true), "ingest {text}: {ack}");
			// 摄入是异步管道：等结算事件再查询，否则可能读到空页（不能靠 sleep 赌）。
			let event = capture.wait_for("ITEM_META_ADDED");
			let item_id = event["payload"]["meta"]["item_id"]
				.as_str()
				.expect("ITEM_META_ADDED.meta.item_id")
				.to_owned();
			assert_eq!(
				event["payload"]["meta"]["created_ts_ms"].as_i64(),
				Some(ts),
				"前提：created_ts_ms 必须等于快照的 ts_ms"
			);
			item_by_ts.push((ts, item_id));
		}

		// 1. 不过滤：三条全在，且返回结构不变（F2 的硬约束）。
		let unfiltered = list_history(handle, serde_json::json!({ "limit": 10 }));
		assert_eq!(unfiltered["ok"], serde_json::json!(true), "{unfiltered}");
		assert_eq!(item_ids(&unfiltered).len(), 3);
		for key in ["items", "deleted", "next_seq", "prev_seq", "has_more"] {
			assert!(
				unfiltered["data"].get(key).is_some(),
				"data 缺字段 `{key}`：{unfiltered}"
			);
		}

		// 2. kind 过滤：text 命中全部；image / file_list 命中空集（不是忽略条件）。
		for (kind, expected) in [("text", 3), ("image", 0), ("file_list", 0)] {
			let page = list_history(handle, serde_json::json!({ "kind": kind, "limit": 10 }));
			assert_eq!(page["ok"], serde_json::json!(true), "kind={kind}: {page}");
			assert_eq!(
				item_ids(&page).len(),
				expected,
				"kind={kind} 的过滤结果不符合预期: {page}"
			);
		}

		// 3. device_id 过滤：本机摄入的 owner 就是 cfg.device_id。
		let own = list_history(
			handle,
			serde_json::json!({ "device_id": "dev-ffi", "limit": 10 }),
		);
		assert_eq!(item_ids(&own).len(), 3, "{own}");
		let unknown = list_history(
			handle,
			serde_json::json!({ "device_id": "dev-unknown", "limit": 10 }),
		);
		assert!(item_ids(&unknown).is_empty(), "{unknown}");

		// 4. 时间范围是**闭区间**：等于 from_ms / 等于 to_ms 都命中。
		let first_ts = item_by_ts[0].0;
		let second_ts = item_by_ts[1].0;
		let point = list_history(
			handle,
			serde_json::json!({ "from_ms": second_ts, "to_ms": second_ts, "limit": 10 }),
		);
		assert_eq!(
			item_ids(&point),
			vec![item_by_ts[1].1.clone()],
			"from_ms == to_ms 是单点闭区间: {point}"
		);
		let edge = list_history(
			handle,
			serde_json::json!({ "from_ms": first_ts, "to_ms": second_ts, "limit": 10 }),
		);
		assert_eq!(
			item_ids(&edge),
			vec![item_by_ts[1].1.clone(), item_by_ts[0].1.clone()],
			"两端点都必须命中（倒序）: {edge}"
		);
		let empty = list_history(
			handle,
			serde_json::json!({ "from_ms": first_ts + 1, "to_ms": second_ts - 1, "limit": 10 }),
		);
		assert!(item_ids(&empty).is_empty(), "区间内没有行 → 空页: {empty}");
		assert_eq!(empty["data"]["has_more"], serde_json::json!(false));

		// 5. 过滤 + 分页：limit=2 时 has_more 只由匹配行决定，翻页不重不漏。
		let page1 = list_history(handle, serde_json::json!({ "kind": "text", "limit": 2 }));
		assert_eq!(item_ids(&page1).len(), 2, "{page1}");
		assert_eq!(
			page1["data"]["has_more"],
			serde_json::json!(true),
			"{page1}"
		);
		let prev_seq = page1["data"]["prev_seq"]
			.as_i64()
			.expect("has_more=true 时必须给 prev_seq");
		let page2 = list_history(
			handle,
			serde_json::json!({ "kind": "text", "limit": 2, "before_seq": prev_seq }),
		);
		assert_eq!(item_ids(&page2).len(), 1, "{page2}");
		assert_eq!(
			page2["data"]["has_more"],
			serde_json::json!(false),
			"{page2}"
		);
		assert!(
			page2["data"]["prev_seq"].is_null(),
			"到最旧后 prev_seq 必须是 null: {page2}"
		);

		// 6. 非法取值 → INVALID_MESSAGE（fail-closed，与 cb_list_peers 一致）。
		for (query, why) in [
			(serde_json::json!({ "kind": "file" }), "未知 kind"),
			(serde_json::json!({ "kind": "" }), "空 kind"),
			(serde_json::json!({ "device_id": "" }), "空 device_id"),
			(
				serde_json::json!({ "from_ms": 200, "to_ms": 100 }),
				"from_ms > to_ms",
			),
		] {
			let rejected = list_history(handle, query);
			assert_eq!(
				rejected["ok"],
				serde_json::json!(false),
				"{why} 必须被拒绝: {rejected}"
			);
			assert_eq!(
				rejected["error"]["code"],
				serde_json::json!("INVALID_MESSAGE"),
				"{why}: {rejected}"
			);
		}

		assert_eq!(envelope(cb_shutdown(handle))["ok"], serde_json::json!(true));
		let _ = std::fs::remove_dir_all(&root);
	}

	/// B1（安全开关 fail-closed）：未知的 `app_config.global_policy` 必须被拒绝，
	/// 不能静默回落 `AllowAll`（一个笔误就能把“已禁用分享”翻成“全放行”）。
	#[test]
	fn parse_cfg_rejects_unknown_global_policy() {
		fn cfg_with_policy(policy: Option<&str>) -> String {
			let mut value = serde_json::json!({
				"device_id": "dev-ffi",
				"device_name": "dev",
				"account_uid": "acct-ffi",
				"account_password": "test_password",
				"data_dir": "data",
				"cache_dir": "cache",
			});
			if let Some(policy) = policy {
				value["app_config"] = serde_json::json!({ "global_policy": policy });
			}
			value.to_string()
		}

		// 合法值（含字段缺省 = `AppConfig::default()` 的 AllowAll）都照旧可用。
		for policy in [None, Some("AllowAll")] {
			let parsed = crate::marshal::parse_cfg(&cfg_with_policy(policy))
				.unwrap_or_else(|e| panic!("global_policy={policy:?} 必须被接受: {e:#}"));
			assert_eq!(
				parsed.app_config.global_policy,
				cb_core::api::GlobalPolicy::AllowAll
			);
		}
		let deny = crate::marshal::parse_cfg(&cfg_with_policy(Some("DenyAll")))
			.expect("DenyAll 必须被接受");
		assert_eq!(
			deny.app_config.global_policy,
			cb_core::api::GlobalPolicy::DenyAll
		);

		// 未知值是参数错误（fail-closed），不是静默 AllowAll。
		let error = crate::marshal::parse_cfg(&cfg_with_policy(Some("AllowAlll")))
			.expect_err("拼错的 global_policy 必须被拒绝");
		assert!(
			format!("{error:#}").contains("global_policy"),
			"错误消息必须点名 global_policy: {error:#}"
		);
	}

	/// H3：init 失败**不再 panic**，而是 `INTERNAL_ERROR` + 指名道姓的失败步骤；
	/// 修好路径后同一进程可直接重试（上一次失败已逆序回滚已建立的执行体）。
	#[test]
	fn cb_init_maps_init_error_to_internal_error_and_can_retry() {
		let root = temp_root("map");
		// data_dir 指向一个**普通文件**：LogStore::open 必然失败，且与平台权限模型无关。
		let unusable_data_dir = root.join("data-is-a-file");
		std::fs::write(&unusable_data_dir, b"not a directory").expect("write sentinel file");
		let cache_dir = root.join("cache");

		let cfg = cfg_json(&unusable_data_dir, &cache_dir);
		let first = envelope(cb_init(cfg.as_ptr(), noop_event, std::ptr::null_mut()));
		assert_eq!(first["ok"], serde_json::json!(false));
		assert_eq!(first["error"]["code"], "INTERNAL_ERROR");
		assert_eq!(first["error"]["scope"], "Ffi");
		assert_eq!(first["error"]["retryable"], serde_json::json!(false));
		let message = first["error"]["message"]
			.as_str()
			.expect("error.message must be a string");
		assert!(
			message.contains("core init failed at step `logs.open`"),
			"message 必须写清哪一步失败: {message}"
		);

		// 同一进程、同一 cache_dir，换成合法 data_dir 后重试必须成功。
		let data_dir = root.join("data");
		let cfg = cfg_json(&data_dir, &cache_dir);
		let second = envelope(cb_init(cfg.as_ptr(), noop_event, std::ptr::null_mut()));
		assert_eq!(
			second["ok"],
			serde_json::json!(true),
			"second cb_init: {second}"
		);
		let handle: cb_handle = second["data"]["handle"]
			.as_str()
			.expect("data.handle is a decimal string")
			.parse()
			.expect("data.handle parses as u64");
		assert_eq!(envelope(cb_shutdown(handle))["ok"], serde_json::json!(true));

		let _ = std::fs::remove_dir_all(&root);
	}

	/// F3（端到端）：`cb_export_backup` → `cb_restore_backup` → `cb_init`，
	/// 历史条数必须一致；恢复入口**不注册句柄**（返回值里没有 `handle`）。
	#[test]
	fn cb_restore_backup_round_trips_an_exported_backup() {
		let capture = EventCapture::default();
		let (handle, _instance_id, root) = init_with_capture(&capture, "restore-backup");

		// 导出的是**同步快照**：先把那条数据等到落库，否则备份里没有它。
		let snapshot = text_snapshot("restore me", "default");
		let ack = envelope(cb_ingest_local_copy(handle, snapshot.as_ptr()));
		assert_eq!(ack["ok"], serde_json::json!(true), "ingest: {ack}");
		capture.wait_for("ITEM_META_ADDED");

		let backup_dir = root.join("backup-for-restore");
		let req = cstr(
			&serde_json::json!({
				"dest_dir": backup_dir.display().to_string(),
				"include_content": true,
			})
			.to_string(),
		);
		let exported = envelope(cb_export_backup(handle, req.as_ptr()));
		assert_eq!(
			exported["ok"],
			serde_json::json!(true),
			"export: {exported}"
		);
		assert_eq!(envelope(cb_shutdown(handle))["ok"], serde_json::json!(true));

		let target_data = root.join("restored-data");
		let target_cache = root.join("restored-cache");
		let restore_cfg = cstr(
			&serde_json::json!({
				"backup_dir": backup_dir.display().to_string(),
				"data_dir": target_data.display().to_string(),
				"cache_dir": target_cache.display().to_string(),
			})
			.to_string(),
		);
		let restored = envelope(cb_restore_backup(restore_cfg.as_ptr()));
		assert_eq!(
			restored["ok"],
			serde_json::json!(true),
			"restore: {restored}"
		);
		assert_eq!(
			restored["data"]["replaced_existing"],
			serde_json::json!(false),
			"空目标不得报告替换: {restored}"
		);
		assert!(
			restored["data"]["core_db_bytes"].as_u64().unwrap_or(0) > 0,
			"core_db_bytes 必须如实报告: {restored}"
		);
		assert!(
			restored["data"].get("handle").is_none(),
			"恢复是静态入口：不得注册句柄（{restored}）"
		);

		// 恢复后的目录必须能真的 cb_init 起来，且历史里就是那一条。
		let init_cfg = cfg_json(&target_data, &target_cache);
		let user = &capture as *const EventCapture as *mut c_void;
		let reinit = envelope(cb_init(init_cfg.as_ptr(), capture_event, user));
		assert_eq!(reinit["ok"], serde_json::json!(true), "re-init: {reinit}");
		let restored_handle: cb_handle = reinit["data"]["handle"]
			.as_str()
			.expect("data.handle must be a decimal string")
			.parse()
			.expect("data.handle must parse as u64");
		let empty = cstr("{}");
		let page = envelope(cb_list_history(restored_handle, empty.as_ptr()));
		assert_eq!(page["ok"], serde_json::json!(true), "history: {page}");
		assert_eq!(
			page["data"]["items"].as_array().map(Vec::len),
			Some(1),
			"恢复后的历史条数必须与备份一致: {page}"
		);
		assert_eq!(
			envelope(cb_shutdown(restored_handle))["ok"],
			serde_json::json!(true)
		);

		let _ = std::fs::remove_dir_all(&root);
	}

	/// F3：恢复入口的错误码投影（§4.8.6 A）。`CORE_BUSY` 的**真实锁**场景在
	/// `cb_core` 侧（`api/tests/export_backup.rs`）验证，这里锁住线格式与
	/// “参数/备份问题的失败原因必须是 `INVALID_MESSAGE`”。
	#[test]
	fn cb_restore_backup_maps_rejections_to_invalid_message() {
		let root = temp_root("restore-reject");
		let data_dir = root.join("data");
		let cache_dir = root.join("cache");

		// NULL：参数错误（不是 panic）。
		let v = envelope(cb_restore_backup(std::ptr::null()));
		assert_eq!(v["error"]["code"], serde_json::json!("INVALID_MESSAGE"));

		// 缺字段 / 类型错。
		for bad in [
			"{}",
			r#"{"backup_dir":"b","data_dir":"d"}"#,
			"[]",
			"not json",
		] {
			let raw = cstr(bad);
			let v = envelope(cb_restore_backup(raw.as_ptr()));
			assert_eq!(
				v["error"]["code"],
				serde_json::json!("INVALID_MESSAGE"),
				"cfg {bad} 必须是 INVALID_MESSAGE: {v}"
			);
		}

		// 路径白名单：穿越 / 根路径 / 备份目录 == 目标。
		for bad in [
			serde_json::json!({"backup_dir":"../escape","data_dir":"d","cache_dir":"c"}),
			serde_json::json!({"backup_dir":"/","data_dir":"d","cache_dir":"c"}),
			serde_json::json!({"backup_dir":"same","data_dir":"same","cache_dir":"c"}),
		] {
			let raw = cstr(&bad.to_string());
			let v = envelope(cb_restore_backup(raw.as_ptr()));
			assert_eq!(
				v["error"]["code"],
				serde_json::json!("INVALID_MESSAGE"),
				"cfg {bad} 必须是 INVALID_MESSAGE: {v}"
			);
		}

		// 空白备份目录（存在但没有 core.db/logs.db/cache）：备份不完整 → INVALID_MESSAGE，
		// 且目标目录不能被创建出来。
		let empty_backup = root.join("empty-backup");
		std::fs::create_dir_all(&empty_backup).expect("create empty backup dir");
		let raw = cstr(
			&serde_json::json!({
				"backup_dir": empty_backup.display().to_string(),
				"data_dir": data_dir.display().to_string(),
				"cache_dir": cache_dir.display().to_string(),
			})
			.to_string(),
		);
		let v = envelope(cb_restore_backup(raw.as_ptr()));
		assert_eq!(v["error"]["code"], serde_json::json!("INVALID_MESSAGE"));
		assert_eq!(
			v["error"]["retryable"],
			serde_json::json!(false),
			"参数/备份错误不得标可重试: {v}"
		);
		let message = v["error"]["message"].as_str().unwrap_or_default();
		assert!(
			message.contains("incomplete"),
			"message 必须说清“备份不完整”: {message}"
		);
		assert!(
			!data_dir.exists(),
			"备份不完整时不得创建目标目录: {}",
			data_dir.display()
		);

		let _ = std::fs::remove_dir_all(&root);
	}
}
