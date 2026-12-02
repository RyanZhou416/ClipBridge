// cb_core/src/api/core/durability.rs
//
// 从 `api/mod.rs` 原样搬来（纯移动，零行为变更）：`cb-durability-sync` 维护线程
// —— pending 补同步、30 s 兜底 sweep、F12 周期历史保留、P5 WAL checkpoint 节拍。
use std::sync::Arc;
use std::time::Instant;

use tokio::sync::mpsc;
use tokio::time::{interval, MissedTickBehavior};

use crate::cas::{Cas, PendingSync};
use crate::logs::LogSink;
use crate::planes::store::StoreHandle;
use crate::runtime::budget::{
	change_log_ttl_ms, CHANGE_LOG_PRUNE_BATCH, DURABILITY_SWEEP_INTERVAL,
	HISTORY_RETENTION_INTERVAL, WAL_CHECKPOINT_INTERVAL, WAL_CHECKPOINT_TICK,
};
use crate::util::now_ms;

use super::maintenance::{
	bounded_space_reclamation, checkpoint_wal_passive, checkpoint_wal_threshold,
	log_space_reclamation, HistoryRetention, WalCheckpointers, CORE_WAL_BACKLOG_THRESHOLD_BYTES,
	DURABILITY_SWEEP_BATCH, LOGS_WAL_BACKLOG_THRESHOLD_BYTES,
};

/// 确保本 Core 恰好启动一个后台 durability worker。
///
/// 唯一调用方是 `Core::try_init`（net 组，`NetManager::spawn` 之前）；
/// [`Cas::claim_durability_worker`] 用原子标记保证只有一个调用者真正启动线程
/// （其余 clone 直接返回）。
///
/// 为什么是专用线程而不是 `tokio::spawn`：`Core::try_init` 运行在 FFI 线程上，
/// 此时 NetManager 的 runtime 还没建立，也没有任何 runtime 上下文。这里复刻
/// 日志 writer / NetManager 的“专用维护线程”模式：线程内建一个最小
/// current-thread runtime 驱动异步循环，真正的 `sync_data()` 再放进
/// `spawn_blocking`，因此同步磁盘 IO 永远不会占住 tokio worker。
pub(crate) fn ensure_durability_worker(
	cas: &Cas,
	store: StoreHandle,
	wal_checkpointers: WalCheckpointers,
	log_sink: &LogSink,
	history_retention: Option<HistoryRetention>,
) {
	let Some((rx, stop_rx)) = cas.claim_durability_worker() else {
		return;
	};
	let worker_cas = cas.clone();
	let worker_log = log_sink.clone();
	let spawned = std::thread::Builder::new()
		.name("cb-durability-sync".to_string())
		.spawn(move || {
			let rt = match tokio::runtime::Builder::new_current_thread()
				.enable_all()
				.build()
			{
				Ok(rt) => rt,
				Err(e) => {
					worker_log.log_error(
						"Durability",
						&format!("Failed to build durability sync runtime: {e}"),
						Some(&format!("无法创建后台持久化同步运行时: {e}")),
						Some(&e.to_string()),
					);
					// receiver 随闭包一起释放，队列会变成 closed；无法再安全地
					// 重建 channel，这里只记录错误（线程创建失败本身极罕见）。
					return;
				}
			};
			// 把「专用维护线程内驱动异步主循环」收敛到 `runtime/`——
			// `api/` 层不得出现阻塞原语（`cb-durability-sync` 是唯一的合法驱动点）。
			crate::runtime::drive_main_loop(
				&rt,
				durability_worker(
					rx,
					stop_rx,
					worker_cas,
					store,
					wal_checkpointers,
					worker_log,
					history_retention,
				),
			);
		});
	if let Err(e) = spawned {
		log_sink.log_error(
			"Durability",
			&format!("Failed to spawn durability sync thread: {e}"),
			Some(&format!("无法启动后台持久化同步线程: {e}")),
			Some(&e.to_string()),
		);
	}
}

/// F12 + P3：维护线程上的历史行数保留与有界空间回收。
///
/// **为什么这里是 async 上下文**：本函数由 [`durability_worker`]（`cb-durability-sync`
/// 专用线程里建 current-thread runtime、经 `runtime::drive_main_loop` 驱动）await。
/// 整段都是 SQLite 写事务，走 `run_write_async`（`send().await` + 调用方 deadline）：
/// 既不占 tokio worker，也不必额外占一个阻塞池线程。
async fn run_history_retention(store: &StoreHandle, cfg: &HistoryRetention, log_sink: &LogSink) {
	let account_uid = cfg.account_uid.clone();
	let keep_rows = cfg.keep_rows;
	// CF1：变更日志的 TTL 窗口（默认 7 天，env 可覆盖；0 = 显式关闭裁剪）。
	// 在命令面之外算好 cutoff/时间戳，闭包里只做一次有界 DELETE。
	//
	// 注意两个时间别混：`now_ms` 是**本轮维护时刻**（写进新变更的 `changed_at_ms`），
	// `change_cutoff_ms` 是**过期边界**（`now - TTL`，只用于裁剪）。若把边界当时间戳
	// 写进新变更，刚写下的删除记录会在下一轮立刻被自己裁掉——删除又变回不可见。
	let change_ttl_ms = change_log_ttl_ms();
	let maintenance_now_ms = now_ms();
	let change_cutoff_ms = maintenance_now_ms.saturating_sub(change_ttl_ms);
	let result = store
		.run_write_async(move |guard| {
			// 保留已关闭（keep_rows <= 0）时不付 COUNT 的成本；但周期空间回收仍要跑，
			// 否则上一轮留下的空闲页/孤儿行只能等下次启动才处理。
			let (total, deleted) = if keep_rows > 0 {
				let total = guard.history_total_count_for_account(&account_uid)?;
				let deleted = if total > keep_rows {
					guard.purge_history_oldest_excess(
						&account_uid,
						total - keep_rows,
						maintenance_now_ms,
					)?
				} else {
					0
				};
				(total, deleted)
			} else {
				(0, 0)
			};

			// CF1：append-only 的 `history_changes` 不能无界增长——每轮按 TTL 裁一批
			// （`CHANGE_LOG_PRUNE_BATCH` 是单次上限，绝不长时间持有写锁）。
			let pruned = if change_ttl_ms > 0 {
				guard.prune_history_changes(change_cutoff_ms, CHANGE_LOG_PRUNE_BATCH)?
			} else {
				0
			};

			// P3：周期有界空间回收。顺序/上界见 `bounded_space_reclamation`。
			let reclamation = bounded_space_reclamation(guard)?;
			Ok((total, deleted, pruned, reclamation))
		})
		.await;
	match result {
		Ok((total, deleted, pruned, reclamation)) => {
			if deleted > 0 {
				log_sink.log_info(
					"GC",
					&format!(
						"History retention (periodic): hard-deleted {deleted} row(s) beyond the newest \
                         {keep_rows} per account (was {total} rows)"
					),
					Some(&format!(
						"历史保留（周期）：按每账号最新 {keep_rows} 条硬删除 {deleted} 行（原 {total} 行）"
					)),
				);
			}
			if pruned > 0 {
				log_sink.log_info(
					"Store",
					&format!(
						"Change log TTL: pruned {pruned} history_changes row(s) older than \
                         {change_ttl_ms} ms (cutoff {change_cutoff_ms})"
					),
					Some(&format!(
						"变更日志 TTL：裁剪 {pruned} 条超过 {change_ttl_ms} 毫秒的 history_changes 记录"
					)),
				);
			}
			log_space_reclamation(log_sink, "Periodic", reclamation);
		}
		Err(e) => log_sink.log_warn(
			"GC",
			&format!("History retention (periodic) failed: {e}"),
			Some(&format!("历史保留（周期）失败: {e}")),
		),
	}
}

/// 后台 durability 主循环：处理队列 + 每 30 s 兜底 sweep + F12 周期历史保留 +
/// P5 WAL PASSIVE checkpoint。
async fn durability_worker(
	mut rx: mpsc::Receiver<PendingSync>,
	mut stop_rx: tokio::sync::watch::Receiver<bool>,
	cas: Cas,
	store: StoreHandle,
	wal_checkpointers: WalCheckpointers,
	log_sink: LogSink,
	history_retention: Option<HistoryRetention>,
) {
	let mut ticker = interval(DURABILITY_SWEEP_INTERVAL);
	ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
	// 立刻消费 interval 的第一次 tick，让第一次“周期”sweep 真正发生在 30 s 后；
	// 启动时的补同步由下面这次显式 sweep 完成。
	ticker.tick().await;

	// F12：历史保留使用独立 ticker；第一次 tick 同样立即消费，真正的周期清理
	// 在 `HISTORY_RETENTION_INTERVAL` 之后发生（启动时的清理由 `run_gc("Startup")` 完成）。
	let mut retention_ticker = interval(HISTORY_RETENTION_INTERVAL);
	retention_ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
	retention_ticker.tick().await;

	// P5：WAL checkpoint 的 1 s 检查节拍。它只 stat 一个文件；真正执行
	// checkpoint 的条件是「超过阈值」或「距上次已满 WAL_CHECKPOINT_INTERVAL」。
	// 第一次 tick 立刻消费，避免在启动路径上重复做 Core::try_init 已经做过的收尾。
	let mut wal_ticker = interval(WAL_CHECKPOINT_TICK);
	wal_ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
	wal_ticker.tick().await;
	let mut last_core_checkpoint = Instant::now();
	let mut last_logs_checkpoint = Instant::now();
	let wal_maintenance_active = !wal_checkpointers.is_empty();
	if wal_maintenance_active {
		log_sink.log_info(
			"Store",
			&format!(
				"WAL maintenance started: automatic checkpoints are off; PASSIVE every \
                 {WAL_CHECKPOINT_INTERVAL:?}, and PASSIVE+RESTART reset every {WAL_CHECKPOINT_TICK:?} \
                 above core={} MiB / logs={} MiB",
				CORE_WAL_BACKLOG_THRESHOLD_BYTES / (1024 * 1024),
				LOGS_WAL_BACKLOG_THRESHOLD_BYTES / (1024 * 1024)
			),
			Some(&format!(
				"WAL 维护已启动：自动 checkpoint 已关闭；每 {WAL_CHECKPOINT_INTERVAL:?} 做一次 \
                 PASSIVE（core 超过 {} MiB / logs 超过 {} MiB 时每 {WAL_CHECKPOINT_TICK:?} 做一次 \
                 PASSIVE+RESTART 复位）",
				CORE_WAL_BACKLOG_THRESHOLD_BYTES / (1024 * 1024),
				LOGS_WAL_BACKLOG_THRESHOLD_BYTES / (1024 * 1024)
			)),
		);
	}

	// 启动先扫一次：上次进程在 `durable=0` 状态下退出/崩溃时，这些内容必须
	// 在本次启动后补同步，而不是等下一次大文件传输来“顺带”唤醒队列。
	sweep_durability_pending(&cas, &store, &log_sink).await;

	loop {
		if *stop_rx.borrow() {
			break;
		}
		tokio::select! {
			_ = stop_rx.changed() => break,
			request = rx.recv() => match request {
				Some(req) => {
					sync_pending_entry(&cas, &store, &log_sink, &req).await;
				}
				None => break,
			},
			_ = ticker.tick() => {
				sweep_durability_pending(&cas, &store, &log_sink).await;
			},
			_ = retention_ticker.tick() => {
				if let Some(cfg) = &history_retention {
					run_history_retention(&store, cfg, &log_sink).await;
				}
			},
			_ = wal_ticker.tick() => {
				// core.db：写入量最大，阈值 32 MiB。低于阈值时每 5 s 做一次
				// PASSIVE；超过阈值时每 1 s 走 PASSIVE+RESTART，真正复位 -wal
				// （只 PASSIVE 不会复位，见 `checkpoint_wal_threshold`）。
				if let Some(maintainer) = &wal_checkpointers.core {
					let wal_bytes = maintainer.wal_size_bytes();
					if wal_bytes > CORE_WAL_BACKLOG_THRESHOLD_BYTES {
						checkpoint_wal_threshold(
							Arc::clone(maintainer),
							"core.db",
							CORE_WAL_BACKLOG_THRESHOLD_BYTES,
							&log_sink,
						)
						.await;
						last_core_checkpoint = Instant::now();
					} else if last_core_checkpoint.elapsed() >= WAL_CHECKPOINT_INTERVAL {
						checkpoint_wal_passive(Arc::clone(maintainer), "core.db", &log_sink).await;
						last_core_checkpoint = Instant::now();
					}
				}
				// logs.db：写入频率高但每行很小，用 8 MiB 阈值保持 -wal 很小。
				if let Some(maintainer) = &wal_checkpointers.logs {
					let wal_bytes = maintainer.wal_size_bytes();
					if wal_bytes > LOGS_WAL_BACKLOG_THRESHOLD_BYTES {
						checkpoint_wal_threshold(
							Arc::clone(maintainer),
							"logs.db",
							LOGS_WAL_BACKLOG_THRESHOLD_BYTES,
							&log_sink,
						)
						.await;
						last_logs_checkpoint = Instant::now();
					} else if last_logs_checkpoint.elapsed() >= WAL_CHECKPOINT_INTERVAL {
						checkpoint_wal_passive(Arc::clone(maintainer), "logs.db", &log_sink).await;
						last_logs_checkpoint = Instant::now();
					}
				}
			}
		}
	}
}

/// 对一条 pending 记录执行 `sync_data()`，成功后把 `durable` 翻回 1。
///
/// 返回 `true` 表示 blob 已同步且库里的标记已翻转。任何一步失败都只记录 warn，
/// 行保持 `durable=0`，由后续 sweep 重试（绝不因为同步失败回滚已完成的传输）。
///
/// **为什么这里是 async 上下文**：调用点是 [`durability_worker`] 的 async 主循环。
/// `sync_data()` 是真正的磁盘 IO（走 `spawn_blocking`），库里的标记翻转走
/// `run_write_async`（`send().await` + deadline），两者都不占 worker。
pub(crate) async fn sync_pending_entry(
	cas: &Cas,
	store: &StoreHandle,
	log_sink: &LogSink,
	request: &PendingSync,
) -> bool {
	let path = match cas.blob_path(&request.blob_sha256) {
		Ok(path) => path,
		Err(e) => {
			log_sink.log_warn(
				"Durability",
				&format!(
					"durable sync skipped: invalid blob sha256={}: {e}",
					request.blob_sha256
				),
				Some(&format!(
					"后台持久化同步跳过：blob SHA256 非法 {}: {e}",
					request.blob_sha256
				)),
			);
			return false;
		}
	};

	if let Err(e) = sync_data_blocking(cas, path.clone()).await {
		log_sink.log_warn(
			"Durability",
			&format!(
				"durable sync failed for blob {} ({}): {e}; leaving durable=0 for the 30s sweep",
				request.blob_sha256,
				path.display()
			),
			Some(&format!(
				"后台持久化同步失败: blob={}（{}）: {e}；保持 durable=0，等待 30s 周期 sweep 重试",
				request.blob_sha256,
				path.display()
			)),
		);
		return false;
	}

	let cache_sha = request.cache_sha256.clone();
	match store
		.run_write_async(move |s| s.mark_cache_durable(&cache_sha))
		.await
	{
		Ok(0) => {
			// 行已被删除/GC：blob 同步本身成功，但没有标记可翻。
			log_sink.log_warn(
				"Durability",
				&format!(
					"durable sync succeeded but no content_cache row matched sha256={}",
					request.cache_sha256
				),
				Some(&format!(
					"后台持久化同步成功，但没有匹配的 content_cache 行: sha256={}",
					request.cache_sha256
				)),
			);
			false
		}
		Ok(_) => true,
		Err(e) => {
			log_sink.log_warn(
				"Durability",
				&format!(
					"durable sync succeeded but marking durable=1 failed for sha256={}: {e}",
					request.cache_sha256
				),
				Some(&format!(
					"后台持久化同步成功，但写回 durable=1 失败: sha256={}: {e}",
					request.cache_sha256
				)),
			);
			false
		}
	}
}

/// 30 s 兜底 sweep：扫描 `content_cache.durable=0`，逐个补 `sync_data`。
///
/// 解析候选 blob 时使用 [`Store::sync_candidates_for_cache_sha`]：`content_cache`
/// 的键是 item content sha，而 FileList 传输的 blob 名是单个文件 sha，两者不同；
/// 候选列表同时覆盖两种情形。找不到任何 blob 时保持 pending 并记 warn。
///
/// **为什么这里是 async 上下文**：调用点是 [`durability_worker`] 的 async 主循环；
/// 三次库访问（查 pending / 查候选 / 翻 durable）都走 `run_write_async`，
/// `sync_data()` 仍走 `spawn_blocking`。
pub(crate) async fn sweep_durability_pending(
	cas: &Cas,
	store: &StoreHandle,
	log_sink: &LogSink,
) -> usize {
	let pending = match store
		.run_write_async(|s| s.select_durability_pending(DURABILITY_SWEEP_BATCH))
		.await
	{
		Ok(rows) => rows,
		Err(e) => {
			log_sink.log_warn(
				"Durability",
				&format!("durability sweep query failed: {e}"),
				Some(&format!("后台持久化 sweep 查询失败: {e}")),
			);
			return 0;
		}
	};

	let mut synced = 0usize;
	for cache_sha in pending {
		let key = cache_sha.clone();
		let candidates = match store
			.run_write_async(move |s| s.sync_candidates_for_cache_sha(&key))
			.await
		{
			Ok(v) => v,
			Err(e) => {
				log_sink.log_warn(
					"Durability",
					&format!("durability sweep candidate lookup failed for {cache_sha}: {e}"),
					Some(&format!(
						"后台持久化 sweep 解析候选 blob 失败: {cache_sha}: {e}"
					)),
				);
				continue;
			}
		};

		let mut synced_any = false;
		for blob_sha in &candidates {
			let Ok(path) = cas.blob_path(blob_sha) else {
				continue;
			};
			if !path.exists() {
				continue;
			}
			match sync_data_blocking(cas, path).await {
				Ok(()) => synced_any = true,
				Err(e) => log_sink.log_warn(
					"Durability",
					&format!(
						"durable sweep sync failed for blob {blob_sha} (cache sha {cache_sha}): {e}; leaving durable=0"
					),
					Some(&format!(
						"后台持久化 sweep 同步失败: blob={blob_sha}（缓存键 {cache_sha}）: {e}；保持 durable=0"
					)),
				),
			}
		}

		if !synced_any {
			log_sink.log_warn(
				"Durability",
				&format!(
					"durable sweep found no existing blob for cache sha {cache_sha}; leaving durable=0"
				),
				Some(&format!(
					"后台持久化 sweep 未找到缓存键 {cache_sha} 对应的磁盘 blob；保持 durable=0"
				)),
			);
			continue;
		}

		let key = cache_sha.clone();
		match store
			.run_write_async(move |s| s.mark_cache_durable(&key))
			.await
		{
			Ok(_) => synced += 1,
			Err(e) => log_sink.log_warn(
				"Durability",
				&format!("durable sweep failed to flip durable=1 for {cache_sha}: {e}"),
				Some(&format!(
					"后台持久化 sweep 写回 durable=1 失败: {cache_sha}: {e}"
				)),
			),
		}
	}
	synced
}

/// 在 `spawn_blocking` 里执行 `sync_data()`，绝不让磁盘 IO 占住 tokio worker。
async fn sync_data_blocking(cas: &Cas, path: std::path::PathBuf) -> std::io::Result<()> {
	let cas = cas.clone();
	tokio::task::spawn_blocking(move || cas.sync_data_file(&path))
		.await
		.map_err(std::io::Error::other)?
}
