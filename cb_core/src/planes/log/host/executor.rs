// cb_core/src/planes/log/host/executor.rs
//
// 机械拆分：从 `planes/log/host.rs` 原样搬出的 `cb-log-writer` 执行体循环（纯移动，零行为变更）。
// 命令面（[`LogSink`]）只负责入队；批量写事务、控制命令串行执行与丢弃率汇报都在本文件。

use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};

use super::prune::{log_prune_locked, prune_now};
use super::*;
use crate::logs::{insert_multilang_row, LogStore};

/// `cb-log-writer` 主循环（执行体唯一线程）：批量取写命令 → 一次事务写入 →
/// 串行执行控制命令（查询/清理/统计/health）→ 周期汇报丢弃率 → 按
/// [`PruneSchedule`] 执行日志保留策略。
///
/// F12：`prune` 只在**本线程**、批量提交之后/空闲超时分支里执行，调用方
/// （Tokio worker）永远只做 `try_send`，不会因为保留策略被阻塞。
pub(super) fn writer_loop(
	store: &SharedStore,
	rx: &Receiver<LogCmd>,
	dropped: &AtomicU64,
	written: &AtomicU64,
	queued: &AtomicU64,
	schedule: PruneSchedule,
) {
	let mut reported_dropped = 0u64;
	let mut last_report = Instant::now();
	let mut written_since_prune = 0u64;
	let mut last_prune = Instant::now();

	loop {
		let first = match rx.recv_timeout(LOG_SINK_IDLE_POLL) {
			Ok(LogCmd::Write(record)) => record,
			Ok(cmd) => {
				// 控制命令：与写路径串行执行（单写者语义），不参与批处理。
				handle_command(store, cmd, dropped, written, queued);
				continue;
			}
			Err(RecvTimeoutError::Timeout) => {
				// 空闲时也按时间触发（长期低日志量的进程同样需要兜底）。
				if schedule.due(written_since_prune, last_prune) {
					written_since_prune = 0;
					last_prune = Instant::now();
					prune_now(store, "timer");
				}
				report_dropped(dropped, &mut reported_dropped, &mut last_report);
				continue;
			}
			Err(RecvTimeoutError::Disconnected) => break,
		};

		let mut batch = Vec::with_capacity(LOG_SINK_BATCH_MAX);
		batch.push(first);
		let mut pending_cmd: Option<LogCmd> = None;
		let mut disconnected = false;
		while batch.len() < LOG_SINK_BATCH_MAX {
			match rx.try_recv() {
				Ok(LogCmd::Write(record)) => batch.push(record),
				Ok(cmd) => {
					// 控制命令先排队：先把前面的写命令落盘，再执行（保持可观测顺序）。
					pending_cmd = Some(cmd);
					break;
				}
				Err(TryRecvError::Empty) => break,
				Err(TryRecvError::Disconnected) => {
					disconnected = true;
					break;
				}
			}
		}

		let batch_len = batch.len() as u64;
		{
			// 与 FFI 查询路径共享同一把锁：查询最多等一个事务，writer 不会在
			// 持锁期间阻塞等待队列（队列由上面的循环排空）。
			let mut guard = lock_store(store);
			match write_batch(&guard, &batch) {
				Ok(()) => {
					written.fetch_add(batch_len, Ordering::Relaxed);
					written_since_prune = written_since_prune.saturating_add(batch_len);
				}
				Err(e) => {
					// 整批回滚：计入丢弃，绝不在 writer 里重试（避免永久卡死）。
					dropped.fetch_add(batch_len, Ordering::Relaxed);
					eprintln!("[logs] async log batch write failed ({batch_len} records): {e}");
				}
			}
			// 已经在持锁：直接在同一次临界区里做保留策略，避免二次加锁。
			if schedule.due(written_since_prune, last_prune) {
				written_since_prune = 0;
				last_prune = Instant::now();
				log_prune_locked(&mut guard, "counter");
			}
		}
		// 已提交（或已丢弃并计入）的写命令离开队列。
		let pending = queued.load(Ordering::Relaxed);
		queued.fetch_sub(pending.min(batch_len), Ordering::Relaxed);
		report_dropped(dropped, &mut reported_dropped, &mut last_report);

		if let Some(cmd) = pending_cmd {
			handle_command(store, cmd, dropped, written, queued);
		}
		if disconnected {
			break;
		}
	}

	// 退出前做最后一次汇报，避免最后一段丢弃静默丢失。
	let total = dropped.load(Ordering::Relaxed);
	if total > reported_dropped {
		eprintln!(
			"[logs] log sink dropped {} record(s) before shutdown (cumulative={total})",
			total - reported_dropped
		);
	}
}

/// 串行执行一条控制命令（只在本线程调用；`LogStore` 的访问全在锁内完成）。
fn handle_command(
	store: &SharedStore,
	cmd: LogCmd,
	dropped: &AtomicU64,
	written: &AtomicU64,
	queued: &AtomicU64,
) {
	match cmd {
		LogCmd::Write(record) => {
			// 不应出现（写命令都在批处理里消化），但保留兜底：单条写入。
			let guard = lock_store(store);
			if let Err(e) = write_batch(&guard, std::slice::from_ref(&record)) {
				eprintln!("[logs] single log write failed: {e}");
			}
			let pending = queued.load(Ordering::Relaxed);
			queued.fetch_sub(pending.min(1), Ordering::Relaxed);
		}
		LogCmd::AfterId {
			after_id,
			level_min,
			like,
			limit,
			lang,
			reply,
		} => {
			let guard = lock_store(store);
			let result =
				guard.query_after_id(after_id, level_min, like.as_deref(), limit, lang.as_deref());
			let _ = reply.send(result);
		}
		LogCmd::BeforeId {
			before_id,
			level_min,
			like,
			limit,
			lang,
			reply,
		} => {
			let guard = lock_store(store);
			let result = guard.query_before_id(
				before_id,
				level_min,
				like.as_deref(),
				limit,
				lang.as_deref(),
			);
			let _ = reply.send(result);
		}
		LogCmd::Latest {
			level_min,
			like,
			limit,
			lang,
			reply,
		} => {
			let guard = lock_store(store);
			let result = guard.query_latest(level_min, like.as_deref(), limit, lang.as_deref());
			let _ = reply.send(result);
		}
		LogCmd::Range {
			start_ms,
			end_ms,
			level_min,
			like,
			limit,
			offset,
			lang,
			reply,
		} => {
			let guard = lock_store(store);
			let result = guard.query_range(
				start_ms,
				end_ms,
				level_min,
				like.as_deref(),
				limit,
				offset,
				lang.as_deref(),
			);
			let _ = reply.send(result);
		}
		LogCmd::Stats { reply } => {
			let guard = lock_store(store);
			let _ = reply.send(guard.stats());
		}
		LogCmd::SourceStats { reply } => {
			let guard = lock_store(store);
			let _ = reply.send(guard.get_source_stats());
		}
		LogCmd::Prune { now_ms, reply } => {
			let mut guard = lock_store(store);
			let _ = reply.send(guard.prune(now_ms));
		}
		LogCmd::DeleteBefore { cutoff_ms, reply } => {
			let mut guard = lock_store(store);
			let _ = reply.send(guard.delete_before(cutoff_ms));
		}
		LogCmd::DeleteByIds { ids, reply } => {
			let mut guard = lock_store(store);
			let _ = reply.send(guard.delete_by_ids(&ids));
		}
		LogCmd::Clear { reply } => {
			let mut guard = lock_store(store);
			let _ = reply.send(guard.clear_logs_db());
		}
		LogCmd::Health { reply } => {
			let _ = reply.send(LogHealth {
				alive: true,
				queued: queued.load(Ordering::Relaxed),
				written: written.load(Ordering::Relaxed),
				dropped: dropped.load(Ordering::Relaxed),
			});
		}
		LogCmd::Shutdown => {
			// 正常关闭走 drop sender → Disconnected；这里只作为显式幂等标记。
		}
	}
}

/// 取 `logs.db` 连接（与 FFI 日志入口经 `Core::with_log_store` 共享同一把锁；锁中毒不影响继续写）。
fn lock_store(store: &SharedStore) -> std::sync::MutexGuard<'_, LogStore> {
	store
		.lock()
		.unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 在一个事务里写入一批记录；失败时整批回滚。
fn write_batch(store: &LogStore, batch: &[LogRecord]) -> anyhow::Result<()> {
	let tx = store.conn.unchecked_transaction()?;
	for record in batch {
		insert_multilang_row(
			&tx,
			record.ts_utc,
			record.level,
			&record.component,
			&record.category,
			&record.message_en,
			record.message_zh_cn.as_deref(),
			record.exception.as_deref(),
			record.props_json.as_deref(),
		)?;
	}
	tx.commit()?;
	Ok(())
}

/// 周期性汇报被丢弃的日志条数；只在 writer 线程调用。
fn report_dropped(dropped: &AtomicU64, reported: &mut u64, last_report: &mut Instant) {
	if last_report.elapsed() < LOG_SINK_DROP_REPORT_INTERVAL {
		return;
	}
	let total = dropped.load(Ordering::Relaxed);
	if total > *reported {
		eprintln!(
			"[logs] log sink dropped {} record(s) in the last {:?} \
             (writer is behind; cumulative={total})",
			total - *reported,
			last_report.elapsed()
		);
	}
	*reported = total;
	*last_report = Instant::now();
}
