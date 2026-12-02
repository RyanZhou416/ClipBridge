//! §4.4.8 / §4.4.9：生命周期与**六阶段关闭**的集成回归。
//!
//! 可观测面（都是公开 API，不碰私有字段）：
//! - `Core::get_status()` → `health.shutdown` =[`ShutdownReport` 的 JSON 投影]：
//!   `already_shut_down` / `final_phase` / `phases[]{phase,deadline_ms,elapsed_ms,overrun_ms?,status,detail?}`
//!   / `timed_out[]` / `elapsed_ms`；
//! - 事件流：`CORE_PHASE{SHUTTING_DOWN, step="seal"}` 在前、`CORE_PHASE{STOPPED}` 在最后；
//! - `status()` 的 `phase` 走 5 态 FSM（`RUNNING` → `SHUTTING_DOWN` → `STOPPED`）。
//!
//! Quiet 窗口用 `CB_SHUTDOWN_QUIET_MS=0` 注入（t23 交付的测试钩子），避免固定延时。

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use cb_core::api::events::CoreEvent;
use cb_core::api::{AppConfig, Core, CoreConfig, CoreEventSink};

/// 非阻塞收集型 sink（关闭流程里不能被回调按住，否则泵无法排空）。
#[derive(Default)]
struct CollectSink {
	events: Mutex<Vec<Value>>,
}

impl CollectSink {
	fn events(&self) -> Vec<Value> {
		self.events.lock().unwrap().clone()
	}

	fn len(&self) -> usize {
		self.events.lock().unwrap().len()
	}
}

impl CoreEventSink for CollectSink {
	fn emit(&self, event_json: String) {
		if let Ok(value) = serde_json::from_str::<Value>(&event_json) {
			self.events.lock().unwrap().push(value);
		}
	}
}

/// `CB_SHUTDOWN_QUIET_MS` 在 `Core::try_init` 时读取，所以必须在建 Core 之前设置。
fn use_zero_quiet_window() {
	std::env::set_var("CB_SHUTDOWN_QUIET_MS", "0");
}

fn core_in(dir: &Path, sink: Arc<CollectSink>) -> Core {
	let cfg = CoreConfig {
		device_id: "dev-shutdown".to_string(),
		device_name: "probe".to_string(),
		account_uid: "acct-probe".to_string(),
		account_password: "probe-password".to_string(),
		data_dir: dir.join("data").to_string_lossy().into_owned(),
		cache_dir: dir.join("cache").to_string_lossy().into_owned(),
		app_config: AppConfig::default(),
		disable_network: true,
	};
	Core::try_init(cfg, sink).expect("Core must initialize")
}

fn core_phases(events: &[Value]) -> Vec<Value> {
	events
		.iter()
		.filter(|event| event["type"] == "CORE_PHASE")
		.map(|event| event["payload"].clone())
		.collect()
}

/// §4.4.9：六阶段必须**按固定顺序**执行，且报告逐阶段落盘（名称/deadline/耗时）。
#[test]
fn six_shutdown_phases_run_in_order_and_are_reported() {
	use_zero_quiet_window();
	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(CollectSink::default());
	let core = core_in(dir.path(), sink.clone());

	core.shutdown();

	// 1) 报告形状与阶段顺序。
	let status = core.get_status().expect("get_status after shutdown");
	assert_eq!(status["status"], "Shutdown");
	assert_eq!(status["phase"], "STOPPED", "5 态 FSM 必须收敛到 STOPPED");

	let report = &status["health"]["shutdown"];
	assert!(
		report.is_object(),
		"关闭后 get_status().health.shutdown 必须存在: {report}"
	);
	assert_eq!(report["already_shut_down"].as_bool(), Some(false));
	assert_eq!(report["final_phase"], "STOPPED");

	let names: Vec<&str> = report["phases"]
		.as_array()
		.expect("phases 必须是数组")
		.iter()
		.map(|phase| phase["phase"].as_str().expect("phase 名"))
		.collect();
	assert_eq!(
		names,
		vec![
			"Seal",
			"Quiet",
			"Quiesce",
			"DrainNet",
			"DrainStore",
			"StopPump"
		],
		"§4.4.9 六阶段顺序不可变"
	);

	// 2) 每阶段都有 deadline 与实测耗时；正常路径不该超时。
	for phase in report["phases"].as_array().unwrap() {
		assert!(
			phase["deadline_ms"].as_u64().is_some_and(|ms| ms > 0),
			"每阶段必须有正 deadline: {phase}"
		);
		assert!(
			phase["elapsed_ms"].is_number(),
			"每阶段必须记录实测耗时: {phase}"
		);
		assert_eq!(phase["status"], "OK", "默认配置下不该有阶段失败/超时");
		assert!(
			phase.get("overrun_ms").is_none(),
			"未超时的阶段不得出现 overrun_ms: {phase}"
		);
	}
	assert_eq!(
		report["timed_out"].as_array().map(Vec::len),
		Some(0),
		"默认配置下 timed_out 必须为空"
	);

	// 3) 事件顺序：Seal 的 CORE_PHASE 在 STOPPED 之前，且 STOPPED 是最后一条。
	let phases = core_phases(&sink.events());
	let seal_at = phases
		.iter()
		.position(|phase| phase["phase"] == "SHUTTING_DOWN" && phase["step"] == "seal")
		.expect("阶段 1 必须发 CORE_PHASE{SHUTTING_DOWN, step=seal}");
	let stopped_at = phases
		.iter()
		.position(|phase| phase["phase"] == "STOPPED")
		.expect("阶段 6 必须发 CORE_PHASE{STOPPED}");
	assert!(seal_at < stopped_at, "Seal 必须早于 STOPPED");
	assert_eq!(
		stopped_at,
		phases.len() - 1,
		"STOPPED 必须是最后一条回调（之后永久静默）: {phases:?}"
	);
}

/// §4.4.9：第二次 `shutdown` 必须幂等——不重跑阶段、不覆盖首次报告。
#[test]
fn second_shutdown_is_idempotent_and_keeps_first_report() {
	use_zero_quiet_window();
	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(CollectSink::default());
	let core = core_in(dir.path(), sink.clone());

	core.shutdown();
	let first = core.get_status().expect("status")["health"]["shutdown"].clone();
	assert!(core.is_shutdown());

	core.shutdown();
	let second = core.get_status().expect("status")["health"]["shutdown"].clone();
	assert_eq!(
		first, second,
		"第二次 shutdown 必须立即返回（already=true）且不覆盖第一次的报告"
	);
}

/// §4.4.9：关闭完成后（阶段 6 之后）事件通道关闭，producer 入口永久静默。
#[test]
fn no_callbacks_after_shutdown_completes() {
	use_zero_quiet_window();
	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(CollectSink::default());
	let core = core_in(dir.path(), sink.clone());

	core.shutdown();
	assert!(
		core.probe_event_sink().is_closed(),
		"阶段 6 必须关闭事件队列（close 之后不再入队）"
	);
	let before = sink.len();

	core.emit_event(CoreEvent::PeerOnline {
		device_id: "after-shutdown".to_string(),
		name: None,
		addr: None,
	});
	core.emit_event(CoreEvent::TransferProgress {
		transfer_id: "tr-after".to_string(),
		bytes_done: 1,
		bytes_total: 2,
	});
	std::thread::sleep(Duration::from_millis(150));

	assert_eq!(
		sink.len(),
		before,
		"关闭完成后不得再有任何回调（producer 门 + 泵线程都已停）"
	);
	let phases = core_phases(&sink.events());
	assert_eq!(
		phases.last().map(|phase| phase["phase"].clone()),
		Some(Value::String("STOPPED".to_string())),
		"STOPPED 必须是最后一条回调"
	);
}

// G2（单阶段 deadline + 超时指名道姓）已移到独立测试二进制
// `cb_core/tests/shutdown_timeout.rs`：`__test_block_shutdown_phase` 是**进程级静态**，
// 放在本文件会与其余 shutdown 用例相互干扰。详见该文件头注释。
/// §4.4.1 I5（t49 回归）：`Core::shutdown()` 返回后 `health.tasks_alive` 必须为 0。
///
/// 观测面只用公开 API：`get_status()["health"]["tasks_alive"]`
/// （`runtime::Health::tasks_alive` = `CoreTasks::len()`，无锁原子读）。
///
/// 断言两件事：
/// 1. **关闭后收敛到 0**（有界重试 5 s，防“刚返回还没落账”）；
/// 2. **不回升**：关闭前后的两次观测必须非增（`before >= after == 0`）。
///
/// 说明：本文件一律 `disable_network: true`（hermetic），网络执行体不 spawn，
/// 因此基线通常就是 0 —— 这条用例证明的是“关闭结束后没有任何任务活下来”；
/// 带网络时 DrainNet/DrainStore/StopPump 的逐阶段非零序列需要联网场景，见
/// `tests/hub_concurrency_probe.rs` 的 core 构造方式。
#[test]
fn i5_shutdown_drains_the_core_task_tracker() {
	use_zero_quiet_window();
	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(CollectSink::default());
	let core = core_in(dir.path(), sink.clone());

	let tasks_alive = |core: &Core| -> usize {
		core.get_status().expect("get_status")["health"]["tasks_alive"]
			.as_u64()
			.expect("health.tasks_alive 必须是整数") as usize
	};

	let before = tasks_alive(&core);
	core.shutdown();

	let mut observed = Vec::new();
	let mut settled = None;
	let deadline = std::time::Instant::now() + Duration::from_secs(5);
	loop {
		let alive = tasks_alive(&core);
		if observed.last().copied() != Some(alive) {
			observed.push(alive);
		}
		if alive == 0 {
			settled = Some(alive);
			break;
		}
		if std::time::Instant::now() >= deadline {
			break;
		}
		std::thread::sleep(Duration::from_millis(10));
	}
	println!("health.tasks_alive: before_shutdown={before}, after_shutdown 序列={observed:?}");

	assert_eq!(
		settled,
		Some(0),
		"shutdown 返回后 health.tasks_alive 必须排空到 0（before={before}, 序列={observed:?}）"
	);
	assert!(
		observed.iter().all(|alive| *alive <= before),
		"关闭过程只能排空、不能新增任务（before={before}, 序列={observed:?}）"
	);
	// 关闭报告必须标明 DrainNet/DrainStore/StopPump 三个阶段都执行过（tasks 的
	// close/wait 落在 DrainNet 之后的关闭路径里；阶段缺失会让上面的 0 变成巧合）。
	let report = core.get_status().expect("status")["health"]["shutdown"].clone();
	let phases: Vec<String> = report["phases"]
		.as_array()
		.expect("phases 必须是数组")
		.iter()
		.filter_map(|phase| phase["phase"].as_str().map(str::to_owned))
		.collect();
	for expected in ["DrainNet", "DrainStore", "StopPump"] {
		assert!(
			phases.iter().any(|phase| phase == expected),
			"关闭报告缺少阶段 {expected}：{phases:?}"
		);
	}
}

/// §4.4.1 I5（t49 回归）：关闭后的 Core **不再接受新任务**。
///
/// `CoreTasks::close()` 之后任何 `spawn` 都会被立即 abort；对外的表现就是关闭后
/// 的命令入口直接失败（`ensure_running` 门），并且不会偷偷把任务塞进 tracker。
///
/// 注：`CoreTasks` 是 `pub(crate)`，集成层无法直接构造它来断言“close 后 spawn 被拒”；
/// 该语义的单测在 `cb_core/src/runtime/tasks.rs::close_rejects_new_tasks`（t46）。
/// 这里断言的是**可观测的那一半**：关闭后命令不再产生任务、`tasks_alive` 恒为 0。
#[test]
fn i5_closed_core_rejects_new_work() {
	use_zero_quiet_window();
	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(CollectSink::default());
	let core = core_in(dir.path(), sink.clone());

	core.shutdown();
	assert!(core.is_shutdown(), "shutdown 后 is_shutdown 必须为 true");

	let snapshot = cb_core::clipboard::ClipboardSnapshot::Text {
		text_utf8: "after-shutdown".to_string(),
		ts_ms: 1,
	};
	let error = core
		.ingest_local_copy_with_force(snapshot, false)
		.expect_err("关闭后摄入命令必须失败（不得悄悄排队）");
	let message = format!("{error:#}");
	assert!(
		message.contains("shutdown") || message.contains("关闭"),
		"错误必须指向“已关闭”，实际: {message}"
	);

	let alive = core.get_status().expect("status")["health"]["tasks_alive"]
		.as_u64()
		.expect("tasks_alive 必须是整数");
	assert_eq!(
		alive, 0,
		"被拒绝的命令不得产生新任务（tasks_alive={alive}）"
	);
}
