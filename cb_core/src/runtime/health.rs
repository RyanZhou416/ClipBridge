// cb_core/src/runtime/health.rs
//
// t23（§4.4.8）：`get_status().health` 的快照模型。
//
// 只做**数据聚合**：api 层把各执行体的真实读数（队列深度、丢弃计数、健康
// 原子、CPU 槽位、最近一次关闭报告）填进来，本文件负责稳定形状 + 序列化。
// 不引入任何执行体依赖，纯值类型，便于单测与跨 FFI 复用。
//
// 形状约定（§4.5.6 / §4.7）：字段全小写 snake_case；未知值用 `null` 而不是
// 伪造 0（`Option`），外壳据此区分“没有这个执行体”和“深度为 0”。

use std::collections::BTreeMap;

use serde::Serialize;

use super::lifecycle::Phase;
use super::shutdown::ShutdownReport;

/// 单个执行体的健康状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum ExecutorState {
	/// 正常。
	Ok,
	/// 降级（例如网络不可用，但 Core 仍服务）。
	Degraded,
	/// 执行体存活但处于 unhealthy（例如单条命令 panic 后置位）。
	Unhealthy,
	/// 已关闭 / 线程已退出。
	Closed,
	/// 无法判定（例如未启用）。
	Unknown,
}

/// 一个执行体的健康条目。
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ExecutorHealth {
	pub state: ExecutorState,
	/// 可读细节（失败原因、队列深度等）；不伪造。
	#[serde(skip_serializing_if = "Option::is_none")]
	pub detail: Option<String>,
}

impl ExecutorHealth {
	#[must_use]
	pub(crate) fn new(state: ExecutorState) -> Self {
		Self {
			state,
			detail: None,
		}
	}

	#[must_use]
	pub(crate) fn with_detail(mut self, detail: impl Into<String>) -> Self {
		self.detail = Some(detail.into());
		self
	}
}

/// 各执行体的命令队列深度（`None` = 该执行体没有可观测队列）。
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct QueueDepths {
	/// `cb-store` 写队列已用槽位（容量 256）。
	///
	/// 读数取 `mpsc::Sender` 的容量快照（`max_capacity - capacity`），不跨执行体
	/// 往返、不占用写线程；执行体存活期间**总有数值**（0 也是真实读数）。
	#[serde(skip_serializing_if = "Option::is_none")]
	pub store_cmd: Option<usize>,
	/// `cb-net-manager` 命令队列已用槽位。
	#[serde(skip_serializing_if = "Option::is_none")]
	pub net_cmd: Option<usize>,
	/// 事件泵待消费事件数（**事件泵**生产端不暴露精确深度，故恒为 `null`；
	/// 丢弃看 `dropped`）。
	#[serde(skip_serializing_if = "Option::is_none")]
	pub event_pending: Option<usize>,
	/// `cb-log-writer` 待写记录数。
	#[serde(skip_serializing_if = "Option::is_none")]
	pub log_pending: Option<usize>,
}

/// 丢弃计数（§4.4.5：丢弃必须可观测，绝不静默）。
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub(crate) struct DroppedCounts {
	/// 事件泵关键通道因队列满/已关闭而丢弃的事件数。
	pub event_critical: u64,
	/// 事件泵进度通道因队列满/已关闭而丢弃的事件数。
	pub event_progress: u64,
	/// `cb-log-writer` 因队列满/已关闭而丢弃的日志记录数。
	pub log: u64,
	/// `cb-store` **可丢类**（维护/统计）命令因命令队列满被丢弃的条数。
	///
	/// 只统计 `run_write_droppable` 的丢弃：可靠写（有界等待 + `Timeout`）与
	/// 可重试/观察类（`STORE_BUSY`）都不会静默丢命令（§4.4.2）。快照语义——
	/// 每次 `health()` 从原子计数 `load` 一次，不持有引用。
	pub store: u64,
}

/// CPU 槽位（§4.4.6）。
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub(crate) struct CpuSlots {
	pub total: usize,
	pub available: usize,
}

/// `get_status().health` 的完整快照。
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Health {
	/// 5 态 FSM 的字符串（`NEW` / `RUNNING` / `DEGRADED` / `SHUTTING_DOWN` / `STOPPED`）。
	pub phase: &'static str,
	/// `Degraded` 原因（恢复 `Running` 后为 `null`）。
	#[serde(skip_serializing_if = "Option::is_none")]
	pub degraded_reason: Option<String>,
	/// 各执行体状态（键：`store` / `log` / `net` / `event` / `content` / `runtime`）。
	pub executors: BTreeMap<&'static str, ExecutorHealth>,
	pub queues: QueueDepths,
	pub dropped: DroppedCounts,
	pub cpu_slots: CpuSlots,
	/// 最近一次关闭报告（未关闭过则为 `null`）。
	#[serde(skip_serializing_if = "Option::is_none")]
	pub shutdown: Option<ShutdownReport>,
	/// §4.4.1 I5：已登记但尚未结束的异步任务数（`TaskTracker::len()`，原子读）。
	pub tasks_alive: usize,
}

impl Health {
	#[must_use]
	pub(crate) fn new(phase: Phase, degraded_reason: Option<String>) -> Self {
		Self {
			phase: phase.as_str(),
			degraded_reason,
			executors: BTreeMap::new(),
			queues: QueueDepths::default(),
			dropped: DroppedCounts::default(),
			cpu_slots: CpuSlots::default(),
			shutdown: None,
			tasks_alive: 0,
		}
	}

	pub(crate) fn executor(&mut self, name: &'static str, health: ExecutorHealth) {
		self.executors.insert(name, health);
	}

	pub(crate) fn set_shutdown(&mut self, report: &ShutdownReport) {
		self.shutdown = Some(report.clone());
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::runtime::shutdown::{PhaseOutcome, PhaseStatus};

	#[test]
	fn health_serializes_null_for_unknown_queues_and_reason() {
		let mut health = Health::new(Phase::Running, None);
		health.executor("store", ExecutorHealth::new(ExecutorState::Ok));
		health.executor(
			"net",
			ExecutorHealth::new(ExecutorState::Degraded).with_detail("mDNS bind failed"),
		);
		let json = serde_json::to_value(&health).expect("health serializes");
		assert_eq!(json["phase"], "RUNNING");
		assert!(
			json.get("degraded_reason").is_none(),
			"None 必须省略，不伪造空串"
		);
		assert_eq!(json["executors"]["store"]["state"], "OK");
		assert_eq!(json["executors"]["net"]["state"], "DEGRADED");
		assert_eq!(json["executors"]["net"]["detail"], "mDNS bind failed");
		// 未知队列深度：字段整体省略（null 语义），不是 0。
		assert!(json["queues"].get("store_cmd").is_none());
		assert_eq!(json["dropped"]["event_critical"], 0);
		assert_eq!(
			json["dropped"]["store"], 0,
			"drop 计数是真实读数：0 也必须出现，不能省略"
		);
		assert_eq!(json["cpu_slots"]["total"], 0);
	}

	#[test]
	fn degraded_reason_is_visible_when_present() {
		let health = Health::new(Phase::Degraded, Some("cas reconcile failed".to_string()));
		let json = serde_json::to_value(&health).unwrap();
		assert_eq!(json["phase"], "DEGRADED");
		assert_eq!(json["degraded_reason"], "cas reconcile failed");
	}

	#[test]
	fn shutdown_report_is_embedded_verbatim() {
		let mut health = Health::new(Phase::Stopped, None);
		let report = ShutdownReport {
			already_shut_down: false,
			final_phase: "STOPPED".to_string(),
			phases: vec![PhaseOutcome {
				phase: "DrainNet",
				deadline_ms: 3000,
				elapsed_ms: 3010,
				overrun_ms: Some(10),
				status: PhaseStatus::Timeout,
				detail: Some("net manager did not exit".to_string()),
			}],
			timed_out: vec!["DrainNet"],
			elapsed_ms: 3020,
		};
		health.set_shutdown(&report);
		let json = serde_json::to_value(&health).unwrap();
		assert_eq!(json["shutdown"]["timed_out"][0], "DrainNet");
		assert_eq!(json["shutdown"]["phases"][0]["overrun_ms"], 10);
	}

	#[test]
	fn queue_depth_and_dropped_counts_round_trip() {
		let mut health = Health::new(Phase::Running, None);
		health.queues.store_cmd = Some(0);
		health.queues.net_cmd = Some(7);
		health.queues.log_pending = Some(3);
		health.dropped = DroppedCounts {
			event_critical: 2,
			event_progress: 5,
			log: 1,
			store: 4,
		};
		health.cpu_slots = CpuSlots {
			total: 4,
			available: 3,
		};
		let json = serde_json::to_value(&health).unwrap();
		assert_eq!(json["queues"]["net_cmd"], 7);
		assert_eq!(json["queues"]["log_pending"], 3);
		assert_eq!(json["dropped"]["event_progress"], 5);
		// store 的两个读数都是真实值（可丢类丢弃计数 + 队列深度），不是省略/null。
		assert_eq!(json["dropped"]["store"], 4);
		assert_eq!(
			json["queues"]["store_cmd"], 0,
			"存活执行体的深度 0 也是可读数值（区别于 null）"
		);
		assert_eq!(json["cpu_slots"]["available"], 3);
	}
}
