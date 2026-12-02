// cb_core/src/api/core/diagnostics.rs
//
// 从 `api/mod.rs` 原样搬来（纯移动，零行为变更）：对端状态 DTO、
// `get_status().health` 的聚合快照与事件/对端水位投影。
use super::inner::Inner;

/// 对外暴露的设备状态 DTO
#[derive(Debug, Clone, serde::Serialize)]
pub struct PeerStatus {
	pub device_id: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub device_name: Option<String>, // 设备名称（从 HELLO 或 discovery 获取）
	pub state: PeerConnectionState, // 连接状态
	pub last_seen_ts_ms: i64,       // 最后见到时间
	pub share_to_peer: bool,        // Outbound allow（策略状态）
	pub accept_from_peer: bool,     // Inbound allow（策略状态）
}

/// 详细的连接状态枚举
#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub enum PeerConnectionState {
	Discovered, // 知道地址，但在退避或未连接
	Connecting, // 正在 TCP/QUIC 握手
	TransportReady,
	AccountVerifying,
	AccountVerified, // 账号已验证，正在查 Policy/TOFU
	Online,          // 完全可用
	Backoff,
	Offline, // 彻底断开
}

impl Inner {
	/// §4.4.8：`get_status().health` 的聚合快照。
	///
	/// 只读当前内存/原子计数，不触发 SQL、不跨执行体往返；未知值保持
	/// `Option::None`（序列化为省略字段），绝不伪造 0。
	#[must_use]
	pub(crate) fn health(&self) -> crate::runtime::Health {
		use crate::runtime::{CpuSlotHealth, ExecutorHealth, ExecutorState, Health};

		let mut health = Health::new(self.lifecycle().phase(), self.lifecycle().degraded_reason());

		// cb-store：healthy / unhealthy 原子 + 命令队列深度 + “可丢”类丢弃计数。
		//
		// 读数全部是**快照**（原子/容量读，不投递命令、不等待写线程），所以 `health`
		// 不会成为压垮写者的最后一根稻草。`dropped.store` 只统计可丢类（维护/统计）
		// 因队列满被丢弃的命令：可靠写与可重试类不会静默丢（§4.4.2 / §4.4.5）。
		let store = self.store();
		let store_state = if store.is_unhealthy() {
			ExecutorState::Unhealthy
		} else {
			ExecutorState::Ok
		};
		health.executor("store", ExecutorHealth::new(store_state));
		health.queues.store_cmd = Some(store.queue_depth());
		health.dropped.store = store.dropped_commands();

		// cb-log-writer：真实计数 + 队列深度。
		let log_health = self.log_executor_health();
		let log_state = if !log_health.alive {
			ExecutorState::Closed
		} else if log_health.dropped > 0 {
			ExecutorState::Degraded
		} else {
			ExecutorState::Ok
		};
		let mut log_entry = ExecutorHealth::new(log_state);
		if log_health.dropped > 0 {
			log_entry = log_entry.with_detail(format!(
				"{} log record(s) dropped (queue full/closed)",
				log_health.dropped
			));
		}
		health.executor("log", log_entry);
		health.queues.log_pending = Some(log_health.queued as usize);
		health.dropped.log = log_health.dropped;

		// cb-net-manager（= 网络监督器）：启停 + 命令队列深度 + 降级原因 + 自愈快照。
		//
		// F1：`net` 现在是一个**跨重建稳定**的监督器句柄——重建期间它保持打开
		// （`is_closed() == false`），只有监督器线程整个退出才会变 `CLOSED`。
		// 因此 `health.net` 里的 `restart_attempts` / `last_restart_reason` /
		// `unrecoverable` 就是“自愈进行到哪一步”的真实读数，读它不需要跨执行体往返。
		match self.net() {
			None => {
				health.executor(
					"net",
					ExecutorHealth::new(ExecutorState::Unknown).with_detail("disabled"),
				);
			}
			Some(handle) => {
				let closed = handle.is_closed();
				let state = if closed {
					ExecutorState::Closed
				} else if self.lifecycle().phase() == crate::runtime::Phase::Degraded {
					ExecutorState::Degraded
				} else {
					ExecutorState::Ok
				};
				let mut entry = ExecutorHealth::new(state);
				if state == ExecutorState::Degraded {
					if let Some(reason) = self.lifecycle().degraded_reason() {
						entry = entry.with_detail(reason);
					}
				}
				health.executor("net", entry);
				health.queues.net_cmd = Some(handle.queue_depth());
				health.net = Some(handle.health());
			}
		}

		// 事件泵：关闭状态 + 丢弃计数（关键事件被丢弃必须可见）。
		let event_state = if self.event_sink().is_closed() {
			ExecutorState::Closed
		} else {
			ExecutorState::Ok
		};
		health.executor("event", ExecutorHealth::new(event_state));
		health.dropped.event_critical = self.event_sink().dropped_critical();
		health.dropped.event_progress = self.event_sink().dropped_progress();

		// content（CAS）：惰性队列在 content 内部，这里只报“存活”。
		health.executor("content", ExecutorHealth::new(ExecutorState::Ok));
		// runtime 基座 + CPU 槽位。
		health.executor("runtime", ExecutorHealth::new(ExecutorState::Ok));
		health.tasks_alive = self.tasks_alive();
		// B5/D4：`total` 必须是本 Core 真实建出的槽位数（`CpuSlots` 的容量），
		// 不能硬编码 `CPU_SLOTS_MAX` —— 那只是上限；1~2 核机器上真实槽位是 1，
		// 硬编码会让 total/available 不同源、读出假的空闲度（§4.4.8：只报真实值）。
		health.cpu_slots = CpuSlotHealth {
			total: self.runtime().total_cpu_slots(),
			available: self.runtime().available_cpu_slots(),
		};

		if let Some(report) = self.shutdown_report() {
			health.set_shutdown(&report);
		}
		health
	}

	/// §4.5.6：当前 Core 实例 ID（`cb_init` 生成；变化即代表 Core 重建）。
	// 接入方：`get_status().instance_id`（本任务禁止改 `api/queries.rs`）。
	#[allow(dead_code)]
	#[must_use]
	pub(crate) fn event_instance_id(&self) -> &str {
		self.event_sink().instance_id()
	}

	/// §4.5.4：Core 事件水位（供 `get_status().event_seq` 与 `next_seq` 类查询）。
	// 接入方：`get_status().event_seq`。
	#[allow(dead_code)]
	#[must_use]
	pub(crate) fn event_seq(&self) -> u64 {
		self.event_sink().current_seq()
	}

	/// §4.4.8：日志执行体健康快照（`get_status().health` 的日志项）。
	// 接入方：`health()` / `get_status()`。
	#[allow(dead_code)]
	#[must_use]
	pub(crate) fn log_health(&self) -> crate::planes::log::LogHealth {
		self.log_executor_health()
	}
}
