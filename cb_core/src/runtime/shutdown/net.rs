// cb_core/src/runtime/shutdown/net.rs
//
// §4.4.9 阶段 4（DrainNet）的网络侧收口（F1）。
//
// 从 `runtime/shutdown.rs` 抽出（纯移动 + F1 语义更新）：它只服务一个执行体
// （网络监督器），与六阶段引擎 / 回滚引擎没有别的耦合；抽出来同时让
// `shutdown.rs` 守住 §4.3.4 的 600 行硬预算。

use std::time::{Duration, Instant};

use super::super::budget;

/// §4.4.9 阶段 4（Drain net）的收口：等网络监督器退出 + **显式关闭**
/// Core 任务 tracker（Inner.tasks）。
///
/// 顺序：先等**监督器线程退出且命令面关闭**，再 `tasks.close()` + 有界等待
/// `tasks_alive == 0`。两次等待各自有预算（[`budget::SHUTDOWN_DRAIN_NET_WAIT`] /
/// [`budget::SHUTDOWN_DRAIN_CORE_TASKS_WAIT`]），且**和严格小于阶段 deadline**——
/// 否则单阶段耗时就变成两次等待之和，直接越过 deadline。超时只返回可读错误
/// （引擎记录 Failed/超时），**绝不 panic、不死等**。
///
/// F1：`net` 从“一个 NetManager 的 sender”变成 [`crate::net::NetHandle`]（跨重建
/// 稳定）。判据因此多一条：监督器**线程**必须真的结束（它退出前不会再起新平面），
/// 命令接收端随后关闭。两者都就绪后用零预算 join 回收线程句柄（此时必然立即返回）。
pub(crate) fn drain_net_and_core_tasks(
	net: Option<crate::net::NetHandle>,
	tasks: &super::super::CoreTasks,
) -> Result<(), String> {
	let mut failure = None;
	if let Some(handle) = net {
		let wait = budget::SHUTDOWN_DRAIN_NET_WAIT;
		let end = Instant::now() + wait;
		while !(handle.supervisor_finished() && handle.is_closed()) {
			if Instant::now() >= end {
				failure = Some(format!(
					"network supervisor (cb-net-manager) did not exit within {} ms; \
                     thread_finished={}, command receiver closed={}",
					wait.as_millis(),
					handle.supervisor_finished(),
					handle.is_closed()
				));
				break;
			}
			std::thread::sleep(Duration::from_millis(10));
		}
		if failure.is_none() && !handle.join_supervisor(Duration::ZERO) {
			failure = Some(
				"network supervisor thread was still running after its command receiver closed"
					.to_string(),
			);
		}
	}
	let tasks_wait = budget::SHUTDOWN_DRAIN_CORE_TASKS_WAIT;
	if !tasks.close_and_wait_bounded(tasks_wait) {
		let detail = format!(
			"core task tracker did not drain within {} ms; tasks_alive={}",
			tasks_wait.as_millis(),
			tasks.len()
		);
		let combined = failure.map_or_else(|| detail.clone(), |e| format!("{e}; {detail}"));
		return Err(combined);
	}
	failure.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::runtime::budget;
	use std::sync::Arc;

	/// L4：DrainNet 单次等待按自己的预算收敛（不能用 `deadline-50ms` 这类写法），
	/// 并保留指名诊断。
	#[test]
	fn drain_net_wait_is_bounded_within_phase_budget() {
		let tasks = crate::runtime::CoreTasks::new();
		let (tx, _rx) = tokio::sync::mpsc::channel::<crate::net::NetCmd>(1);
		// 监督器“仍在运行”：命令接收端没关（`_rx` 还活着）→ `is_closed()` 恒为 false。
		let handle = crate::net::NetHandle::new(
			tx,
			Arc::new(crate::net::NetSupervisorStatus::default()),
			None,
		);
		let started = Instant::now();
		let error =
			drain_net_and_core_tasks(Some(handle), &tasks).expect_err("receiver 仍开着必须报错");
		assert!(error.contains("cb-net-manager"), "必须指名诊断: {error}");
		let budget_ms = budget::SHUTDOWN_DRAIN_NET_WAIT.as_millis().to_string();
		assert!(error.contains(&budget_ms), "诊断必须带预算: {error}");
		assert!(started.elapsed() < budget::SHUTDOWN_DRAIN_NET_WAIT + Duration::from_millis(300));
	}
}
