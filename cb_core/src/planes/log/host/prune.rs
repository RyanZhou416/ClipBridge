// cb_core/src/planes/log/host/prune.rs
//
// t18 机械拆分：从 `planes/log/host.rs` 原样搬出的运行期保留策略（纯移动，零行为变更）。
// 只在 `cb-log-writer` 线程调用，调用方（Tokio worker）永远只做 `try_send`。

use super::*;
use crate::logs::LogStore;

/// 在 writer 线程的空闲分支里执行保留策略（自行加锁）。
pub(super) fn prune_now(store: &SharedStore, reason: &str) {
	let mut guard = match store.lock() {
		Ok(guard) => guard,
		Err(poisoned) => poisoned.into_inner(),
	};
	log_prune_locked(&mut guard, reason);
}

/// 执行一次保留策略并汇报结果；调用方必须已持有 `LogStore` 锁。
///
/// 只在 writer 线程调用。结果只打印计数（prune 失败也只打一次错误），不会回写
/// 日志表（避免“为了一条 prune 日志再触发一次 prune”的递归）。
pub(super) fn log_prune_locked(store: &mut LogStore, reason: &str) {
	match store.prune(crate::util::now_ms()) {
		Ok(stats) => {
			if stats.total_deleted() > 0 || stats.vacuumed {
				eprintln!(
					"[logs] runtime prune ({reason}): deleted_by_age={}, deleted_by_count={}, vacuumed={}",
					stats.deleted_by_age, stats.deleted_by_count, stats.vacuumed
				);
			}
		}
		Err(e) => eprintln!("[logs] runtime prune ({reason}) failed: {e}"),
	}
}
