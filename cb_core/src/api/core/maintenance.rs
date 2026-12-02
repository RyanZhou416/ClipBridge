// cb_core/src/api/core/maintenance.rs
//
// 从 `api/mod.rs` 原样搬来（纯移动，零行为变更）：WAL checkpoint 维护器与节拍、
// 有界空间回收、历史行数保留配置、启动缓存对账与孤儿 blob 清扫。
//
// 可见性只在“拆开后必须跨文件调用”处上调：同一 `api::core` 子树内用 `pub(super)`；
// 拆分后 `api::core` 之外仍有调用者的少数项保持 `pub(crate)`，并由 `api/mod.rs`
// 再导出 `crate::api::*` 路径。
use std::sync::Arc;

use crate::cas::Cas;
use crate::logs::LogSink;
use crate::planes::store::StoreHandle;
use crate::store::{Store, WalMaintainer};
use crate::util::now_ms;

/// CAS 缓存 GC 的“廉价预检”阈值：`content_cache` 的 SQL 账面占用低于
/// 上限的 `1 - 1/GC_CAS_ACCOUNT_TRIGGER_DIVISOR`（即 90%）时，非启动路径
/// 不再遍历缓存目录做账实核算（见 [`Core::run_gc`]）。
pub(crate) const GC_CAS_ACCOUNT_TRIGGER_DIVISOR: i64 = 10;

/// 单次 sweep 最多处理的行数：每 30 s 分批推进，避免一次性长时间占住后台线程。
pub(super) const DURABILITY_SWEEP_BATCH: i64 = 64;

/// P5：`core.db` 的 -wal 超过该值时触发「PASSIVE 回填 + RESTART 复位」。
pub(crate) const CORE_WAL_BACKLOG_THRESHOLD_BYTES: u64 = 32 * 1024 * 1024;

/// P5：`logs.db` 写入频率高、单次很小，阈值取 16 MiB 以把 `-wal` 保持在很小的量级。
///
/// **必须严格大于 `journal_size_limit`（8 MiB）**：RESTART 后的下一次提交只会把
/// `-wal` 截回 `journal_size_limit`，若阈值等于它，`wal_bytes >= threshold` 会
/// 恒成立，维护线程就会每秒复位一次，并且每次复位都写一条 info 日志——那条日志
/// 本身又写入 logs.db/WAL，形成自持回路。16 MiB 是 8 MiB 的 2 倍，复位只在真正
/// 出现积压时发生。
pub(crate) const LOGS_WAL_BACKLOG_THRESHOLD_BYTES: u64 = 16 * 1024 * 1024;

/// P5：阈值 RESTART 允许在“持有 WAL 写锁”期间回填的最大剩余帧数（约 4 MiB）。
///
/// PASSIVE 之后只剩这么多帧时，RESTART 的写锁持有时间只有毫秒级；剩余更多就
/// 推迟到下一个 1 s 节拍，避免在持锁期间做大批量回填而挡住写者。
const WAL_RESTART_MAX_REMAINING_FRAMES: i64 = 1024;

/// P5：由维护线程持有的 WAL checkpoint 连接（core.db / logs.db 各一条）。
///
/// 两个库的自动 checkpoint 阈值都被抬高到 [`crate::store::WAL_AUTOCHECKPOINT_PAGES`]
/// （4000 页 ≈ 16 MB）作为**缺失维护线程时的安全网**；正常运行时 WAL 的收尾
/// 完全由这里负责：
/// - 维护线程每 [`WAL_CHECKPOINT_TICK`] 检查一次 `-wal` 大小；
/// - 低于阈值时每 [`WAL_CHECKPOINT_INTERVAL`] 做一次 `PASSIVE`（不阻塞写者）；
/// - 超过阈值（core 32 MiB / logs 16 MiB，均严格大于各自的 `journal_size_limit`）时改为每 1 s 一次
///   「PASSIVE + RESTART」：PASSIVE 先回填，RESTART 再复位 WAL 头，让下一次
///   提交把 `-wal` 截回 `journal_size_limit`（≈8 MiB）。只做 PASSIVE 时
///   SQLite 不会复位/截断 WAL 文件，`-wal` 会随写入无限增长——这是实测结论，
///   见 `checkpoint_wal_threshold` 的注释；
/// - 关闭时对两者各做一次尽力而为的 `TRUNCATE`。
///
/// 连接打开失败只会让对应库退化为“不做周期 checkpoint”，不影响业务。
#[derive(Clone, Default)]
pub(crate) struct WalCheckpointers {
	pub(super) core: Option<Arc<WalMaintainer>>,
	pub(super) logs: Option<Arc<WalMaintainer>>,
}

impl WalCheckpointers {
	/// 构造 core.db / logs.db 的维护器。
	///
	/// 连接由 [`WalMaintainer`] **惰性**打开：这里只保存路径，不在 `Core::try_init`
	/// 的关键路径上做 SQLite open（实测两次 open 约 17 ms）。首次 checkpoint 在
	/// 维护线程的 1 s 节拍上发生，打开失败只会让对应库跳过周期 checkpoint 并在
	/// 日志中记录 warn，不影响业务。
	pub(super) fn new(data_dir: &str) -> Self {
		Self {
			core: Some(Arc::new(WalMaintainer::open_core(data_dir))),
			logs: Some(Arc::new(WalMaintainer::open_logs(data_dir))),
		}
	}

	/// 是否有任何需要关闭时 TRUNCATE 的库。
	pub(super) fn is_empty(&self) -> bool {
		self.core.is_none() && self.logs.is_none()
	}

	/// 关闭时尽力把 core.db / logs.db 的 `-wal` 清空（TRUNCATE）。
	///
	/// 只有 shutdown 才调用：此时已通知维护线程退出，不再有新的周期 checkpoint
	/// 与它竞争；若仍有读者/写者持有快照，SQLite 会在较短的 busy_timeout 后返回
	/// busy，这里只记录结果、绝不让关闭流程卡住。PASSIVE/RESTART/TRUNCATE 的
	/// 分工：周期维护用 PASSIVE（超阈值时追加 RESTART），TRUNCATE 仅此一次。
	pub(super) fn shutdown_truncate(&self, log_sink: &LogSink) {
		for (label, maintainer) in [("core.db", &self.core), ("logs.db", &self.logs)] {
			let Some(maintainer) = maintainer else {
				continue;
			};
			// 从未做过周期 checkpoint 时不为了 TRUNCATE 再付一次 open 成本：
			// WAL 为空或很小，最后一个连接关闭时 SQLite 自己会收尾。
			if !maintainer.is_open() {
				continue;
			}
			match maintainer.checkpoint_truncate() {
				Ok(outcome) => {
					let detail = format!(
						"{label} shutdown TRUNCATE checkpoint: busy={}, wal_frames={}, \
                         checkpointed_frames={}, wal_bytes={} -> {}",
						outcome.busy,
						outcome.wal_frames,
						outcome.checkpointed_frames,
						outcome.wal_bytes_before,
						outcome.wal_bytes_after
					);
					log_sink.log_debug("Store", &detail, None);
				}
				Err(error) => log_sink.log_warn(
					"Store",
					&format!("{label} shutdown TRUNCATE checkpoint failed: {error}"),
					Some(&format!("{label} 关闭时 TRUNCATE checkpoint 失败: {error}")),
				),
			}
		}
	}
}

/// P5：周期执行的 PASSIVE checkpoint（在 `spawn_blocking` 里），并记录结果。
///
/// 常规 no-op checkpoint 只在 debug 级别记录；失败/未完成用 warn。
pub(super) async fn checkpoint_wal_passive(
	maintainer: Arc<WalMaintainer>,
	label: &'static str,
	log_sink: &LogSink,
) {
	let result = tokio::task::spawn_blocking(move || maintainer.checkpoint_passive()).await;
	match result {
		Ok(Ok(outcome)) => {
			let detail = format!(
				"{label} PASSIVE checkpoint: busy={}, wal_frames={}, checkpointed_frames={}, \
                 wal_bytes={} -> {}",
				outcome.busy,
				outcome.wal_frames,
				outcome.checkpointed_frames,
				outcome.wal_bytes_before,
				outcome.wal_bytes_after
			);
			if outcome.busy {
				log_sink.log_warn(
					"Store",
					&format!(
						"{detail}: readers/writer held snapshots; remaining frames will be retried"
					),
					Some(&format!(
						"{label} PASSIVE checkpoint 未完成（仍有读者/写者持有快照），剩余帧稍后重试"
					)),
				);
			} else {
				log_sink.log_debug("Store", &detail, None);
			}
		}
		Ok(Err(error)) => log_sink.log_warn(
			"Store",
			&format!("{label} PASSIVE checkpoint failed: {error}"),
			Some(&format!("{label} PASSIVE checkpoint 失败: {error}")),
		),
		Err(error) => log_sink.log_warn(
			"Store",
			&format!("{label} PASSIVE checkpoint task failed: {error}"),
			Some(&format!("{label} PASSIVE checkpoint 后台任务失败: {error}")),
		),
	}
}

/// P5：`-wal` 超过阈值时执行一次「PASSIVE 回填 + RESTART 复位」。
///
/// 为什么不能只跑 PASSIVE：SQLite 的 PASSIVE checkpoint 只把帧回填到主库，
/// **不复位也不截断 WAL 文件**；WAL 的复位只发生在 RESTART/TRUNCATE 模式（或
/// 写连接下一次提交恰好满足 `walLock` 条件，在持续写入时几乎不可达）。实测
/// 单靠 PASSIVE 时 `-wal` 会随写入持续增长到几百 MB（db_contention_probe 中
/// 378 MiB / 长事务 900 MiB），并拖慢所有读者。
///
/// 做法：
/// 1. 先 PASSIVE（不拿 WAL 写锁），把绝大部分帧回填掉；
/// 2. 回填到只剩少量帧（≤ [`WAL_RESTART_MAX_REMAINING_FRAMES`]）后再 RESTART：
///    它只需要回填“两次调用之间新增的少量帧”，然后在持有 WAL 写锁的极短时间
///    内复位 WAL 头。下一次写连接的提交会把 `-wal` 截到 `journal_size_limit`。
/// 3. PASSIVE 未完成（有读者快照）或剩余帧太多就跳过 RESTART，下一个 1 s 节拍
///    重试；绝不让 RESTART 在持有写锁的情况下回填大 backlog。
pub(super) async fn checkpoint_wal_threshold(
	maintainer: Arc<WalMaintainer>,
	label: &'static str,
	threshold_bytes: u64,
	log_sink: &LogSink,
) {
	let passive_maintainer = Arc::clone(&maintainer);
	let passive =
		tokio::task::spawn_blocking(move || passive_maintainer.checkpoint_passive()).await;
	let passive = match passive {
		Ok(Ok(outcome)) => outcome,
		Ok(Err(error)) => {
			log_sink.log_warn(
				"Store",
				&format!("{label} WAL backlog PASSIVE failed: {error}"),
				Some(&format!("{label} WAL 积压 PASSIVE 失败: {error}")),
			);
			return;
		}
		Err(error) => {
			log_sink.log_warn(
				"Store",
				&format!("{label} WAL backlog PASSIVE task failed: {error}"),
				Some(&format!("{label} WAL 积压 PASSIVE 任务失败: {error}")),
			);
			return;
		}
	};
	let remaining = if passive.wal_frames < 0 {
		i64::MAX
	} else {
		passive
			.wal_frames
			.saturating_sub(passive.checkpointed_frames)
	};
	if passive.busy || remaining > WAL_RESTART_MAX_REMAINING_FRAMES {
		log_sink.log_warn(
			"Store",
			&format!(
				"{label} WAL backlog remains above {threshold_bytes} bytes; PASSIVE left \
                 {remaining} frame(s) un-backfilled (busy={}, frames={}, checkpointed={}, \
                 bytes={}); RESTART deferred to the next tick",
				passive.busy,
				passive.wal_frames,
				passive.checkpointed_frames,
				passive.wal_bytes_after
			),
			Some(&format!(
				"{label} WAL 积压仍超过 {threshold_bytes} 字节；PASSIVE 后仍有 {remaining} 帧未回填\
                 （busy={}，帧={}，已回填={}，字节={}），RESTART 推迟到下一个节拍",
				passive.busy,
				passive.wal_frames,
				passive.checkpointed_frames,
				passive.wal_bytes_after
			)),
		);
		return;
	}

	let restart_maintainer = Arc::clone(&maintainer);
	let restart =
		tokio::task::spawn_blocking(move || restart_maintainer.checkpoint_restart()).await;
	match restart {
		Ok(Ok(outcome)) => {
			let detail = format!(
				"{label} WAL threshold reset: PASSIVE backfilled={}/{}; RESTART busy={}, \
                 frames={}, checkpointed={}, wal_bytes={} -> {} ({threshold_bytes} byte threshold; \
                 the next commit truncates -wal to journal_size_limit)",
				passive.checkpointed_frames,
				passive.wal_frames,
				outcome.busy,
				outcome.wal_frames,
				outcome.checkpointed_frames,
				outcome.wal_bytes_before,
				outcome.wal_bytes_after
			);
			if outcome.busy {
				log_sink.log_warn(
					"Store",
					&format!("{detail}: RESTART incomplete; retrying on the next tick"),
					Some(&format!(
						"{label} WAL 阈值复位未完成（读者/写者仍持有快照），下一个节拍重试"
					)),
				);
			} else if outcome.wal_bytes_after >= threshold_bytes {
				// 防御：正常配置下 RESTART 后的下一次提交会把 -wal 截到
				// journal_size_limit（< 阈值）。如果这里仍不低于阈值，说明阈值与
				// journal_size_limit 的关系被破坏；此时绝不逐秒写 info（那条日志会
				// 继续写入 WAL，把复位变成自持回路），只留 debug 线索。
				log_sink.log_debug("Store", &format!("{detail}: still >= threshold"), None);
			} else {
				log_sink.log_info(
					"Store",
					&detail,
					Some(&format!("{label} WAL 超过阈值，已 PASSIVE+RESTART 复位")),
				);
			}
		}
		Ok(Err(error)) => log_sink.log_warn(
			"Store",
			&format!("{label} WAL threshold RESTART failed: {error}"),
			Some(&format!("{label} WAL 阈值 RESTART 失败: {error}")),
		),
		Err(error) => log_sink.log_warn(
			"Store",
			&format!("{label} WAL threshold RESTART task failed: {error}"),
			Some(&format!("{label} WAL 阈值 RESTART 任务失败: {error}")),
		),
	}
}

/// P3：单次维护窗口最多归还给文件系统多少个 `freelist` 页
/// （`PRAGMA incremental_vacuum(N)` 的 N）。有界是为了不长时间占住写连接。
const INCREMENTAL_VACUUM_PAGES_PER_CALL: i64 = 256;

/// P3：单次维护窗口最多删除多少行孤儿 `items` / 无引用 `content_cache` 行。
const COMPACTION_ROWS_PER_CALL: i64 = 512;

/// P3：一次有界的空间回收（调用方必须已持有 `Store` 写连接）。
///
/// 顺序很重要：先删没有 history 引用的孤儿 items，再判定 content_cache 引用，
/// 这样本轮刚变成孤儿的 item 不会继续“保住”它引用的 cache 行；最后把
/// freelist 上最多 [`INCREMENTAL_VACUUM_PAGES_PER_CALL`] 页归还文件系统。
///
/// 返回 `(孤儿 items, 无引用 cache 行, 归还页数)`。所有单步都有上界，
/// 不随库增长（详见 [`Store::compact_unreferenced_cache_rows`] 的流式实现）。
pub(crate) fn bounded_space_reclamation(store: &mut Store) -> anyhow::Result<(i64, i64, i64)> {
	let items_deleted = store.compact_orphan_items(COMPACTION_ROWS_PER_CALL)?;
	let cache_deleted = store.compact_unreferenced_cache_rows(COMPACTION_ROWS_PER_CALL)?;
	let pages_reclaimed = store.incremental_vacuum(INCREMENTAL_VACUUM_PAGES_PER_CALL)?;
	Ok((items_deleted, cache_deleted, pages_reclaimed))
}

/// P3：记录一次空间回收的计数（全为 0 时不刷日志）。
pub(crate) fn log_space_reclamation(log_sink: &LogSink, reason: &str, counts: (i64, i64, i64)) {
	let (items_deleted, cache_deleted, pages_reclaimed) = counts;
	if items_deleted == 0 && cache_deleted == 0 && pages_reclaimed == 0 {
		return;
	}
	log_sink.log_info(
		"GC",
		&format!(
			"Space reclamation ({reason}): deleted {items_deleted} orphan item(s) and \
             {cache_deleted} unreferenced content_cache row(s); reclaimed {pages_reclaimed} \
             freelist page(s) (per-call caps: {COMPACTION_ROWS_PER_CALL} rows / \
             {INCREMENTAL_VACUUM_PAGES_PER_CALL} pages)"
		),
		Some(&format!(
			"空间回收（{reason}）：删除 {items_deleted} 条孤儿 item、{cache_deleted} 条无引用缓存行；\
             归还 {pages_reclaimed} 个空闲页（单次上限 {COMPACTION_ROWS_PER_CALL} 行 / \
             {INCREMENTAL_VACUUM_PAGES_PER_CALL} 页）"
		)),
	);
}

/// F12：历史保留任务的配置（由 `Core::try_init` 解析一次后交给维护线程）。
pub(crate) struct HistoryRetention {
	pub account_uid: String,
	/// 每个账号保留的最新行数；`0` = 关闭保留。
	pub keep_rows: i64,
}

/// 解析 `CB_HISTORY_RETENTION_ROWS`（纯函数，便于单测）。
///
/// - 未设置 / 空串 / 非法值 / 负数 → 默认
///   [`crate::store::DEFAULT_HISTORY_RETENTION_ROWS_PER_ACCOUNT`]；
/// - `0` → 关闭按行数保留（仍保留用户软删除语义）；
/// - 正数 → 夹到 `[1, 10_000_000]`，避免误配置成不设上限。
pub(super) fn resolve_history_retention(raw: Option<&str>) -> i64 {
	const MAX_ROWS: i64 = 10_000_000;
	let Some(raw) = raw else {
		return crate::store::DEFAULT_HISTORY_RETENTION_ROWS_PER_ACCOUNT;
	};
	match raw.trim().parse::<i64>() {
		Ok(0) => 0,
		Ok(rows) if rows > 0 => rows.min(MAX_ROWS),
		_ => crate::store::DEFAULT_HISTORY_RETENTION_ROWS_PER_ACCOUNT,
	}
}

/// 启动对账：把“声称 present=1 但 blob 文件缺失”的 `content_cache` 行改回 0。
///
/// 只读取 present=1 的行并逐条 `exists` 检查；不扫描整个 cache 目录，也不删除
/// 任何 blob（没有元数据引用的孤儿由 schema 重建时的 CAS 清空处理）。
/// 返回实际更新（present=0）的行数。
pub(super) fn reconcile_cache_presence(
	store: &StoreHandle,
	cas: &Cas,
	now_ms: i64,
) -> anyhow::Result<usize> {
	let hashes = store.run_write(|s| s.list_present_cache_hashes())?;
	let missing: Vec<String> = hashes
		.into_iter()
		.filter(|sha| !cas.blob_exists(sha))
		.collect();
	if missing.is_empty() {
		return Ok(0);
	}

	// 文件检查在命令面之外完成（不占用写线程）；写回时整块一次进写线程。
	//
	// **可丢类**（§4.4.2）：这一轮写回是幂等的启动/周期对账，队列满时丢掉它语义
	// 无损（下一次 reconcile 会重做）。丢弃会记进 `CommandPort` 的丢弃计数
	// （投影到 `status().health` 的那一步等 H5 字段面收口后另派）。
	let updated = store.run_write_droppable(move |s| {
		let mut updated = 0usize;
		for sha in &missing {
			updated += s.mark_cache_missing(sha, now_ms)?;
		}
		Ok(updated)
	})?;
	Ok(updated.unwrap_or(0))
}

/// F5.2：孤儿 blob 清扫（best-effort，绝不因清扫失败影响启动/传输）。
///
/// 判据由 [`Store::list_referenced_content_hashes`] 提供（content_cache +
/// items + FileList 子文件）；只删除年龄超过
/// [`crate::cas::ORPHAN_BLOB_MIN_AGE_MS`] 且无任何引用的 blob，单次最多
/// [`crate::cas::ORPHAN_SWEEP_DELETE_BATCH`] 个。调用点：`Core::try_init` 启动时、
/// 以及每次入站传输最终化成功后（actor 在阻塞池里调用）。
pub(crate) fn sweep_orphan_blobs_best_effort(
	cas: &Cas,
	store: &StoreHandle,
	log_sink: &LogSink,
	reason: &str,
) {
	let referenced = match store.run_write(|s| s.list_referenced_content_hashes()) {
		Ok(referenced) => referenced,
		Err(error) => {
			log_sink.log_warn(
				"Cache",
				&format!(
					"Orphan blob sweep skipped ({reason}): cannot list DB references: {error}"
				),
				Some(&format!(
					"孤儿 blob 清扫已跳过（{reason}）：无法读取数据库引用: {error}"
				)),
			);
			return;
		}
	};

	match cas.sweep_orphan_blobs(
		&referenced,
		now_ms(),
		crate::cas::ORPHAN_BLOB_MIN_AGE_MS,
		crate::cas::ORPHAN_SWEEP_DELETE_BATCH,
	) {
		Ok(stats) => {
			let detail = format!(
				"scanned={}, deleted={}, kept_referenced={}, kept_recent={}, kept_unknown_age={}, failed={}, freed_bytes={}",
				stats.scanned,
				stats.deleted,
				stats.kept_referenced,
				stats.kept_recent,
				stats.kept_unknown_age,
				stats.failed,
				stats.freed_bytes
			);
			log_sink.log_info(
				"Cache",
				&format!("Orphan blob sweep ({reason}): {detail}"),
				Some(&format!("孤儿 blob 清扫（{reason}）：{detail}")),
			);
		}
		Err(error) => {
			log_sink.log_warn(
				"Cache",
				&format!("Orphan blob sweep failed ({reason}): {error}"),
				Some(&format!("孤儿 blob 清扫失败（{reason}）: {error}")),
			);
		}
	}
}

/// B8 / §4.5.1：删除一份**已无存活引用**的缓存内容 —— **先**写回 `present=0`，
/// 写回成功**之后**才删 blob。
///
/// 本地删除（[`crate::api::Core::delete_item_local`]）与远程 `ItemDelete`
/// （`session/control.rs`）共用本函数：同一个不变量不该在两个删除入口各写一套顺序。
///
/// # 为什么顺序不可交换
///
/// 旧顺序是「先 `remove_blob`、后 `mark_cache_missing`」：写回失败就留下
/// `present=1` 但 blob 已不存在的行 —— 账实相反，读路径会认为内容仍在缓存里，
/// 而且没有任何后续维护能把它改回来。交换之后失败方向变成安全侧：
/// `present=0` 但 blob 还在，只是暂时多占空间（由 GC / 孤儿清扫收敛）。
///
/// # 返回
///
/// - `Ok(())`：`present` 已写回 0，blob 已尝试删除（删不掉只影响空间，不影响语义）；
/// - `Err(_)`：**写回失败，blob 未被删除**（blob 与 `present` 保持一致）。调用方
///   必须把错误记成 warn 并跳过本次删除 —— 下一次删除或 GC 会重试。
pub(crate) fn delete_cache_entry_missing_first(
	store: &StoreHandle,
	cas: &Cas,
	sha256_hex: &str,
) -> anyhow::Result<()> {
	// 写回必须成功才算“内容已经不在缓存里”；失败时下面一行根本不会执行。
	store.mark_cache_missing(sha256_hex.to_string(), now_ms())?;
	// 写回已成功：blob 删不掉只会暂时多占空间（安全侧），不改变 present 语义。
	let _ = cas.remove_blob(sha256_hex);
	Ok(())
}

#[cfg(test)]
mod history_retention_config_tests {
	use super::resolve_history_retention;
	use crate::store::DEFAULT_HISTORY_RETENTION_ROWS_PER_ACCOUNT;

	#[test]
	fn history_retention_env_is_parsed_once_with_safe_fallbacks() {
		assert_eq!(
			resolve_history_retention(None),
			DEFAULT_HISTORY_RETENTION_ROWS_PER_ACCOUNT
		);
		assert_eq!(resolve_history_retention(Some("")), 10_000);
		assert_eq!(resolve_history_retention(Some(" 250 ")), 250);
		assert_eq!(
			resolve_history_retention(Some("0")),
			0,
			"0 disables retention"
		);
		// 非法/负数回退默认值，绝不把历史无限保留当成“有效配置”。
		assert_eq!(resolve_history_retention(Some("-1")), 10_000);
		assert_eq!(resolve_history_retention(Some("abc")), 10_000);
		// 超大值夹到上限，避免误配置成事实上不设限。
		assert_eq!(resolve_history_retention(Some("999999999999")), 10_000_000);
	}
}
