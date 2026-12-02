// cb_core/src/planes/net/supervisor/tests.rs
//
// F1 网络自愈的验收测试。
//
// # 为什么用“假平面”而不是真的拔网线
//
// 生产触发点只有一个：quinn 的端点驱动丢失后 `accept()` 恒返回 `Ready(None)`，
// 这在**进程内不可注入**（要么真关掉承载驱动的 runtime，要么等真实故障）。因此
// 这里把监督器的**平面工厂**做成注入点：`Step` 描述“这一轮平面怎么活/怎么死”，
// `FakePlane` 复刻真 `NetManager` 的两条对外契约——
// 1. `run()` 直到 `NetCmd::Shutdown`（正常关闭）或端点不可用（需要重建）才返回；
// 2. `shutdown()` 收掉会话并让（它知道的）peer 变离线（真路径由 SessionActor
//    退出时的 `PEER_OFFLINE` 完成）。
//
// 这样退避、事件序、放弃条件、关闭交互全部走**生产代码路径**（`run_supervisor`），
// 只有“Transport 死活”这一层是脚本。Core 级用例（最后一个）甚至走了完整的
// `Core::try_init` → 事件泵 → `PeerRegistry` → `get_status()`，因此
// “instance_id 不变 / DB 信任不变 / 在线状态被清 / health.net 可见”是真断言。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;

use super::{
	NetRestartPolicy, NetSupervisor, NetSupervisorStatus, PlaneFactory, SupervisorContext,
	SupervisorOutcome,
};
use crate::api::events::CoreEvent;
use crate::api::sink::{EventQueue, EventSeq};
use crate::net::NetCmd;
use crate::runtime::budget;
use crate::runtime::{Lifecycle, Phase};

/// 单个用例的上界：监督器循环任何时刻都必须能在毫秒级收敛（绝不死等）。
const TEST_TIMEOUT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// 注入点：脚本化平面
// ---------------------------------------------------------------------------

/// 一轮假平面要演的事。
#[derive(Clone)]
pub(super) enum Step {
	/// 就绪后**立刻**以“端点不可用”退出（= 假 Transport 会死）。
	Die { reason: &'static str },
	/// 就绪后运行 `uptime` 再以端点不可用退出（用于“稳定运行 ≥ reset_after”）。
	LiveThenDie {
		uptime: Duration,
		reason: &'static str,
	},
	/// 就绪后一直运行到收到 `NetCmd::Shutdown`（稳定平面）。
	Stable,
	/// 初始化失败（Transport/mDNS 起不来）：这一轮不产生平面。
	InitFail { reason: &'static str },
	/// 就绪后先发 `PEER_ONLINE`，再以端点不可用退出；关闭时补 `PEER_OFFLINE`
	/// （复刻真 NetManager 的“会话在线 → 关闭 → 离线”契约）。
	PeerOnlineThenDie {
		peer: &'static str,
		reason: &'static str,
	},
}

/// 脚本化平面工厂的脚本（进程级安装，供 Core 级用例使用；也可直接构造）。
pub(super) struct PlaneScript {
	steps: VecDeque<Step>,
	built: Arc<AtomicU32>,
	shutdowns: Arc<AtomicU32>,
	/// 注入的重建策略（`None` = 调用方传进来的生产策略）。
	pub(super) policy: Option<NetRestartPolicy>,
}

impl PlaneScript {
	pub(super) fn new(steps: Vec<Step>) -> Self {
		Self {
			steps: steps.into(),
			built: Arc::new(AtomicU32::new(0)),
			shutdowns: Arc::new(AtomicU32::new(0)),
			policy: None,
		}
	}

	pub(super) fn with_policy(mut self, policy: NetRestartPolicy) -> Self {
		self.policy = Some(policy);
		self
	}

	/// 已请求构建的平面次数（含首启）——测试用它等“重建真的发生了”。
	pub(super) fn built_counter(&self) -> Arc<AtomicU32> {
		Arc::clone(&self.built)
	}

	/// 已关闭的平面次数——断言“旧平面先被关掉，再重建”。
	pub(super) fn shutdown_counter(&self) -> Arc<AtomicU32> {
		Arc::clone(&self.shutdowns)
	}

	/// 下一轮平面；脚本耗尽后一律返回“稳定平面”（绝不回落到真气平面——
	/// 单测不得绑真实端口）。
	pub(super) fn next(
		&mut self,
		events: &crate::api::sink::EventSink,
		_attempt: u32,
	) -> Result<FakePlane, String> {
		self.built.fetch_add(1, Ordering::AcqRel);
		let step = self.steps.pop_front().unwrap_or(Step::Stable);
		if let Step::InitFail { reason } = step {
			return Err(reason.to_string());
		}
		Ok(FakePlane {
			step,
			events: events.clone(),
			shutdowns: Arc::clone(&self.shutdowns),
			peer: None,
		})
	}
}

/// 进程级安装：下一个 `spawn_net_supervisor`（即下一个 `Core::try_init`）用这份脚本。
pub(super) fn install_plane_script(script: PlaneScript) {
	*INSTALLED
		.lock()
		.unwrap_or_else(std::sync::PoisonError::into_inner) = Some(script);
}

pub(super) fn take_installed_script() -> Option<PlaneScript> {
	INSTALLED
		.lock()
		.unwrap_or_else(std::sync::PoisonError::into_inner)
		.take()
}

static INSTALLED: Mutex<Option<PlaneScript>> = Mutex::new(None);

/// 假平面（代 `NetManager`）：`run`/`shutdown` 的语义与真实现一致。
pub(super) struct FakePlane {
	step: Step,
	events: crate::api::sink::EventSink,
	shutdowns: Arc<AtomicU32>,
	/// 本平面“知道”的在线 peer（关闭时发 `PEER_OFFLINE`）。
	peer: Option<&'static str>,
}

impl FakePlane {
	pub(super) async fn run(&mut self, cmd_rx: &mut mpsc::Receiver<NetCmd>) -> super::NetRunExit {
		use super::NetRunExit;
		let step = self.step.clone();
		match step {
			Step::Die { reason } => NetRunExit::TransportUnusable {
				detail: reason.to_string(),
			},
			Step::PeerOnlineThenDie { peer, reason } => {
				self.peer = Some(peer);
				self.events.emit(CoreEvent::PeerOnline {
					device_id: peer.to_string(),
					name: Some("Fake peer".to_string()),
					addr: None,
				});
				NetRunExit::TransportUnusable {
					detail: reason.to_string(),
				}
			}
			Step::LiveThenDie { uptime, reason } => {
				let pause = tokio::time::sleep(uptime);
				tokio::pin!(pause);
				loop {
					tokio::select! {
						() = &mut pause => {
							return NetRunExit::TransportUnusable { detail: reason.to_string() };
						}
						cmd = cmd_rx.recv() => {
							if matches!(cmd, None | Some(NetCmd::Shutdown)) {
								return NetRunExit::Shutdown;
							}
						}
					}
				}
			}
			Step::Stable => loop {
				match cmd_rx.recv().await {
					None | Some(NetCmd::Shutdown) => return NetRunExit::Shutdown,
					Some(_) => {}
				}
			},
			Step::InitFail { .. } => unreachable!("InitFail 不产生平面"),
		}
	}

	// 与真 `NetManager::shutdown` 保持同一形状（`async`）：监督器只有一条
	// `plane.shutdown().await` 调用路径，夹具不该因为“假平面没 await”而分叉。
	#[allow(clippy::unused_async, clippy::unused_async_trait_impl)]
	pub(super) async fn shutdown(&mut self) {
		self.shutdowns.fetch_add(1, Ordering::AcqRel);
		if let Some(peer) = self.peer {
			self.events.emit(CoreEvent::PeerOffline {
				device_id: peer.to_string(),
				reason: "transport rebuilt".to_string(),
			});
		}
	}
}

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

/// 快速但结构相同的退避策略（真实值 1s → 60s，见 `runtime::budget`）。
pub(super) fn fast_policy() -> NetRestartPolicy {
	NetRestartPolicy {
		initial_delay: Duration::from_millis(1),
		max_delay: Duration::from_millis(2),
		jitter_percent: 0,
		max_consecutive_failures: budget::NET_RESTART_MAX_CONSECUTIVE_FAILURES,
		reset_after: Duration::from_secs(30),
	}
}

pub(super) struct Harness {
	pub(super) ctx: SupervisorContext,
	pub(super) queue: EventQueue,
	pub(super) lifecycle: Arc<Lifecycle>,
}

pub(super) fn harness(policy: NetRestartPolicy) -> Harness {
	let (events, queue) =
		crate::api::sink::EventSink::open("inst-net-supervisor-test", EventSeq::new(), 256);
	let lifecycle = Arc::new(Lifecycle::new());
	lifecycle
		.transition(Phase::Running)
		.expect("test starts running");
	let ctx = SupervisorContext {
		policy,
		events,
		lifecycle: Arc::clone(&lifecycle),
		status: Arc::new(NetSupervisorStatus::default()),
		log_sink: None,
		waited_backoffs: Arc::new(Mutex::new(Vec::new())),
	};
	Harness {
		ctx,
		queue,
		lifecycle,
	}
}

/// 取走已入队事件并解析。
pub(super) fn drain_events(queue: &EventQueue) -> Vec<Value> {
	let mut out = Vec::new();
	while let Ok(raw) = queue.try_recv() {
		out.push(serde_json::from_str::<Value>(&raw).expect("event must be JSON"));
	}
	out
}

pub(super) fn types(events: &[Value]) -> Vec<String> {
	events
		.iter()
		.map(|event| event["type"].as_str().unwrap_or("<none>").to_string())
		.collect()
}

fn phase_steps(events: &[Value]) -> Vec<String> {
	events
		.iter()
		.filter(|event| event["type"] == "CORE_PHASE")
		.map(|event| {
			format!(
				"{}:{}",
				event["payload"]["phase"].as_str().unwrap_or("?"),
				event["payload"]["step"].as_str().unwrap_or("-")
			)
		})
		.collect()
}

/// 等到 `condition` 成立（有界）。
pub(super) async fn wait_until(mut condition: impl FnMut() -> bool) {
	let deadline = tokio::time::Instant::now() + TEST_TIMEOUT;
	while !condition() {
		assert!(
			tokio::time::Instant::now() < deadline,
			"等待超时：监督器没有在 {TEST_TIMEOUT:?} 内推进"
		);
		tokio::time::sleep(Duration::from_millis(1)).await;
	}
}

// ---------------------------------------------------------------------------
// 2. 死亡 → 重建 → 事件按序 + 退避序列 + 旧平面先关
// ---------------------------------------------------------------------------

/// 验收「注入会死的假 Transport → 重建被尝试、退避序列符合预期、事件按序发出」。
#[tokio::test]
async fn death_triggers_rebuild_with_ordered_events_and_backoff() {
	let harness = harness(fast_policy());
	let script = PlaneScript::new(vec![
		Step::Die {
			reason: "control endpoint (accept returned None)",
		},
		Step::Stable,
	]);
	let built = script.built_counter();
	let shutdowns = script.shutdown_counter();
	let factory = PlaneFactory {
		deps: None,
		script: Some(script),
	};
	let (cmd_tx, mut cmd_rx) = mpsc::channel(8);

	let mut supervisor = NetSupervisor::new(harness.ctx.clone(), factory, None);
	let supervisor = supervisor.run(&mut cmd_rx);
	let driver = async {
		// 首启（第 1 个平面）立刻死 → 退避 → 第 2 个平面稳定 → 这里发关闭。
		wait_until(|| built.load(Ordering::Acquire) >= 2).await;
		assert_eq!(
			shutdowns.load(Ordering::Acquire),
			1,
			"重建前必须先把死掉的旧平面关掉（旧会话/端点要收干净）"
		);
		cmd_tx
			.send(NetCmd::Shutdown)
			.await
			.expect("supervisor must still be alive");
	};
	let (outcome, ()) =
		tokio::time::timeout(TEST_TIMEOUT, async { tokio::join!(supervisor, driver) })
			.await
			.expect("监督器不得死等");
	assert_eq!(outcome, SupervisorOutcome::Shutdown);

	// 事件顺序：先降级（CORE_PHASE），再逐次 NET_RECOVERING，恢复后 CORE_PHASE{RUNNING}。
	let events = drain_events(&harness.queue);
	assert_eq!(
		types(&events),
		vec!["CORE_PHASE", "NET_RECOVERING", "CORE_PHASE"],
		"事件必须按“降级 → 重建中 → 恢复”的顺序发出：{events:#?}"
	);
	assert_eq!(
		phase_steps(&events),
		vec!["DEGRADED:net.restarting", "RUNNING:net.recovered"],
		"CORE_PHASE 必须真的在 running → degraded → running 之间转换"
	);
	assert_eq!(
		events[1]["payload"]["attempt"], 1,
		"NET_RECOVERING.attempt 从 1 开始"
	);
	assert_eq!(
		events[1]["payload"]["reason"], "control endpoint (accept returned None)",
		"重建原因必须可读（来自端点死亡详情）"
	);

	// 退避序列：第一次重建前用 initial（1ms，jitter=0 时精确）。
	assert_eq!(
		*harness.ctx.waited_backoffs.lock().unwrap(),
		vec![Duration::from_millis(1)],
		"第一次重建必须按策略的初始退避等待"
	);
	assert_eq!(harness.ctx.status.attempts(), 1);
	assert_eq!(
		harness.ctx.status.last_reason().as_deref(),
		Some("control endpoint (accept returned None)")
	);
	assert_eq!(
		harness.lifecycle.phase(),
		Phase::Running,
		"重建成功后阶段必须回到 Running"
	);
}

// ---------------------------------------------------------------------------
// 2b. 首启失败同样走自愈（可重入工厂 + 同一条退避路径）
// ---------------------------------------------------------------------------

/// 首启的 Transport/mDNS 建不起来也必须**重试**（自愈不只覆盖“起来后又死”）：
/// 这一条钉住“`try_init` 与重建循环共用同一份工厂/同一条路径”。
#[tokio::test]
async fn initial_init_failure_is_retried_with_backoff() {
	let harness = harness(fast_policy());
	let script = PlaneScript::new(vec![
		Step::InitFail {
			reason: "transport init failed: address already in use",
		},
		Step::Stable,
	]);
	let built = script.built_counter();
	let factory = PlaneFactory {
		deps: None,
		script: Some(script),
	};
	let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
	let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
	let mut supervisor = NetSupervisor::new(harness.ctx.clone(), factory, Some(ready_tx));
	let supervisor = supervisor.run(&mut cmd_rx);
	let driver = async {
		// 首启失败必须**先**如实回报就绪失败（`try_init` 据此进 Degraded），再重试。
		assert_eq!(
			crate::planes::net::host::NetReady::from_receiver(ready_rx)
				.wait(Duration::from_secs(2))
				.expect_err("首启失败必须回报就绪错误"),
			"transport init failed: address already in use"
		);
		wait_until(|| built.load(Ordering::Acquire) >= 2).await;
		cmd_tx.send(NetCmd::Shutdown).await.expect("must respond");
	};
	let (outcome, ()) =
		tokio::time::timeout(TEST_TIMEOUT, async { tokio::join!(supervisor, driver) })
			.await
			.expect("监督器不得死等");
	assert_eq!(outcome, SupervisorOutcome::Shutdown);

	let events = drain_events(&harness.queue);
	assert_eq!(
		types(&events),
		vec!["CORE_PHASE", "NET_RECOVERING", "CORE_PHASE"],
		"首启失败也必须“降级可见 + 重试可见 + 恢复可见”: {events:#?}"
	);
	assert_eq!(events[1]["payload"]["attempt"], 1);
	assert_eq!(
		*harness.ctx.waited_backoffs.lock().unwrap(),
		vec![Duration::from_millis(1)],
		"首启失败后的重试同样按初始退避等待"
	);
}
