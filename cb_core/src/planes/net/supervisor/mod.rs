// cb_core/src/planes/net/supervisor/mod.rs
//
// 网络平面监督器（F1 / §4.4.8）：端点死亡后**自动重建 Transport 并恢复**，不再需要
// 重启整个应用。
//
// # 为什么需要它
//
// quinn 的端点**无法复活**：`EndpointDriver` 丢失后 `endpoint.accept()` 会立刻永远
// 返回 `None`（见 `transport::engine::EndpointLiveness`），因此“端点死亡 → 恢复”
// 的唯一出路是**重建整个 Transport**（socket / 证书握手 / mDNS 注册 / 会话全部重来）。
// 在引入本模块之前，`NetManager` 只在 `Core::try_init` 里 spawn 一次：端点一死，
// 网络执行体 fail-fast 退出、命令 channel 关闭、`health.executors["net"]` 变
// `CLOSED`，用户只能重启应用。
//
// # 结构
//
// - **一个线程、一个运行时**（`cb-net-manager`）：监督器线程只建一次 tokio 运行时，
//   每次重建都在同一个运行时里重新建**平面**（[`plane::spawn_net_plane`]：Transport
//   + mDNS + accept loop + `NetManager`）。重建不重启 Core，因此 `instance_id`、
//   事件 `seq`、store/cas、`trusted_peers`/`peer_rules`（DB）与 rustls 客户端配置
//   的会话恢复缓存全部原样保留（见 [`plane::PlaneDeps`] 的注释）。
// - **命令面跨重建稳定**：[`NetHandle`] 在一次 Core 生命周期里只有一份。重建换的是
//   平面，不是句柄——所以 `Inner::net` 不需要在热路径上加锁/换 sender，
//   `is_closed()` 的语义也从“NetManager 死了”变成“监督器退出了（网络再也不会回来）”。
// - **有界重试**：指数退避 1s → 60s（×2，±20% 抖动），连续失败 10 次即**放弃**
//   （发 `NET_UNRECOVERABLE` 并保持 `Degraded`），绝不允许无限重试或忙等。
// - **可见**：每次重建前发 `NET_RECOVERING{attempt, reason}`；阶段真的变化时补
//   `CORE_PHASE{Degraded}`（首次降级）/ `CORE_PHASE{Running}`（恢复）；放弃时发
//   `NET_UNRECOVERABLE{attempts, reason}`；`get_status().health.net` 暴露
//   `restart_attempts` / `last_restart_reason` / `unrecoverable` / `alive`。
// - **与关闭的交互**：阶段 1（Seal）一翻 `ShuttingDown`，监督器在
//   `NET_RESTART_SHUTDOWN_POLL` 量级内退出、**不再起新平面**；线程句柄挂在
//   [`NetHandle`] 上，阶段 4（DrainNet）在阶段预算内 join（见
//   `runtime::shutdown::drain_net_and_core_tasks`）。

use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::host::NetReady;
use super::run::NetRunExit;
use super::NetCmd;

use crate::api::events::{CoreEvent, CorePhase};
use crate::api::sink::EventSink;
use crate::logs::LogSink;
use crate::runtime::{budget, Lifecycle};

mod backoff;
mod handle;
mod plane;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_core;

use backoff::jitter_sample;
pub(crate) use backoff::NetRestartPolicy;
pub use handle::NetHandle;
pub(crate) use handle::NetSupervisorStatus;
pub(crate) use plane::PlaneDeps;

/// 监督器主循环的**运行期依赖**（不含平面私有的 store/cas：单测可以只造这一份）。
#[derive(Clone)]
pub(super) struct SupervisorContext {
	pub(super) policy: NetRestartPolicy,
	/// 类型化事件出口（`CORE_PHASE` / `NET_RECOVERING` / `NET_UNRECOVERABLE`）。
	pub(super) events: EventSink,
	pub(super) lifecycle: Arc<Lifecycle>,
	pub(super) status: Arc<NetSupervisorStatus>,
	/// 日志出口：生产恒为 `Some`；crate 内单测用 `None`（只打 stderr），
	/// 免得为了几条重建日志在单测里起一个 `cb-log-writer` 线程。
	pub(super) log_sink: Option<LogSink>,
	/// crate 内单测探针：每次退避实际使用的时长（断言“退避序列符合预期”）。
	#[cfg(test)]
	pub(super) waited_backoffs: Arc<Mutex<Vec<Duration>>>,
}

impl SupervisorContext {
	fn is_stopping(&self) -> bool {
		self.lifecycle.phase().is_stopping()
	}

	/// 降级可见：记录原因；**只有阶段真的变化**时才补一条 `CORE_PHASE{Degraded}`。
	///
	/// 每次重建都发一条阶段事件会把事件流刷成噪声（外壳只需要知道“进了降级”）。
	fn mark_degraded(&self, reason: &str) {
		let text = format!("network transport unusable: {reason}");
		if self.lifecycle.try_degrade(text) {
			self.emit_phase(CorePhase::Degraded, "net.restarting");
		}
		self.warn(
			&format!("network degraded: {reason}; rebuilding transport with backoff"),
			&format!("网络降级：{reason}；将按退避重建传输层"),
		);
	}

	/// 恢复可见：`Degraded → Running` 真的迁移时发 `CORE_PHASE{Running}`。
	fn mark_recovered(&self, attempt: u32) {
		if self.lifecycle.try_recover() {
			self.emit_phase(CorePhase::Running, "net.recovered");
			self.info(
				&format!(
					"network recovered after {attempt} restart attempt(s); phase is RUNNING again"
				),
				&format!("网络已恢复（第 {attempt} 次重建尝试成功）；阶段已回到 RUNNING"),
			);
		}
	}

	fn emit_phase(&self, phase: CorePhase, step: &str) {
		self.events.emit(CoreEvent::CorePhase {
			phase,
			step: Some(step.to_string()),
		});
	}

	fn info(&self, message_en: &str, message_zh_cn: &str) {
		if let Some(log_sink) = &self.log_sink {
			log_sink.log_info("Network", message_en, Some(message_zh_cn));
		}
		eprintln!("[NetSupervisor] {message_en}");
	}

	fn warn(&self, message_en: &str, message_zh_cn: &str) {
		if let Some(log_sink) = &self.log_sink {
			log_sink.log_warn("Network", message_en, Some(message_zh_cn));
		}
		eprintln!("[NetSupervisor] {message_en}");
	}

	fn error(&self, message_en: &str, message_zh_cn: &str) {
		if let Some(log_sink) = &self.log_sink {
			log_sink.log_error("Network", message_en, Some(message_zh_cn), None);
		}
		eprintln!("[NetSupervisor] {message_en}");
	}
}

/// 一个可运行的网络平面（一次 Transport 生命周期）。
enum Plane {
	/// 生产实现：真正的 `NetManager`（Transport + mDNS + 会话）。
	Real(Box<super::NetManager>),
	/// crate 内单测注入的假平面（“会死的假 Transport”）：见 `tests::PlaneScript`。
	#[cfg(test)]
	Fake(Box<tests::FakePlane>),
}

impl Plane {
	/// 平面主循环：直到收到 `NetCmd::Shutdown`（正常关闭）或端点不可用（需要重建）。
	async fn run(&mut self, cmd_rx: &mut mpsc::Receiver<NetCmd>) -> NetRunExit {
		match self {
			Self::Real(manager) => manager.run(cmd_rx).await,
			#[cfg(test)]
			Self::Fake(fake) => fake.run(cmd_rx).await,
		}
	}

	/// 关闭平面（调用方施加 `budget::SHUTDOWN_DRAIN_NET_WAIT` 的预算）。
	async fn shutdown(&mut self) {
		match self {
			Self::Real(manager) => manager.shutdown().await,
			#[cfg(test)]
			Self::Fake(fake) => fake.shutdown().await,
		}
	}
}

/// 平面构建入口（**可重入**）。
///
/// 生产路径持有 [`PlaneDeps`] 并调用 [`plane::spawn_net_plane`]；crate 内单测用
/// 脚本化假平面劫持它（`tests::PlaneScript`），从而在**不绑任何真实端口**的前提下
/// 验证重建 / 退避 / 放弃 / 关闭交互。测试之外没有任何分支。
pub(super) struct PlaneFactory {
	/// 生产依赖（真气平面）；crate 内单测可以留空（此时由脚本提供假平面）。
	deps: Option<PlaneDeps>,
	#[cfg(test)]
	script: Option<tests::PlaneScript>,
}

impl PlaneFactory {
	/// 生产工厂：真依赖 + （测试构建下可能被脚本劫持）。
	fn production(deps: PlaneDeps) -> Self {
		Self {
			deps: Some(deps),
			#[cfg(test)]
			script: tests::take_installed_script(),
		}
	}

	/// 单测注入的重建策略（真实环境读 env；脚本化测试要快且确定）。
	#[cfg(test)]
	fn policy_override(&self) -> Option<NetRestartPolicy> {
		self.script.as_ref().and_then(|script| script.policy)
	}

	fn build(&mut self, ctx: &SupervisorContext, attempt: u32) -> Result<Plane, String> {
		#[cfg(test)]
		if let Some(script) = self.script.as_mut() {
			return script
				.next(&ctx.events, attempt)
				.map(|fake| Plane::Fake(Box::new(fake)));
		}
		let _ = (ctx, attempt);
		let Some(deps) = self.deps.as_ref() else {
			// 只可能出现在“单测既没装脚本、也没给真依赖”的错误用法里：明确报错，
			// 让监督器按一次失败走退避（而不是 panic 掉整个线程）。
			return Err("plane deps missing: no scripted plane and no real plane deps".to_string());
		};
		plane::spawn_net_plane(deps).map(|manager| Plane::Real(Box::new(manager)))
	}
}

/// 网络平面监督器（F1）。
///
/// 形态是 **专用 OS 线程 + 一次 [`Self::run`]**：每个 Core 恰好一个，线程与 tokio
/// 运行时在 [`spawn_net_supervisor`] 里建；平面（Transport + mDNS + 会话）按需
/// 重建，命令面 [`NetHandle`] 跨重建稳定。
///
/// 为什么不登记到 `CoreTasks`：`CoreTasks` 是 **tokio 任务**归属表（`TaskTracker`），
/// 登记不了 OS 线程，也无法 join。监督器的归属因此用 [`NetHandle`] 持有的线程句柄
/// 表达——阶段 4（`DrainNet`）有界等待“线程已退出 + 命令面已关闭”并零预算 join，
/// 超时同样指名写进关闭报告（见 `runtime::shutdown::drain_net_and_core_tasks`）。
pub(super) struct NetSupervisor {
	/// 运行期依赖（策略 / 事件 / 生命周期 / 共享状态 / 日志）。
	ctx: SupervisorContext,
	/// 平面工厂（可重入；crate 内单测可被脚本劫持）。
	factory: PlaneFactory,
	/// 首启就绪信号（只发一次，之后置 `None`）。
	ready_tx: Option<std::sync::mpsc::Sender<Result<(), String>>>,
}

/// 监督器退出原因（供日志与单测断言；不影响对外契约）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SupervisorOutcome {
	/// 正常关闭（收到 `NetCmd::Shutdown` / 关闭已开始）：不再起新平面。
	Shutdown,
	/// 连续重建失败达上限：放弃自动重建，命令面继续以“网络不可用”应答直到关闭。
	Unrecoverable,
}

impl NetSupervisor {
	/// 组装监督器：运行期依赖 + 平面工厂 + 首启就绪信号。
	pub(super) fn new(
		ctx: SupervisorContext,
		factory: PlaneFactory,
		ready_tx: Option<std::sync::mpsc::Sender<Result<(), String>>>,
	) -> Self {
		Self {
			ctx,
			factory,
			ready_tx,
		}
	}

	/// 监督器主循环：起平面 → 等它退出 → （端点死亡）退避后重建 → …… 直到关闭/放弃。
	///
	/// 不变量（单测逐条钉住）：
	/// 1. **首启也走同一条路径**：第一次构建失败同样计入退避，重试时发 `NET_RECOVERING`；
	/// 2. **每次重建前必有一条 `NET_RECOVERING`**（`attempt` 从 1 递增），恢复后补
	///    `CORE_PHASE{Running}`；
	/// 3. **指数退避**：`initial × 2^(n-1)` 夹到 `max`，±抖动；平面稳定运行
	///    ≥ `reset_after` 才把退避与失败计数归零；
	/// 4. **有界**：连续失败 ≥ `max_consecutive_failures` → `NET_UNRECOVERABLE` 且**不再重试**；
	/// 5. **关闭优先**：退避等待期间轮询 `shutting_down`，一旦关闭就开始就直接退出，
	///    **绝不**再起新平面。
	pub(super) async fn run(&mut self, cmd_rx: &mut mpsc::Receiver<NetCmd>) -> SupervisorOutcome {
		let ctx = &self.ctx;
		let factory = &mut self.factory;
		let ready_tx = &mut self.ready_tx;
		// 已发起的重建次数（0 = 首启），也是 `NET_RECOVERING.attempt`。
		let mut restarts: u32 = 0;
		// 连续失败次数（平面稳定运行 ≥ `reset_after` 后归零）。
		let mut consecutive_failures: u32 = 0;
		// 退避表的档位（1 = `initial`，每次失败 +1，稳定运行后归零）。
		let mut delay_step: u32 = 0;
		let mut last_reason = String::from("transport endpoint unusable");

		loop {
			if ctx.is_stopping() {
				return SupervisorOutcome::Shutdown;
			}
			let is_restart = restarts > 0 || consecutive_failures > 0;
			if is_restart {
				restarts = restarts.saturating_add(1);
				ctx.status.note_attempt(restarts, &last_reason);
				ctx.events.emit(CoreEvent::NetRecovering {
					attempt: restarts,
					reason: last_reason.clone(),
				});
				ctx.info(
					&format!(
						"rebuilding network transport: attempt={restarts}, reason={last_reason}"
					),
					&format!("正在重建传输层：第 {restarts} 次尝试，原因={last_reason}"),
				);
			}

			match factory.build(ctx, restarts) {
				Ok(mut plane) => {
					let ready_at = Instant::now();
					if let Some(tx) = ready_tx.take() {
						let _ = tx.send(Ok(()));
					}
					if is_restart {
						ctx.mark_recovered(restarts);
					}
					if ctx.is_stopping() {
						// 建平面期间关闭已开始：立刻收掉这个刚建好的平面，绝不让它跑主循环。
						close_plane(ctx, &mut plane).await;
						return SupervisorOutcome::Shutdown;
					}
					let exit = plane.run(cmd_rx).await;
					let uptime = ready_at.elapsed();
					match exit {
						// `run` 在正常关闭路径里已经关过 discovery/会话/端点。
						NetRunExit::Shutdown => return SupervisorOutcome::Shutdown,
						NetRunExit::TransportUnusable { detail } => {
							// 有界关闭旧平面（复用关闭阶段 4 的网络预算）：旧会话必须收掉，
							// 它们的 `PEER_OFFLINE` 才是“在线状态被清”的真实来源；但绝不允许
							// 拖住重建。
							close_plane(ctx, &mut plane).await;
							last_reason = detail;
						}
					}
					if uptime >= ctx.policy.reset_after {
						consecutive_failures = 0;
						delay_step = 0;
						ctx.info(
							&format!(
								"network plane ran for {uptime:?} (>= {:?}); restart backoff reset to initial",
								ctx.policy.reset_after
							),
							&format!(
								"网络平面已连续运行 {uptime:?}（≥ {:?}）：重建退避已重置为初始值",
								ctx.policy.reset_after
							),
						);
					}
				}
				Err(reason) => {
					if let Some(tx) = ready_tx.take() {
						let _ = tx.send(Err(reason.clone()));
					}
					last_reason = reason;
				}
			}

			// ---- 到这里说明本轮失败（端点死亡 或 初始化失败）----
			ctx.mark_degraded(&last_reason);
			consecutive_failures = consecutive_failures.saturating_add(1);
			if consecutive_failures >= ctx.policy.max_consecutive_failures {
				ctx.status.mark_unrecoverable(&last_reason);
				ctx.events.emit(CoreEvent::NetUnrecoverable {
					attempts: consecutive_failures,
					reason: last_reason.clone(),
				});
				ctx.error(
					&format!(
						"network self-heal gave up after {consecutive_failures} consecutive failures \
						 (reason: {last_reason}); staying DEGRADED, no further rebuild attempts"
					),
					&format!(
						"网络自愈在连续失败 {consecutive_failures} 次后放弃（原因: {last_reason}）；\
						 保持 DEGRADED，不再重试"
					),
				);
				drain_when_unrecoverable(ctx, cmd_rx).await;
				return SupervisorOutcome::Unrecoverable;
			}

			delay_step = delay_step.saturating_add(1);
			let delay = ctx
				.policy
				.backoff_delay(delay_step, jitter_sample(delay_step));
			#[cfg(test)]
			ctx.waited_backoffs
				.lock()
				.unwrap_or_else(std::sync::PoisonError::into_inner)
				.push(delay);
			if !sleep_backoff(ctx, delay).await {
				// 退避期间关闭已开始：直接退出，不再起新平面。
				return SupervisorOutcome::Shutdown;
			}
		}
	}
}

/// 有界关闭一个平面：超时只记 warn 并继续（绝不死等——旧平面关不干净也不能拖住重建）。
async fn close_plane(ctx: &SupervisorContext, plane: &mut Plane) {
	let budget = budget::SHUTDOWN_DRAIN_NET_WAIT;
	if tokio::time::timeout(budget, plane.shutdown())
		.await
		.is_err()
	{
		ctx.warn(
			&format!(
				"network plane teardown exceeded {} ms; continuing (old sessions may still be closing)",
				budget.as_millis()
			),
			&format!(
				"旧网络平面关闭超过 {} ms，已继续（旧会话可能仍在收尾）",
				budget.as_millis()
			),
		);
	}
}

/// 退避等待；返回 `false` 表示关闭已开始（调用方必须直接退出，不得再起新平面）。
async fn sleep_backoff(ctx: &SupervisorContext, delay: Duration) -> bool {
	let backoff = tokio::time::sleep(delay);
	tokio::pin!(backoff);
	loop {
		tokio::select! {
			() = &mut backoff => return true,
			() = tokio::time::sleep(budget::NET_RESTART_SHUTDOWN_POLL) => {
				if ctx.is_stopping() {
					return false;
				}
			}
		}
	}
}

/// 放弃重建后**保持 `Degraded`**：命令面继续存活到关闭（健康面显示 `DEGRADED` 而
/// 不是 `CLOSED`），所有需要网络的操作立刻得到“网络不可恢复”的错误，
/// **绝不再起新平面**。
///
/// 必须继续响应 `NetCmd::Shutdown`：否则阶段 4（DrainNet）会一直等到命令接收端
/// 关闭（`drain_net_and_core_tasks` 的预算耗尽），关闭报告里就会多出一条超时。
async fn drain_when_unrecoverable(ctx: &SupervisorContext, cmd_rx: &mut mpsc::Receiver<NetCmd>) {
	loop {
		tokio::select! {
			cmd = cmd_rx.recv() => match cmd {
				// 命令面被整体丢弃（Core 释放）或显式关闭：退出。
				None | Some(NetCmd::Shutdown) => return,
				Some(NetCmd::GetPeers(reply)) => {
					// 列表查询：如实返回空表（此时确实没有任何在线会话）。
					let _ = reply.send(Vec::new());
				}
				Some(NetCmd::EnsureContentCached { reply, .. }) => {
					let _ = reply.send(Err(anyhow::anyhow!(
						"network unrecoverable: transport rebuild gave up (see NET_UNRECOVERABLE)"
					)));
				}
				Some(other) => {
					ctx.warn(
						&format!(
							"dropping network command after giving up self-heal: {other:?} \
							 (networking stays DEGRADED until the app is restarted)"
						),
						&format!(
							"网络自愈已放弃：丢弃网络命令 {other:?}（网络保持 DEGRADED，重启应用后才会恢复）"
						),
					);
				}
			},
			() = tokio::time::sleep(budget::NET_RESTART_SHUTDOWN_POLL) => {
				if ctx.is_stopping() {
					return;
				}
			}
		}
	}
}

/// 启动网络监督器：建**跨重建稳定**的 [`NetHandle`] + 首启就绪信号 [`NetReady`]。
///
/// 线程名沿用 `cb-net-manager`（日志、关闭报告与文档都按这个名字定位网络执行体），
/// 但它现在的职责是“监督器”：建一次 tokio 运行时，然后反复起平面。
pub(crate) fn spawn_net_supervisor(
	deps: PlaneDeps,
	policy: NetRestartPolicy,
	events: EventSink,
	lifecycle: Arc<Lifecycle>,
) -> anyhow::Result<(NetHandle, NetReady)> {
	let (cmd_tx, mut cmd_rx) = mpsc::channel(32);
	let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
	let status = Arc::new(NetSupervisorStatus::default());
	let mut deps = deps;
	let log_sink = deps.log_sink.clone();
	deps.status = Arc::clone(&status);
	// 平面工厂在**这里**构造：脚本是进程级静态，必须在监督器线程启动前取走一次。
	let factory = PlaneFactory::production(deps);
	// 脚本化测试可以注入更短的重建策略（真实环境只从 env 读）。
	#[cfg(test)]
	let policy = factory.policy_override().unwrap_or(policy);
	let ctx = SupervisorContext {
		policy,
		events,
		lifecycle,
		status: Arc::clone(&status),
		log_sink: Some(log_sink),
		#[cfg(test)]
		waited_backoffs: Arc::new(Mutex::new(Vec::new())),
	};

	let thread = std::thread::Builder::new()
		.name("cb-net-manager".to_string())
		.spawn(move || {
			// 一个专用运行时，只服务网络平面（历史原因见 `worker_threads_from_env`：
			// 多线程是必需的，单线程运行时会把所有会话挤在一个 OS 线程上）。
			let runtime = match tokio::runtime::Builder::new_multi_thread()
				.worker_threads(super::limits::worker_threads_from_env())
				.enable_all()
				.build()
			{
				Ok(runtime) => runtime,
				Err(error) => {
					ctx.error(
						&format!("failed to build the net runtime: {error}; networking disabled"),
						&format!("网络运行时创建失败: {error}；网络已不可用"),
					);
					// 丢掉 `ready_tx` → `NetReady::wait` 立刻得到可行的失败原因。
					return;
				}
			};
			let outcome = crate::runtime::drive_main_loop(&runtime, async move {
				NetSupervisor::new(ctx, factory, Some(ready_tx))
					.run(&mut cmd_rx)
					.await
			});
			eprintln!("[NetSupervisor] supervisor thread exiting: {outcome:?}");
			// `runtime` 在这里 drop：非 async 线程上的阻塞收尾（取消残留任务、关 socket）。
		})?;

	Ok((
		NetHandle::new(cmd_tx, status, Some(thread)),
		NetReady::from_receiver(ready_rx),
	))
}
