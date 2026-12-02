//! §4.4.9 G2（D5）：**单阶段 deadline 生效 + 超时指名道姓** —— 独立测试二进制。
//!
//! 为什么单独成文件（并行稳定性）：`Core::__test_block_shutdown_phase` 是**进程级静态**
//! 覆盖（`runtime/shutdown.rs` 的 `TEST_BLOCK_PHASE`），会影响同进程内所有 `shutdown`。
//! 把它隔离到独立测试二进制（本文件只有这一个 `#[test]`），既不需要 `--test-threads=1`，
//! 也不需要 `sleep` 赌时序：卡住用“永不发送的 channel”实现，超时是**确定性事件**
//! （`blocked_action`，t41），deadline 必然触发。
//!
//! 代价：本二进制约 3–4 s（DrainNet deadline = 3 s，见 `runtime/budget.rs`）。

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use cb_core::api::{AppConfig, Core, CoreConfig, CoreEventSink};

/// 非阻塞收集型 sink（关闭流程里不能被回调按住）。
#[derive(Default)]
struct CollectSink {
	events: Mutex<Vec<Value>>,
}

impl CollectSink {
	fn events(&self) -> Vec<Value> {
		self.events.lock().unwrap().clone()
	}
}

impl CoreEventSink for CollectSink {
	fn emit(&self, event_json: String) {
		if let Ok(value) = serde_json::from_str::<Value>(&event_json) {
			self.events.lock().unwrap().push(value);
		}
	}
}

fn core_in(dir: &Path, sink: Arc<CollectSink>) -> Core {
	let cfg = CoreConfig {
		device_id: "dev-shutdown-timeout".to_string(),
		device_name: "probe".to_string(),
		account_uid: "acct-probe".to_string(),
		account_password: "probe-password".to_string(),
		data_dir: dir.join("data").to_string_lossy().into_owned(),
		cache_dir: dir.join("cache").to_string_lossy().into_owned(),
		app_config: AppConfig::default(),
		disable_network: true,
	};
	let sink: Arc<dyn CoreEventSink> = sink;
	Core::try_init(cfg, sink).expect("Core must initialize")
}

/// RAII：无论断言是否 panic，都清掉进程级钩子（避免污染同二进制的后续用例）。
struct ClearPhaseHook<'a>(&'a Core);

impl Drop for ClearPhaseHook<'_> {
	fn drop(&mut self) {
		self.0.__test_block_shutdown_phase(None);
	}
}

/// §4.4.9 G2：让 `DrainNet` 确定性卡住 → 真实 deadline 触发 →
/// `health.shutdown.timed_out` 必须指名道姓，且该阶段有 `overrun_ms` 与可读 `detail`。
#[test]
fn phase_deadline_is_enforced_and_timeout_is_named() {
	// Quiet 窗口可注入 0（t23 钩子），避免固定延时拖慢关闭。
	std::env::set_var("CB_SHUTDOWN_QUIET_MS", "0");

	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(CollectSink::default());
	let core = core_in(dir.path(), Arc::clone(&sink));

	// 注册“卡住 DrainNet”的进程级覆盖（t41），并用 RAII 保证清理。
	core.__test_block_shutdown_phase(Some("DrainNet"));
	let guard = ClearPhaseHook(&core);

	let started = Instant::now();
	core.shutdown();
	let elapsed = started.elapsed();
	drop(guard); // 显式清理（Drop 兜底：断言 panic 时同样会清）

	// ---- 报告：阶段结果 ----
	let status = core.get_status().expect("get_status after shutdown");
	assert_eq!(status["status"], "Shutdown");
	assert_eq!(
		status["phase"], "STOPPED",
		"关闭即使有阶段超时也要收敛到 STOPPED"
	);
	let report = &status["health"]["shutdown"];
	assert!(
		report.is_object(),
		"关闭后 health.shutdown 必须存在: {report}"
	);

	let phases = report["phases"].as_array().expect("phases 数组");
	let drain_net = phases
		.iter()
		.find(|phase| phase["phase"] == "DrainNet")
		.expect("DrainNet 必须在阶段表里");
	assert_eq!(
		drain_net["status"], "TIMEOUT",
		"被卡住的阶段必须标记 TIMEOUT: {drain_net}"
	);
	let overrun = drain_net["overrun_ms"]
		.as_u64()
		.expect("TIMEOUT 阶段必须有 overrun_ms");
	// `overrun_ms` 是「判定超时之后实际又多等了多久」。它**可以为 0**：deadline 到点时
	// 恰好检测到超时，或毫秒取整把亚毫秒截断。断言 `>= 1` 等于把时钟粒度当成契约，
	// 在并行负载下会翻（与 `t41` 修过的同类脆性一致）。
	// 真正的不变量是：阶段被标记 TIMEOUT、`overrun_ms` 字段存在、`detail` 指名到执行体。
	assert!(
		overrun < 60_000,
		"overrun_ms 应为亚秒级；出现异常大值说明 deadline 根本没生效: {drain_net}"
	);
	let detail = drain_net["detail"]
		.as_str()
		.expect("TIMEOUT 阶段必须有可读 detail");
	assert!(
		!detail.is_empty(),
		"detail 必须写明哪个执行体没退出: {drain_net}"
	);
	let deadline = drain_net["deadline_ms"]
		.as_u64()
		.expect("每阶段都有 deadline_ms");
	assert!(
		deadline >= 3_000,
		"按 runtime/budget.rs，DrainNet deadline 应 ≥3000ms，实际 {deadline}"
	);
	assert!(
		report["elapsed_ms"].as_u64().expect("elapsed_ms") >= deadline,
		"关闭总耗时必须覆盖卡住阶段的 deadline: {report}"
	);
	assert!(
		elapsed >= Duration::from_millis(deadline),
		"shutdown() 实际耗时 {elapsed:?} 必须 ≥ DrainNet deadline {deadline}ms"
	);

	// ---- timed_out：指名道姓 ----
	let timed_out: Vec<&str> = report["timed_out"]
		.as_array()
		.expect("timed_out 数组")
		.iter()
		.map(|name| name.as_str().expect("阶段名"))
		.collect();
	assert!(
		timed_out.contains(&"DrainNet"),
		"timed_out 必须包含被卡住的阶段名，实际 {timed_out:?}"
	);

	// ---- 其余阶段仍按期完成（超时是隔离的，不连锁拖垮别阶段）----
	for phase in phases {
		if phase["phase"] == "DrainNet" {
			continue;
		}
		assert_eq!(
			phase["status"], "OK",
			"非故障阶段不得被连带标记失败: {phase}"
		);
	}

	// ---- 阶段 6 之后：事件通道关闭（永久静默的可观测面）----
	assert!(
		core.probe_event_sink().is_closed(),
		"关闭完成后事件队列必须已 close"
	);

	// ---- 事件流：即便有阶段超时，最后一条回调仍必须是 CORE_PHASE{STOPPED} ----
	let events = sink.events();
	let stopped = events
		.iter()
		.rev()
		.find(|event| event["type"] == "CORE_PHASE")
		.expect("关闭至少要发出一条 CORE_PHASE");
	assert_eq!(
		stopped["payload"]["phase"], "STOPPED",
		"有阶段超时也必须收敛到 STOPPED 回调: {stopped}"
	);
}
