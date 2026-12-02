#pragma once
#include <stdint.h>

#ifdef _WIN32
  #define CB_CALL __cdecl
  #ifdef CLIPBRIDGE_CORE_EXPORTS
    #define CB_API __declspec(dllexport)
  #else
    #define CB_API __declspec(dllimport)
  #endif
#else
  #define CB_CALL
  #define CB_API
#endif

#ifdef __cplusplus
extern "C" {
#endif

/* ==================== ABI 版本（4.8.1） ==================== */
#define CB_FFI_ABI_MAJOR 1
#define CB_FFI_ABI_MINOR 0

/* ==================== 句柄（4.8.4） ====================
 * 世代索引，不是指针：(index << 32) | generation。
 * - 0 恒非法；任何入口收到 0 返回 CORE_SHUTTING_DOWN 的 envelope，绝不解引用。
 * - 槽位释放时 generation+1，所有旧句柄自动失效（UAF / double-free / ABA 不可能）。
 * - 不得持久化、不得跨进程或跨机器传递。
 * - 允许同一句柄被多线程并发调用（内部 RwLock + Arc，只共享只读）。
 */
typedef uint64_t cb_handle;
#define CB_HANDLE_INVALID ((cb_handle)0)

/* ==================== 事件回调（4.8.5） ====================
 * - 恒定在 cb-event-pump 单一线程上调用；外壳必须自行 marshal 到 UI 线程。
 * - event_json_utf8 只在回调期间有效，外壳必须立即拷贝。
 * - 回调内禁止同步调用任何 cb_* 入口（重入禁令，见 4.5.2），否则事件泵可能自锁。
 * - 回调必须快：禁止阻塞 I/O 或长计算；重活转发到外壳自己的队列。
 */
typedef void (CB_CALL *cb_on_event_fn)(const char* event_json_utf8, void* user_data);

/* ==================== 统一 envelope（4.7.1 / 4.8.6） ====================
 * 成功: {"ok":true,"data":...}
 * 失败: {"ok":false,"error":{"code":"...","message":"...","scope":"Ffi","retryable":true|false}}
 * 所有返回 const char* 的入口，结果必须由 cb_free_string 释放；不得用 free()/CoTaskMemFree()。
 * code 取自 ErrorCode 枚举（4.7.1），外壳应生成强类型 enum 以查穷尽。
 */

/* ---------------- 生命周期 ---------------- */
CB_API void        CB_CALL cb_get_ffi_version(uint32_t* out_major, uint32_t* out_minor);
/* cfg 内含 data_dir/cache_dir/device_id/account_uid/limits 等（见 4.8.8.1）。
 * 成功: {"ok":true,"data":{"handle":"<u64 十进制字符串>","instance_id":"uuid","event_seq":0}}
 * 失败: Failed 语义（路径/DB 不可用）。
 * 注意：init 内部并发完成 store/cas/net 初始化，并逐阶段发 CORE_PHASE；网络或 CAS 失败降级为
 *      Degraded 而不是失败。外壳可先出窗口再在后台线程调用本函数。 */
CB_API const char* CB_CALL cb_init(const char* cfg_json, cb_on_event_fn on_event, void* user_data);
/* 幂等。六阶段关闭（4.4.9），超时即放弃但保证返回后不再有任何回调。
 * 之后所有入口（除 cb_free_string）返回 CORE_SHUTTING_DOWN。
 * **有界同步**：返回前串完六阶段（每阶段有 deadline）并等事件泵 Quiet，
 * 最坏耗时 <= sum(阶段 deadline) + Quiet（典型 < 2 s）。不保证“立即返回”，
 * 但保证“一定返回”；要非阻塞关闭的外壳请在后台线程调用。 */
CB_API const char* CB_CALL cb_shutdown(cb_handle h);
CB_API void        CB_CALL cb_free_string(const char* s);

/* ---------------- 命令（立即返回；业务结果走事件；4.5.1） ----------------
 * data 形态: {"request_id":"uuid"} | {"transfer_id":"uuid"} | {"accepted":true}
 * 同步失败仅限入口层: INVALID_MESSAGE / CORE_BUSY / STORE_BUSY / CORE_SHUTTING_DOWN / CONTENT_TOO_LARGE
 */

/* 本机复制（命令：投递后立即返回，业务结果走事件）。sha256 与落库/落盘都在 Core 的
 * ingest 管道内完成，绝不在调用线程算哈希。
 * 成功: {"ok":true,"data":{"request_id":"<uuid>"}}（立即返回，不再同步返回 meta）
 * 结果事件: ITEM_META_ADDED{origin:"local"}（policy.request_id 与返回值是同一条 id）
 *           或 INGEST_REJECTED{request_id,code,message}
 * 硬上限（CONTENT_TOO_LARGE）是**入口层同步拒绝**：不投递，因此没有结算事件。 */
CB_API const char* CB_CALL cb_ingest_local_copy(cb_handle h, const char* snapshot_json);

/* 请求正文落地。transfer_id 在边界生成并立即返回，不再等待 NetManager 回包。
 * 结果事件: CONTENT_CACHED / TRANSFER_FAILED / TRANSFER_CANCELLED */
CB_API const char* CB_CALL cb_ensure_content_cached(cb_handle h, const char* req_json);

CB_API const char* CB_CALL cb_cancel_transfer(cb_handle h, const char* transfer_id_json);
CB_API const char* CB_CALL cb_delete_item_local(cb_handle h, const char* item_id_json);
CB_API const char* CB_CALL cb_delete_item_global(cb_handle h, const char* item_id_json);
/* policy_json: {"peer_id":"...","share_to_peer":true,"accept_from_peer":false}；成功后发 PEER_CHANGED */
CB_API const char* CB_CALL cb_set_peer_policy(cb_handle h, const char* policy_json);
CB_API const char* CB_CALL cb_clear_peer_fingerprint(cb_handle h, const char* peer_id_json);
CB_API const char* CB_CALL cb_clear_local_cert(cb_handle h);
CB_API const char* CB_CALL cb_clear_cache(cb_handle h);
/* 目标态新增：主动触发一次 GC。reason_json: "Manual"|"CacheLimit"|"HistoryLimit" */
CB_API const char* CB_CALL cb_run_gc(cb_handle h, const char* reason_json);

/* ---------------- 查询（有界同步，≤ QUERY_DEADLINE；4.5.4） ----------------
 * 必须在非 UI 线程调用。超时返回 QUERY_TIMEOUT 且命令仍在 Core 内继续。
 * 每个可列举对象都支持 after_seq 增量：外壳只需拉“上次 seq 之后的变化”，
 * 禁止每收到一个事件就全量 Refresh（见 4.5.6 / 4.11）。
 * **增量游标 = 上一次查询返回的 next_seq**（每个入口各自的序列，**不可跨入口混用**）；
 * 事件信封里的 seq 只是“有新数据”的唤醒信号，**不能**当 after_seq 用
 * （两者不同源：seq 是事件泵计数器）。见 4.5.6 / 4.8.8。
 * 历史列表的两个游标属于**两个不同的序列**（change_seq 变更序 / history_id 展示序），
 * 见下面历史查询入口的“两个序列不许混用”一节。
 */
/* query_json: {after_seq?:u64, before_seq?:u64, limit:u32,
 *             kind?:string, device_id?:string, from_ms?:i64, to_ms?:i64}
 *   两个游标**互斥**（同时给非 0 值 → INVALID_MESSAGE），一次只选一个方向：
 *   - after_seq：增量（向前）。取上一次返回的 next_seq，返回 change_seq > n 的**升序**页
 *     （按变更顺序；同一 item 在本页折叠成“当前终态”，只会出现在 items 或 deleted
 *     之一，绝不同时出现在两边）；
 *   - before_seq：历史浏览（向后 / LoadMore）。取上一次返回的 prev_seq，
 *     返回 history_id < n 的**倒序**页；
 *   - 两者都不给（或给 0）：首拉，返回最新一页（**倒序**），next_seq = 当前
 *     MAX(change_seq)，把它存下来即建立增量基线。
 * data: {items:[ItemMeta], deleted:[item_id], next_seq:u64, prev_seq:u64|null, has_more:bool}
 *   next_seq：下一次 after_seq 的取值（变更序号 change_seq；本页扫过的最大 change_seq，
 *             没有新变更时保持调用方水位；浏览页不会把它推低）；
 *   prev_seq：下一次 before_seq 的取值（本页最小 history_id，展示序号）；无更旧行或
 *             增量方向为 null，字段**恒存在**（number|null），不是“省略字段”；
 *   has_more：**该方向**是否还有下一页（浏览 = 还有更旧，增量 = 还有更新）。
 *
 * 两个序列（after_seq/next_seq 与 before_seq/prev_seq 各属一个，**不可混用**）：
 *   - after_seq / next_seq = **change_seq**，append-only 变更日志的序号：每次
 *     insert 与 delete 各推进一次（删除含软删与保留策略/TTL 淘汰造成的硬删），
 *     因此**删除也能被增量发现**——这一点是 history_id 做不到的（history_id 是
 *     插入序，删旧条目不给它分配新序号）。
 *   - before_seq / prev_seq = **history_id**，只决定浏览方向下一页的位置（展示排序）。
 *   - 无删除时两者数值常重合，但语义不同：把 next_seq 当 before_seq 用（或反过来）
 *     会漏行或重复；change_seq 也**不是**事件信封里的 seq。
 *
 * 增量能看见什么 / 不能看见什么：
 *   - 能看见：插入（进 items）；软删（进 deleted）；保留策略/TTL 硬删（item 已不在
 *     history 里，仍以 deleted 报出，外壳必须能删掉一个本地不存在的 id）。
 *   - 只保证 **TTL 窗口内**的变更（默认 7 天，到期由 Core 分批裁剪）：滞后超过窗口的
 *     消费者，其水位以下的删除记录已经不存在，**必须做一次全量对账**（首拉 + 本地差集），
 *     不能假设“没收到 deleted 就等于还在”。
 *
 * 过滤字段（四个都可省略；**本版已支持**，谓词作用在 items 侧三列上）：
 *   - kind：'text' | 'image' | 'file_list'（匹配 items.kind，取值同 ItemMeta.kind）；
 *   - device_id：匹配 items.owner_device_id（条目来源设备；本地摄入即本机 device_id）；
 *   - from_ms / to_ms：匹配 items.created_ts_ms，范围 from_ms..=to_ms 是**闭区间**
 *     （等于 from_ms 或等于 to_ms 的行都命中；from_ms == to_ms 是合法单点区间）。
 *   - 过滤**不改变游标语义**：返回的仍是“匹配行”的连续一段，
 *     has_more/prev_seq/next_seq 只由匹配行决定（不会出现短页/空页配错 has_more）。
 *   - 过滤生效时增量方向的 next_seq 只推进到本页最后一条**匹配**变更（被过滤掉的
 *     变更下次会重扫，幂等、不漏行）；items 行已被硬删（保留策略/TTL）的历史行无法
 *     参与 kind/设备/时间判定，因此不会出现在带过滤的 deleted 里（不过滤时照旧报出）。
 *   - **非法取值返回 INVALID_MESSAGE，不静默忽略**：未知 kind（含空串）、空
 *     device_id、from_ms > to_ms、字段类型不对。
 *
 * 其余语义见上面几节；clear_core_db 是整库重置，不逐条记变更：外壳应据
 * instance_id 变化做全量重建。 */
CB_API const char* CB_CALL cb_list_history(cb_handle h, const char* query_json);
CB_API const char* CB_CALL cb_get_item_meta(cb_handle h, const char* item_id_json);
/* query_json: {after_seq?:u64}；data: {peers:[PeerStatus], next_seq:u64}
 * 与旧签名 cb_list_peers(h) 相比增加 query_json 参数（预 v1，无兼容包袱） */
CB_API const char* CB_CALL cb_list_peers(cb_handle h, const char* query_json);
/* data: {instance_id, event_seq, phase, health:{...}, counts:{...}} */
CB_API const char* CB_CALL cb_get_status(cb_handle h);
/* query_json: {start_ts_ms?, end_ts_ms?, bucket_sec?}；0/0 表示 Core 选默认窗口 */
CB_API const char* CB_CALL cb_query_cache_stats(cb_handle h, const char* query_json);
CB_API const char* CB_CALL cb_query_net_stats(cb_handle h, const char* query_json);
CB_API const char* CB_CALL cb_query_activity_stats(cb_handle h, const char* query_json);

/* ---------------- 日志（int 返回 + 出参） ----------------
 * 这是全库唯一的非 const char* 风格，保留原因：需同时返回受影响行数/新 ID。
 * 约定：返回 0 = 成功（out_* 为结果），非 0 = 失败（out_json 为 error envelope）。
 * 日志**不走事件**：删除 LOG_WRITTEN 的设计（4.5.6 约束 1）。
 */
CB_API int CB_CALL cb_logs_write(cb_handle h, int level, const char* component, const char* category,
                                 const char* message_en, const char* message_zh_cn,
                                 const char* exception, const char* props_json,
                                 int64_t ts_utc, int64_t* out_id);
CB_API int CB_CALL cb_logs_query_latest(cb_handle h, int level_min, const char* like, int limit,
                                        const char* lang, const char** out_json);
CB_API int CB_CALL cb_logs_query_after_id(cb_handle h, int64_t after_id, int level_min, const char* like,
                                          int limit, const char* lang, const char** out_json);
CB_API int CB_CALL cb_logs_query_before_id(cb_handle h, int64_t before_id, int level_min, const char* like,
                                           int limit, const char* lang, const char** out_json);
CB_API int CB_CALL cb_logs_query_range(cb_handle h, int64_t start_ms, int64_t end_ms, int level_min,
                                       const char* like, int limit, int offset, const char* lang,
                                       const char** out_json);
CB_API int CB_CALL cb_logs_stats(cb_handle h, const char** out_json);
CB_API int CB_CALL cb_logs_source_stats(cb_handle h, const char** out_json);
CB_API int CB_CALL cb_logs_delete_before(cb_handle h, int64_t cutoff_ms, int64_t* out_deleted);
CB_API int CB_CALL cb_logs_delete_by_ids(cb_handle h, const char* ids_json, int64_t* out_deleted);

/* ---------------- 维护 / 导出 ---------------- */
/* 导出备份；目标必须为空目录或不存在。data: BackupInfo（见 4.9.10）。
 * 恢复入口是同级的 cb_restore_backup（本入口的形状/语义未因它改变）。 */
CB_API const char* CB_CALL cb_export_backup(cb_handle h, const char* req_json);
CB_API const char* CB_CALL cb_clear_core_db(cb_handle h);
CB_API const char* CB_CALL cb_clear_logs_db(cb_handle h);
/* **pre-init** 覆盖式灾难恢复（F3）：把备份目录原子地换到 data_dir。
 * **无句柄**（与 cb_init 同级）：只能在 cb_init 之前 / cb_shutdown 之后调用；
 * 不注册句柄、不启动 runtime、不产生任何事件。
 * cfg_json: {"backup_dir":"...","data_dir":"...","cache_dir":"...","overwrite":false}
 * - backup_dir 必须是 cb_export_backup 的产物：core.db 可打开且 user_version 在支持
 *   范围内、logs.db 存在。cache/ 内容镜像**可选**——include_content=false 的
 *   元数据-only 备份同样可恢复（恢复后 content_cache.present 由 cb_init 的启动对账
 *   改成 0，正文可按需从对端重拉）；
 * - data_dir 已有数据时必须显式 overwrite=true（缺省 false）；
 * - 失败一律**不动目标目录**：备份缺 core.db/logs.db（或 core.db 打不开、user_version
 *   超出支持范围、cache 存在但不是目录）/ 参数或路径非法（含 `..` 穿越、根路径）/
 *   目标非空但未 overwrite → INVALID_MESSAGE；
 * - 目标 core.db 正被运行中的 Core 独占 → CORE_BUSY（retryable=true，§4.7.2）：
 *   只探测、不强删，关掉 Core 后重试即可；
 * 实现：先复制到 data_dir 同级的 *.restore-partial，再 rename 原子替换；发布失败回滚
 * 旧目录（不存在半新半旧的目录）。内容缓存在备份里存在时尽力合并（CAS 按 sha256
 * 寻址、幂等），缺失由 cb_init 的启动对账改成 present=0。
 * 成功: {"ok":true,"data":{"data_dir":"...","cache_dir":"...","core_db_bytes":N,
 *        "logs_db_bytes":N,"content_bytes":N,"replaced_existing":bool,"created_at_ms":N}} */
CB_API const char* CB_CALL cb_restore_backup(const char* cfg_json);

#ifdef __cplusplus
}
#endif
