// cb_core/src/runtime/shutdown.rs
//
// t23（§4.4.9）：Shutdown 六阶段编排引擎。
//
// 六阶段是**数据**（`Vec<ShutdownAction>`），由 `api/mod.rs::Inner::shutdown`
// 按当前执行体句柄构建；本文件只负责：
// 1. **幂等**：`AtomicBool` 交换；第二次调用立即返回 `already_shut_down = true`；
// 2. **逐阶段 deadline**：每个 action 在独立线程里跑，调用方 `recv_timeout`
//    等待；超时即放弃并记录 **哪个 action、超了多少 ms**（§4.4.9 规则：
//    “超时即放弃并记录哪个执行体未按时退出，绝不死等”）；
// 3. **可观测报告**：`ShutdownReport` 交给 `get_status().health.shutdown`。
//
// Quiet 窗口（阶段 2）作为普通 action 注入，`ShutdownConfig` 可从环境变量
// 覆盖（`CB_SHUTDOWN_QUIET_MS`，测试可设 0，避免固定延时拖慢关闭测试）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::budget;
use super::lifecycle::Phase;

/// 环境变量：覆盖 Quiet 静默窗口（毫秒）。`0` 表示不做静默窗口（仅测试用）。
pub(crate) const SHUTDOWN_QUIET_ENV: &str = "CB_SHUTDOWN_QUIET_MS";

/// 关闭配置（目前只有 Quiet 窗口；后续阶段的 deadline 用 [`super::budget`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ShutdownConfig {
	/// 阶段 2 的静默窗口。
	pub quiet_window: Duration,
}

impl Default for ShutdownConfig {
	fn default() -> Self {
		Self {
			quiet_window: budget::SHUTDOWN_QUIET_WINDOW,
		}
	}
}

impl ShutdownConfig {
	/// 从环境变量解析（非法值/未设置回退默认；`0` 合法）。
	#[must_use]
	pub(crate) fn from_env() -> Self {
		Self::from_raw(std::env::var(SHUTDOWN_QUIET_ENV).ok().as_deref())
	}

	/// 纯函数解析（便于测试，不读环境）。
	#[must_use]
	pub(crate) fn from_raw(raw: Option<&str>) -> Self {
		let default = Self::default();
		let Some(raw) = raw else { return default };
		let Ok(ms) = raw.trim().parse::<u64>() else {
			return default;
		};
		// 上限必须**严格小于**阶段 deadline（见 `budget::SHUTDOWN_QUIET_MAX`）：
		// 配一个比 deadline 还长的窗口只会让 Quiet 阶段永远超时。
		Self {
			quiet_window: budget::SHUTDOWN_QUIET_MAX.min(Duration::from_millis(ms)),
		}
	}
}

/// 六阶段中某一阶段的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum PhaseStatus {
	/// 阶段动作在 deadline 内成功返回。
	Ok,
	/// 超过 deadline：已放弃等待（动作线程被 detach，绝不死等）。
	Timeout,
	/// 动作返回错误或 panic。
	Failed,
}

/// 单阶段结果（含“指名道姓”的超时信息）。
#[derive(Debug, Clone, Serialize)]
pub(crate) struct PhaseOutcome {
	/// 阶段名（§4.4.9 的六阶段之一）。
	pub phase: &'static str,
	/// 该 action 的 deadline（毫秒）。
	pub deadline_ms: u64,
	/// 实际等待耗时（毫秒）。
	pub elapsed_ms: u64,
	/// 超时了多少毫秒；仅在 `Timeout` 时存在。
	#[serde(skip_serializing_if = "Option::is_none")]
	pub overrun_ms: Option<u64>,
	pub status: PhaseStatus,
	/// 失败/超时的可读原因（含“哪个执行体未退出”）。
	#[serde(skip_serializing_if = "Option::is_none")]
	pub detail: Option<String>,
}

/// 关闭报告（`get_status().health.shutdown` 直接序列化它）。
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct ShutdownReport {
	/// 第二次及以后的 `shutdown` 调用：立即返回成功。
	pub already_shut_down: bool,
	/// 完成时 FSM 阶段（正常为 `STOPPED`；中途放弃则保留 `SHUTTING_DOWN`）。
	pub final_phase: String,
	pub phases: Vec<PhaseOutcome>,
	/// 超时的执行体名（指名道姓；`detail` 里带超时毫秒数）。
	pub timed_out: Vec<&'static str>,
	/// 关闭总耗时（毫秒）。
	pub elapsed_ms: u64,
}

/// 一个关闭阶段：名字 + deadline + 动作。
///
/// `run` 在独立线程执行，返回 `Ok(())` 表示该执行体已按期退出；
/// `Err(detail)` 表示动作本身失败（detail 会被记录）。
pub(crate) struct ShutdownAction {
	pub name: &'static str,
	pub deadline: Duration,
	pub run: Box<dyn FnOnce() -> Result<(), String> + Send>,
}

impl ShutdownAction {
	#[must_use]
	pub(crate) fn new(
		name: &'static str,
		deadline: Duration,
		run: impl FnOnce() -> Result<(), String> + Send + 'static,
	) -> Self {
		Self {
			name,
			deadline,
			run: Box::new(run),
		}
	}
}

/// 六阶段名（用于报告与测试断言顺序）。
#[cfg(test)]
pub(crate) const PHASE_NAMES: [&str; budget::SHUTDOWN_PHASE_COUNT] = [
	"Seal",
	"Quiet",
	"Quiesce",
	"DrainNet",
	"DrainStore",
	"StopPump",
];

/// 运行关闭阶段表（幂等）。
///
/// `gate` 是 Core 的 `is_shutdown` 原子：`swap(true)` 返回 `true` 说明已经在
/// 关闭中/已关闭，函数立即返回（§4.4.9：第二次 `cb_shutdown` 立即成功）。
pub(crate) fn run(mut actions: Vec<ShutdownAction>, gate: &AtomicBool) -> ShutdownReport {
	let started = Instant::now();
	// G2（t41）：测试钩子 —— 把命中阶段替换为确定性阻塞动作（见 `blocked_action`）。
	if let Some(phase) = test_block_phase() {
		for action in &mut actions {
			if action.name == phase.as_str() {
				let replacement = blocked_action(action.name, action.deadline);
				action.run = replacement.run;
			}
		}
	}
	if gate.swap(true, Ordering::AcqRel) {
		return ShutdownReport {
			already_shut_down: true,
			final_phase: Phase::ShuttingDown.as_str().to_string(),
			phases: Vec::new(),
			timed_out: Vec::new(),
			elapsed_ms: elapsed_ms(started),
		};
	}

	let mut report = ShutdownReport::default();
	for action in actions {
		let outcome = run_one(action);
		if outcome.status == PhaseStatus::Timeout {
			report.timed_out.push(outcome.phase);
		}
		report.phases.push(outcome);
	}
	report.final_phase = Phase::Stopped.as_str().to_string();
	report.elapsed_ms = elapsed_ms(started);
	report
}

/// init 失败回滚：把已登记的回滚动作按**逆序**（后建立的执行体先撤销）交给
/// 同一个单动作执行器（独立线程 + 逐动作 deadline）。
///
/// 与 [`run`] 的差异只有两点，且都不影响六阶段关闭语义：
/// 1. 不碰幂等门（`is_shutdown`）—— init 失败的 Core 从未进入服务态；
/// 2. 不推进 FSM（不会出现 `Stopped`）—— 回滚只负责把已建立的执行体收敛掉。
///
/// 幂等/顺序仍由调用方保证：`Core::try_init` 只把**已成功建立**的步骤登记为
/// 回滚动作，失败即返回，不存在重复执行。
pub(crate) fn run_rollback(actions: Vec<ShutdownAction>) -> Vec<PhaseOutcome> {
	actions.into_iter().rev().map(run_one).collect()
}

/// 执行一个阶段/回滚动作：独立线程跑动作，调用方按 `deadline` 有界等待。
///
/// 六阶段关闭（[`run`]）与 init 回滚（[`run_rollback`]）共用本函数——一套机制，
/// 两个用途：超时即放弃并记录**哪个动作、超了多少 ms**，绝不死等。
fn run_one(action: ShutdownAction) -> PhaseOutcome {
	let ShutdownAction {
		name,
		deadline,
		run,
	} = action;
	let phase_started = Instant::now();
	let (tx, rx) = mpsc::channel::<Result<(), String>>();
	let thread_name = format!("cb-shutdown-{name}");
	let spawned = std::thread::Builder::new()
		.name(thread_name)
		.spawn(move || {
			let _ = tx.send(run());
		});
	match spawned {
		Err(error) => PhaseOutcome {
			phase: name,
			deadline_ms: as_millis(deadline),
			elapsed_ms: elapsed_ms(phase_started),
			overrun_ms: None,
			status: PhaseStatus::Failed,
			detail: Some(format!("failed to spawn shutdown action thread: {error}")),
		},
		Ok(handle) => match rx.recv_timeout(deadline) {
			Ok(Ok(())) => {
				// 动作线程已把结果发回，join 只是回收（不会等 IO）。
				let _ = handle.join();
				PhaseOutcome {
					phase: name,
					deadline_ms: as_millis(deadline),
					elapsed_ms: elapsed_ms(phase_started),
					overrun_ms: None,
					status: PhaseStatus::Ok,
					detail: None,
				}
			}
			Ok(Err(detail)) => {
				let _ = handle.join();
				PhaseOutcome {
					phase: name,
					deadline_ms: as_millis(deadline),
					elapsed_ms: elapsed_ms(phase_started),
					overrun_ms: None,
					status: PhaseStatus::Failed,
					detail: Some(detail),
				}
			}
			Err(RecvTimeoutError::Timeout) => {
				// 超过 deadline：放弃等待，动作线程 detach（绝不死等）。
				let elapsed = elapsed_ms(phase_started);
				let overrun = elapsed.saturating_sub(as_millis(deadline));
				PhaseOutcome {
					phase: name,
					deadline_ms: as_millis(deadline),
					elapsed_ms: elapsed,
					overrun_ms: Some(overrun),
					status: PhaseStatus::Timeout,
					detail: Some(format!(
						"executor for phase {name} did not exit within {} ms (overrun {} ms); abandoned",
						as_millis(deadline),
						overrun
					)),
				}
			}
			Err(RecvTimeoutError::Disconnected) => {
				let _ = handle.join();
				PhaseOutcome {
					phase: name,
					deadline_ms: as_millis(deadline),
					elapsed_ms: elapsed_ms(phase_started),
					overrun_ms: None,
					status: PhaseStatus::Failed,
					detail: Some(format!(
						"executor for phase {name} panicked while shutting down"
					)),
				}
			}
		},
	}
}

/// §4.4.9 阶段 4（Drain net）的收口：等网络执行体退出 + **显式关闭**
/// Core 任务 tracker（Inner.tasks）。
///
/// 顺序：先等网络执行体退出，再 `tasks.close()` + 有界等待 `tasks_alive == 0`。
/// 两次等待各自有预算（[`budget::SHUTDOWN_DRAIN_NET_WAIT`] /
/// [`budget::SHUTDOWN_DRAIN_CORE_TASKS_WAIT`]），且**和严格小于阶段 deadline**——
/// 旧实现 `deadline-50ms` + `deadline` 会让单阶段耗时翻倍。超时只返回可读错误
/// （引擎记录 Failed/超时），**绝不 panic、不死等**。
pub(crate) fn drain_net_and_core_tasks(
	net: Option<tokio::sync::mpsc::Sender<crate::net::NetCmd>>,
	tasks: &super::CoreTasks,
) -> Result<(), String> {
	let mut failure = None;
	if let Some(tx) = net {
		let wait = budget::SHUTDOWN_DRAIN_NET_WAIT;
		let end = Instant::now() + wait;
		while !tx.is_closed() {
			if Instant::now() >= end {
				failure = Some(format!(
					"network manager (cb-net-manager) did not exit within {} ms; \
                     command receiver still open",
					wait.as_millis()
				));
				break;
			}
			std::thread::sleep(Duration::from_millis(10));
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
/// G2（t41）：**确定性卡住**的关闭动作 —— 阻塞在永不发送的 channel 上，
/// 与调度/负载无关，deadline 必然触发（不靠 sleep 或放大 margin）。
///
/// 用法（集成层）：`core.__test_block_shutdown_phase(Some("DrainNet"))` 后调
/// `core.shutdown()`，报告 `timed_out` 必然包含该阶段、`overrun_ms` 有值；
/// 测试结束时无需清理（动作线程随进程回收；引擎已 detach，绝不死等）。
#[must_use]
pub(crate) fn blocked_action(name: &'static str, deadline: Duration) -> ShutdownAction {
	ShutdownAction::new(name, deadline, move || {
		// `tx` 被闭包持有（`_keep`）→ `rx.recv()` 永不返回；线程在引擎超时后
		// 被 detach，因此这里不会拖住关闭流程。
		let (tx, rx) = std::sync::mpsc::channel::<()>();
		let _keep = tx;
		let _ = rx.recv();
		Ok(())
	})
}

/// 构造阶段 2（Quiet）的动作：固定静默窗口。
#[must_use]
pub(crate) fn quiet_action(config: ShutdownConfig) -> ShutdownAction {
	ShutdownAction::new("Quiet", budget::SHUTDOWN_QUIET_DEADLINE, move || {
		if !config.quiet_window.is_zero() {
			std::thread::sleep(config.quiet_window);
		}
		Ok(())
	})
}

// ---------------------------------------------------------------------------
// G2（t41）：可注入的“卡住阶段”钩子（仅测试用）
// ---------------------------------------------------------------------------
//
// 集成层（`cb_core/tests/shutdown_phases.rs`）是外部 crate，看不到 crate 内的
// `ShutdownAction`；因此通过 `Core::__test_block_shutdown_phase(Some("DrainNet"))`
// 注册一个进程级覆盖，`run()` 在开始前把命中阶段的动作替换成
// [`blocked_action`]（永不发送的 channel）——超时因此是**确定性事件**，
// 与 CPU 负载/调度抖动无关。生产代码不得调用（`#[doc(hidden)]`）。
static TEST_BLOCK_PHASE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub(crate) fn set_test_block_phase(phase: Option<&str>) {
	*TEST_BLOCK_PHASE
		.lock()
		.unwrap_or_else(std::sync::PoisonError::into_inner) = phase.map(str::to_owned);
}

fn test_block_phase() -> Option<String> {
	TEST_BLOCK_PHASE
		.lock()
		.unwrap_or_else(std::sync::PoisonError::into_inner)
		.clone()
}

impl crate::api::Core {
	/// G2（t41）/ `#[doc(hidden)]`：**仅测试用** —— 让指定关闭阶段确定性卡住
	/// （阻塞在永不发送的 channel 上，与调度/负载无关），供
	/// `tests/shutdown_phases.rs` 在真实 deadline 下断言 `timed_out` 指名道姓；
	/// `None` 清除。生产代码不得调用。
	#[doc(hidden)]
	pub fn __test_block_shutdown_phase(&self, phase: Option<&str>) {
		set_test_block_phase(phase);
	}
}

fn as_millis(duration: Duration) -> u64 {
	u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn elapsed_ms(started: Instant) -> u64 {
	as_millis(started.elapsed())
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::sync::atomic::AtomicBool;
	use std::sync::{Arc, Mutex};

	#[test]
	fn quiet_window_env_parses_and_bounds() {
		assert_eq!(
			ShutdownConfig::from_raw(None).quiet_window,
			budget::SHUTDOWN_QUIET_WINDOW
		);
		assert_eq!(
			ShutdownConfig::from_raw(Some("0")).quiet_window,
			Duration::ZERO
		);
		assert_eq!(
			ShutdownConfig::from_raw(Some(" 55 ")).quiet_window,
			Duration::from_millis(55)
		);
		// 非法值回退默认；过大值夹到“可配置上限”（必须 < 阶段 deadline）。
		assert_eq!(
			ShutdownConfig::from_raw(Some("nope")).quiet_window,
			budget::SHUTDOWN_QUIET_WINDOW
		);
		assert_eq!(
			ShutdownConfig::from_raw(Some("999999")).quiet_window,
			budget::SHUTDOWN_QUIET_MAX
		);
	}

	/// L5：**非 0** 静默窗口必须真的等待，且仍落在阶段 deadline 之内（Ok 而不是 Timeout）。
	#[test]
	fn quiet_action_honors_non_zero_window() {
		let started = Instant::now();
		let gate = AtomicBool::new(false);
		let config = ShutdownConfig {
			quiet_window: budget::SHUTDOWN_QUIET_MAX,
		};
		let report = run(vec![quiet_action(config)], &gate);
		assert_eq!(report.phases[0].status, PhaseStatus::Ok);
		assert!(started.elapsed() >= budget::SHUTDOWN_QUIET_MAX);
	}

	/// L4：DrainNet 单次等待按自己的预算收敛（旧实现等 `deadline-50ms`），并保留指名诊断。
	#[test]
	fn drain_net_wait_is_bounded_within_phase_budget() {
		let tasks = crate::runtime::CoreTasks::new();
		let (tx, _rx) = tokio::sync::mpsc::channel::<crate::net::NetCmd>(1);
		let started = Instant::now();
		let error =
			drain_net_and_core_tasks(Some(tx), &tasks).expect_err("receiver 仍开着必须报错");
		assert!(error.contains("cb-net-manager"), "必须指名诊断: {error}");
		let budget_ms = budget::SHUTDOWN_DRAIN_NET_WAIT.as_millis().to_string();
		assert!(error.contains(&budget_ms), "诊断必须带预算: {error}");
		assert!(started.elapsed() < budget::SHUTDOWN_DRAIN_NET_WAIT + Duration::from_millis(300));
	}

	#[test]
	fn phases_run_in_order_and_report_ok() {
		let order = Arc::new(Mutex::new(Vec::new()));
		let actions = PHASE_NAMES
			.iter()
			.map(|name| {
				let order = Arc::clone(&order);
				ShutdownAction::new(name, Duration::from_millis(500), move || {
					order.lock().unwrap().push(*name);
					Ok(())
				})
			})
			.collect();
		let gate = AtomicBool::new(false);
		let report = run(actions, &gate);
		assert!(!report.already_shut_down);
		assert_eq!(report.timed_out.len(), 0);
		assert_eq!(report.phases.len(), budget::SHUTDOWN_PHASE_COUNT);
		let names: Vec<_> = report.phases.iter().map(|p| p.phase).collect();
		assert_eq!(names, PHASE_NAMES.to_vec());
		assert!(report.phases.iter().all(|p| p.status == PhaseStatus::Ok));
		assert_eq!(order.lock().unwrap().len(), budget::SHUTDOWN_PHASE_COUNT);
		assert!(gate.load(Ordering::Acquire), "关闭后 gate 必须保持已置位");
	}

	#[test]
	fn timeout_names_the_action_and_overrun() {
		// t41：**确定性**超时 —— 动作阻塞在永不发送的 channel 上（`blocked_action`），
		// 与 CPU 负载/调度抖动完全无关；不再依赖 sleep(250ms) 与 30ms deadline 的竞态。
		let actions = vec![
			blocked_action("DrainSlow", Duration::from_millis(20)),
			ShutdownAction::new("Seal", Duration::from_millis(200), || Ok(())),
		];
		let gate = AtomicBool::new(false);
		let report = run(actions, &gate);
		assert_eq!(report.timed_out, vec!["DrainSlow"]);
		let slow = &report.phases[0];
		assert_eq!(slow.status, PhaseStatus::Timeout);
		assert_eq!(slow.phase, "DrainSlow");
		// overrun 由引擎实测（elapsed - deadline）；确定性阻塞保证 elapsed >= deadline。
		assert!(slow.overrun_ms.is_some(), "必须记录超时毫秒数");
		assert!(
			slow.overrun_ms.unwrap_or(u64::MAX) < 5_000,
			"overrun 不应是巨大值（说明动作确实是阻塞而非睡眠补偿）: {slow:?}"
		);
		assert!(slow
			.detail
			.as_deref()
			.unwrap_or_default()
			.contains("DrainSlow"));
		// 超时后仍继续执行后续阶段（绝不死等/不中止）。
		assert_eq!(report.phases[1].status, PhaseStatus::Ok);
	}

	#[test]
	fn second_shutdown_is_idempotent() {
		let gate = AtomicBool::new(true);
		let report = run(
			vec![ShutdownAction::new(
				"Seal",
				Duration::from_millis(10),
				|| Ok(()),
			)],
			&gate,
		);
		assert!(report.already_shut_down);
		assert_eq!(report.phases.len(), 0);
		assert_eq!(report.timed_out.len(), 0);
	}

	#[test]
	fn action_error_is_recorded_not_panicking() {
		let gate = AtomicBool::new(false);
		let report = run(
			vec![ShutdownAction::new(
				"DrainStore",
				Duration::from_millis(200),
				|| Err("store thread missing".to_string()),
			)],
			&gate,
		);
		assert_eq!(report.phases[0].status, PhaseStatus::Failed);
		assert_eq!(
			report.phases[0].detail.as_deref(),
			Some("store thread missing")
		);
		assert_eq!(report.timed_out.len(), 0);
	}

	#[test]
	fn quiet_action_is_injectable_and_zero_cost() {
		let gate = AtomicBool::new(false);
		let report = run(
			vec![quiet_action(ShutdownConfig {
				quiet_window: Duration::ZERO,
			})],
			&gate,
		);
		assert_eq!(report.phases[0].status, PhaseStatus::Ok);
		assert!(report.elapsed_ms < budget::SHUTDOWN_QUIET_WINDOW.as_millis() as u64);
	}

	/// init 回滚（H3）：动作按**逆序**执行（后建立的执行体先撤销），且不碰 FSM
	/// 幂等门（本函数没有 gate 参数，不存在“回滚被当成第二次关闭”的可能）。
	#[test]
	fn rollback_runs_actions_in_reverse_creation_order() {
		let order = Arc::new(Mutex::new(Vec::new()));
		let actions = ["log-writer", "event-pump", "runtime"]
			.iter()
			.map(|name| {
				let order = Arc::clone(&order);
				ShutdownAction::new(name, Duration::from_millis(500), move || {
					order.lock().unwrap().push(*name);
					Ok(())
				})
			})
			.collect();
		let outcomes = run_rollback(actions);
		assert_eq!(
			order.lock().unwrap().as_slice(),
			&["runtime", "event-pump", "log-writer"],
			"回滚必须逆序（后建立的先撤销）"
		);
		assert_eq!(outcomes.len(), 3);
		assert!(outcomes.iter().all(|o| o.status == PhaseStatus::Ok));
	}

	/// init 回滚复用同一套 deadline 语义：失败/超时只记录，绝不死等、绝不 panic。
	#[test]
	fn rollback_records_failed_and_timed_out_actions_without_panicking() {
		let outcomes = run_rollback(vec![
			ShutdownAction::new("ok", Duration::from_millis(500), || Ok(())),
			ShutdownAction::new("failed", Duration::from_millis(500), || {
				Err("store thread missing".to_string())
			}),
			blocked_action("blocked", Duration::from_millis(20)),
		]);
		// 逆序：blocked → failed → ok。
		assert_eq!(outcomes[0].phase, "blocked");
		assert_eq!(outcomes[0].status, PhaseStatus::Timeout);
		assert!(outcomes[0].overrun_ms.is_some());
		assert_eq!(outcomes[1].status, PhaseStatus::Failed);
		assert_eq!(outcomes[1].detail.as_deref(), Some("store thread missing"));
		assert_eq!(outcomes[2].status, PhaseStatus::Ok);
	}
}
