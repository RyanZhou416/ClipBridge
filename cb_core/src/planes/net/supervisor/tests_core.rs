// cb_core/src/planes/net/supervisor/tests_core.rs
//
// F1 网络自愈：**有界性 / 关闭交互 / 状态边界 / Core 级集成**的验收测试。
//
// 夹具（`Step` / `PlaneScript` / `FakePlane` / `harness`）在 `tests.rs`；本文件只放
// 后半批用例，避免单个测试文件突破 §4.3.4 的 600 行硬预算。

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;

use super::tests::{
	drain_events, fast_policy, harness, install_plane_script, wait_until, PlaneScript, Step,
};
use super::{NetRestartPolicy, NetSupervisor, PlaneFactory, SupervisorOutcome};
use crate::net::NetCmd;
use crate::runtime::{budget, Phase};

/// 单个用例的上界：监督器循环任何时刻都必须能在毫秒级收敛（绝不死等）。
const TEST_TIMEOUT: Duration = std::time::Duration::from_secs(10);

// ---------------------------------------------------------------------------
// 3. 连续失败上限 → NET_UNRECOVERABLE 且不再重试
// ---------------------------------------------------------------------------
/// 验收「连续失败 10 次 → NET_UNRECOVERABLE 且不再重试」。
#[tokio::test]
async fn ten_consecutive_failures_emit_unrecoverable_and_stop_retrying() {
	let harness = harness(fast_policy());
	let failures = budget::NET_RESTART_MAX_CONSECUTIVE_FAILURES;
	let script = PlaneScript::new(
		(0..failures)
			.map(|_| Step::Die {
				reason: "transport init failed: bind error",
			})
			.collect(),
	);
	let built = script.built_counter();
	let factory = PlaneFactory {
		deps: None,
		script: Some(script),
	};
	let (cmd_tx, mut cmd_rx) = mpsc::channel(8);

	let mut supervisor = NetSupervisor::new(harness.ctx.clone(), factory, None);
	let supervisor = supervisor.run(&mut cmd_rx);
	let driver = async {
		// 放弃之后监督器会转入“保持 Degraded、只应答命令”的模式：再等一小会儿
		// 确认它**没有**继续重建。
		wait_until(|| built.load(Ordering::Acquire) >= failures).await;
		tokio::time::sleep(Duration::from_millis(30)).await;
		assert_eq!(
			built.load(Ordering::Acquire),
			failures,
			"放弃后绝不允许再起新平面（有界重试）"
		);
		cmd_tx.send(NetCmd::Shutdown).await.expect("must respond");
	};
	let (outcome, ()) =
		tokio::time::timeout(TEST_TIMEOUT, async { tokio::join!(supervisor, driver) })
			.await
			.expect("监督器不得死等");
	assert_eq!(outcome, SupervisorOutcome::Unrecoverable);

	let events = drain_events(&harness.queue);
	let recovering = events
		.iter()
		.filter(|event| event["type"] == "NET_RECOVERING")
		.count();
	assert_eq!(
		recovering,
		usize::try_from(failures - 1).unwrap(),
		"首启 + {} 次重建 = {} 次失败；NET_RECOVERING 只覆盖重建（不含首启）",
		failures - 1,
		failures
	);
	let unrecoverable: Vec<&Value> = events
		.iter()
		.filter(|event| event["type"] == "NET_UNRECOVERABLE")
		.collect();
	assert_eq!(unrecoverable.len(), 1, "终态事件只能发一次");
	assert_eq!(
		unrecoverable[0]["payload"]["attempts"], failures,
		"attempts 必须等于连续失败次数（含首启那一次）"
	);
	assert_eq!(
		unrecoverable[0]["payload"]["reason"],
		"transport init failed: bind error"
	);

	assert!(harness.ctx.status.unrecoverable());
	assert_eq!(harness.ctx.status.attempts(), failures - 1);
	assert_eq!(
		harness.lifecycle.phase(),
		Phase::Degraded,
		"放弃后必须保持 Degraded（不是 Running，也不是新阶段）"
	);

	// 退避序列：1,2,2,2,...（上限 2ms；共 failures-1 次等待）。
	let waited = harness.ctx.waited_backoffs.lock().unwrap().clone();
	assert_eq!(waited.len(), usize::try_from(failures - 1).unwrap());
	assert_eq!(waited[0], Duration::from_millis(1));
	assert!(
		waited[1..]
			.iter()
			.all(|delay| *delay == Duration::from_millis(2)),
		"退避必须夹到上限（不再增长）：{waited:?}"
	);
}

// ---------------------------------------------------------------------------
// 4. 关闭期间不重建
// ---------------------------------------------------------------------------

/// 验收「关闭期间不重建（shutdown 中途死掉 → 直接退出）」。
#[tokio::test]
async fn shutdown_during_backoff_stops_rebuilding() {
	// 故意把初始退避拉长，保证关闭发生在**退避等待中**。
	let policy = NetRestartPolicy {
		initial_delay: Duration::from_millis(500),
		max_delay: Duration::from_millis(500),
		jitter_percent: 0,
		..fast_policy()
	};
	let harness = harness(policy);
	let script = PlaneScript::new(vec![
		Step::Die {
			reason: "control endpoint (accept returned None)",
		},
		Step::Stable,
	]);
	let built = script.built_counter();
	let factory = PlaneFactory {
		deps: None,
		script: Some(script),
	};
	let (_cmd_tx, mut cmd_rx) = mpsc::channel::<NetCmd>(8);

	let mut supervisor = NetSupervisor::new(harness.ctx.clone(), factory, None);
	let supervisor = supervisor.run(&mut cmd_rx);
	let lifecycle = Arc::clone(&harness.lifecycle);
	let built_for_driver = Arc::clone(&built);
	let driver = async move {
		wait_until(|| built_for_driver.load(Ordering::Acquire) >= 1).await;
		// 此时监督器已进入退避等待；模拟阶段 1（Seal）。
		lifecycle.begin_shutdown().expect("seal");
	};
	let (outcome, ()) =
		tokio::time::timeout(TEST_TIMEOUT, async { tokio::join!(supervisor, driver) })
			.await
			.expect("关闭必须能在退避窗口内打断监督器（绝不死等）");
	assert_eq!(outcome, SupervisorOutcome::Shutdown);
	assert_eq!(
		built.load(Ordering::Acquire),
		1,
		"shutting_down 之后绝不允许再起新平面"
	);

	let events = drain_events(&harness.queue);
	assert!(
		events.iter().all(|event| event["type"] != "NET_RECOVERING"),
		"退避中被关闭打断时不应发“正在重建”：{events:#?}"
	);
}

// ---------------------------------------------------------------------------
// 5. 稳定运行 ≥ reset_after 才重置退避
// ---------------------------------------------------------------------------

/// 「连续运行 ≥ 60s 才重置」的等价断言（用注入的 `reset_after` 缩短时间）：
/// 一个**没跑够**的平面不能重置退避；跑够了才回到 initial。
#[tokio::test]
async fn backoff_resets_only_after_a_stable_run() {
	let policy = NetRestartPolicy {
		initial_delay: Duration::from_millis(4),
		max_delay: Duration::from_millis(16),
		jitter_percent: 0,
		reset_after: Duration::from_millis(40),
		..fast_policy()
	};
	let harness = harness(policy);
	let script = PlaneScript::new(vec![
		Step::Die { reason: "short" },
		Step::LiveThenDie {
			// 短于 `reset_after`：退避必须继续放大。
			uptime: Duration::from_millis(1),
			reason: "short",
		},
		Step::LiveThenDie {
			// 长于 `reset_after`：这一轮算“真的恢复过”，退避归零。
			uptime: Duration::from_millis(80),
			reason: "long",
		},
		Step::Stable,
	]);
	let built = script.built_counter();
	let factory = PlaneFactory {
		deps: None,
		script: Some(script),
	};
	let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
	let mut supervisor = NetSupervisor::new(harness.ctx.clone(), factory, None);
	let supervisor = supervisor.run(&mut cmd_rx);
	let driver = async {
		wait_until(|| built.load(Ordering::Acquire) >= 4).await;
		cmd_tx.send(NetCmd::Shutdown).await.expect("must respond");
	};
	let (outcome, ()) =
		tokio::time::timeout(TEST_TIMEOUT, async { tokio::join!(supervisor, driver) })
			.await
			.expect("监督器不得死等");
	assert_eq!(outcome, SupervisorOutcome::Shutdown);

	let waited = harness.ctx.waited_backoffs.lock().unwrap().clone();
	assert_eq!(
		waited,
		vec![
			Duration::from_millis(4), // 第 1 次重建
			Duration::from_millis(8), // 上一轮只跑了 1ms，退避继续放大
			Duration::from_millis(4), // 上一轮跑了 80ms ≥ 40ms：归零
		],
		"只有稳定运行 ≥ reset_after 才允许把退避重置为初始值"
	);
}

// ---------------------------------------------------------------------------
// 6. Core 级：instance_id / DB 信任不变、在线状态被清、health.net 可见
// ---------------------------------------------------------------------------

/// 测试事件收集器（真 Core 的事件泵会把信封 JSON 回调到这里）。
#[derive(Default)]
struct CollectingSink {
	events: Mutex<Vec<String>>,
}

impl CollectingSink {
	fn envelopes(&self) -> Vec<Value> {
		self.events
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
			.iter()
			.filter_map(|raw| serde_json::from_str::<Value>(raw).ok())
			.collect()
	}
}

impl crate::api::CoreEventSink for CollectingSink {
	fn emit(&self, json_event: String) {
		self.events
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
			.push(json_event);
	}
}

/// 验收「重建后旧会话/在线状态被清、DB 信任与 instance_id 不变」+ `health.net`。
///
/// 走**完整**的 `Core::try_init` → 事件泵 → `PeerRegistry` → `get_status()`，
/// 只有“平面”是脚本（真平面会绑真实 UDP 端口 + 起 mDNS）。
#[test]
fn core_rebuild_keeps_instance_and_trust_clears_online_and_exposes_health() {
	// 第 1 个平面：报 peer-x 在线后端点死亡；第 2 个平面稳定。
	// 注入短退避（真实值是 1s 起），让用例在毫秒级收敛。
	let script = PlaneScript::new(vec![
		Step::PeerOnlineThenDie {
			peer: "peer-x",
			reason: "control endpoint (accept returned None)",
		},
		Step::Stable,
	])
	.with_policy(NetRestartPolicy {
		initial_delay: Duration::from_millis(5),
		max_delay: Duration::from_millis(10),
		jitter_percent: 0,
		max_consecutive_failures: budget::NET_RESTART_MAX_CONSECUTIVE_FAILURES,
		reset_after: Duration::from_secs(30),
	});
	let built = script.built_counter();
	let shutdowns = script.shutdown_counter();
	install_plane_script(script);

	let temp = tempfile::tempdir().expect("temp dir");
	let data_dir = temp.path().to_string_lossy().to_string();
	let config = crate::api::CoreConfig {
		device_id: "dev-rebuild".to_string(),
		device_name: "Rebuild Test".to_string(),
		account_uid: "uid-rebuild".to_string(),
		account_password: "test_password".to_string(),
		data_dir: data_dir.clone(),
		cache_dir: data_dir,
		disable_network: false,
		..Default::default()
	};
	let sink = Arc::new(CollectingSink::default());
	let core = crate::api::Core::try_init(
		config,
		Arc::clone(&sink) as Arc<dyn crate::api::CoreEventSink>,
	)
	.expect("Core must initialize");
	let instance_before = core.instance_id().to_string();

	// 一条 TOFU 信任（`trusted_peers` 的 DB 行）：重建**不得**动它。
	core.inner
		.store()
		.run_write(|store| {
			store.save_peer_fingerprint(
				"uid-rebuild",
				"peer-x",
				"SHA256:trusted",
				crate::util::now_ms(),
			)
		})
		.expect("seed trusted peer");

	// 等重建真的发生（监督器起了第 2 个平面）。
	let deadline = std::time::Instant::now() + TEST_TIMEOUT;
	while built.load(Ordering::Acquire) < 2 {
		assert!(
			std::time::Instant::now() < deadline,
			"重建没有被尝试（built={}）：网络自愈未生效",
			built.load(Ordering::Acquire)
		);
		std::thread::sleep(Duration::from_millis(2));
	}
	assert_eq!(
		shutdowns.load(Ordering::Acquire),
		1,
		"重建前必须先关掉旧平面（旧会话发 PEER_OFFLINE）"
	);

	// 1) 重建**不重启 Core**：instance_id 不变、事件 seq 不重置、DB 信任不变。
	assert_eq!(
		core.instance_id(),
		instance_before,
		"重建绝不能换 instance_id（换 = 外壳会误判 Core 重建并清空本地投影）"
	);
	let fingerprint = core
		.inner
		.store()
		.run_write(|store| store.get_peer_fingerprint("uid-rebuild", "peer-x"))
		.expect("read trusted peer");
	assert_eq!(
		fingerprint.as_deref(),
		Some("SHA256:trusted"),
		"重建不得丢 trusted_peers（TOFU 信任是 DB 事实，跨重建保留）"
	);

	// 2) `health.net` 暴露重建次数 / 最近原因 / 未放弃 / 监督器存活。
	let status = core.get_status().expect("status");
	let net_health = &status["health"]["net"];
	assert_eq!(
		net_health["restart_attempts"], 1,
		"health.net.restart_attempts 必须真实反映重建次数: {status}"
	);
	assert_eq!(
		net_health["last_restart_reason"], "control endpoint (accept returned None)",
		"health.net.last_restart_reason 必须可读: {status}"
	);
	assert_eq!(net_health["unrecoverable"], false);
	assert_eq!(net_health["alive"], true);
	assert!(
		net_health.get("session_counts").is_none(),
		"查询线程读不到的会话计数必须省略（不可得 ≠ 0）"
	);
	assert_eq!(
		status["phase"], "RUNNING",
		"重建成功后阶段必须回到 RUNNING: {status}"
	);

	// 3) 旧在线状态被清：旧平面关闭时发 PEER_OFFLINE，对等体投影必须变离线。
	let peers = core.list_peers().expect("list_peers");
	let peer = peers
		.iter()
		.find(|peer| peer.device_id == "peer-x")
		.expect("peer-x 仍应在对等体投影里（历史条目，不应凭空消失）");
	assert_eq!(
		peer.state,
		crate::api::PeerConnectionState::Offline,
		"重建后旧会话的在线状态必须被清成 Offline（绝不能继续显示在线）"
	);

	// 4) 事件信封：同一 instance、seq 严格递增、且恰好一条 NET_RECOVERING。
	let envelopes = sink.envelopes();
	let recovering: Vec<&Value> = envelopes
		.iter()
		.filter(|event| event["type"] == "NET_RECOVERING")
		.collect();
	assert_eq!(recovering.len(), 1, "重建一次 → 一条 NET_RECOVERING");
	assert_eq!(recovering[0]["payload"]["attempt"], 1);
	assert!(
		envelopes
			.iter()
			.all(|event| event["instance_id"] == instance_before.as_str()),
		"所有事件信封必须共享同一个 instance_id（重建不换实例）"
	);
	let seqs: Vec<u64> = envelopes
		.iter()
		.filter_map(|event| event["seq"].as_u64())
		.collect();
	assert!(
		seqs.windows(2).all(|pair| pair[0] < pair[1]),
		"事件 seq 必须严格递增（重建不得重置序号源）: {seqs:?}"
	);

	core.shutdown();
	drop(core);
	drop(temp);
}
