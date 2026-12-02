// cb_core/src/runtime/lifecycle.rs
//
// Core 生命周期的 5 态 FSM + 并发初始化原语。
//
// ```
// New ──init()──► Running ⇄ Degraded
//                   │
//                   └──shutdown()──► ShuttingDown ──► Stopped
// ```
//
// 设计约束：
// - 状态机是**唯一**权威（`AtomicU8` + 合法迁移检查）；`is_shutdown` 之类的
//   布尔只作为热路径快照，不作为状态来源；
// - 迁移非法时 `transition()` 返回 `TransitionError`（生产路径用 debug_assert
//   暴露 bug，测试断言错误值）；
// - `Degraded` 是一等状态且带原因（§4.4.8：网络/CAS 启动后失败只降级不崩），
//   `get_status().health.degraded_reason` 直接读它；
// - 启动进度通过 [`PhaseEmitter`] 抽象发出（api 层把它实现为
//   `CoreEvent::CorePhase`），runtime 不依赖 `api::events`，避免 L3 内部环；
// - 并发初始化用 [`join2`] / [`join3`]（`std::thread::scope`）：三组各自
//   `FnOnce`，依赖通过 channel 交接（见 `api/core/lifecycle.rs::Core::try_init`）。
//
// 生命周期由 `Core::try_init` 创建、`Core::shutdown` 推进；每个 Core 实例一份
// （`Arc<Lifecycle>`，事件泵/查询/health 共享读）。

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

/// 5 态 FSM 的紧凑编码（0..=4）。
const PHASE_NEW: u8 = 0;
const PHASE_RUNNING: u8 = 1;
const PHASE_DEGRADED: u8 = 2;
const PHASE_SHUTTING_DOWN: u8 = 3;
const PHASE_STOPPED: u8 = 4;

/// Core 生命周期阶段（§4.4.8 的 5 态；不含文档里 init 失败才出现的 `Failed`，
/// 路径/DB 失败在 Rust 侧仍是 panic/错误 envelope，不进入 FSM）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Phase {
	/// 已创建、`init()` 尚未完成（事件里映射为 `INITIALIZING`）。
	New,
	/// 全部执行体就绪。
	Running,
	/// 网络/CAS 等非致命失败后仍可服务（一等状态）。
	Degraded,
	/// 六阶段关闭进行中（§4.4.9）。
	ShuttingDown,
	/// 关闭完成（阶段 6 之后，回调永久静默）。
	Stopped,
}

impl Phase {
	#[must_use]
	pub(crate) fn as_str(self) -> &'static str {
		match self {
			Self::New => "NEW",
			Self::Running => "RUNNING",
			Self::Degraded => "DEGRADED",
			Self::ShuttingDown => "SHUTTING_DOWN",
			Self::Stopped => "STOPPED",
		}
	}

	#[must_use]
	pub(crate) fn from_u8(value: u8) -> Self {
		match value {
			PHASE_RUNNING => Self::Running,
			PHASE_DEGRADED => Self::Degraded,
			PHASE_SHUTTING_DOWN => Self::ShuttingDown,
			PHASE_STOPPED => Self::Stopped,
			_ => Self::New,
		}
	}

	const fn as_u8(self) -> u8 {
		match self {
			Self::New => PHASE_NEW,
			Self::Running => PHASE_RUNNING,
			Self::Degraded => PHASE_DEGRADED,
			Self::ShuttingDown => PHASE_SHUTTING_DOWN,
			Self::Stopped => PHASE_STOPPED,
		}
	}

	/// 是否已进入关闭流程（`ShuttingDown` / `Stopped`）：入口据此拒绝新活。
	#[must_use]
	pub(crate) fn is_stopping(self) -> bool {
		matches!(self, Self::ShuttingDown | Self::Stopped)
	}
}

impl std::fmt::Display for Phase {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(self.as_str())
	}
}

/// 非法迁移（`from → to`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TransitionError {
	pub from: Phase,
	pub to: Phase,
}

impl std::fmt::Display for TransitionError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(
			f,
			"illegal lifecycle transition: {} -> {}",
			self.from, self.to
		)
	}
}

impl std::error::Error for TransitionError {}

/// §4.4.8 的合法迁移表（`Running ⇄ Degraded`；两条关闭边；无反向边）。
#[must_use]
pub(crate) fn is_legal_transition(from: Phase, to: Phase) -> bool {
	matches!(
		(from, to),
		(
			Phase::New,
			Phase::Running | Phase::Degraded | Phase::ShuttingDown
		) | (Phase::Running, Phase::Degraded | Phase::ShuttingDown)
			| (Phase::Degraded, Phase::Running | Phase::ShuttingDown)
			| (Phase::ShuttingDown, Phase::Stopped)
	)
}

/// 生命周期权威（`Clone` 共享同一份状态）。
#[derive(Debug, Clone, Default)]
pub(crate) struct Lifecycle {
	state: Arc<AtomicU8>,
	/// `Degraded` 的原因（最近一次；恢复 Running 时清空）。
	degraded_reason: Arc<Mutex<Option<String>>>,
}

impl Lifecycle {
	#[must_use]
	pub(crate) fn new() -> Self {
		Self::default()
	}

	#[must_use]
	pub(crate) fn phase(&self) -> Phase {
		Phase::from_u8(self.state.load(Ordering::Acquire))
	}

	#[must_use]
	pub(crate) fn degraded_reason(&self) -> Option<String> {
		self.degraded_reason
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
			.clone()
	}

	/// 迁移到 `next`；非法迁移在 debug 构建里立即暴露，返回错误值。
	pub(crate) fn transition(&self, next: Phase) -> Result<(), TransitionError> {
		let current = self.phase();
		if !is_legal_transition(current, next) {
			// 生产 debug 构建里立即暴露 bug；但单测要断言**错误值**而不是 panic
			// （见本文件 `illegal_transitions_are_rejected`），所以测试构建不 panic。
			if !cfg!(test) {
				debug_assert!(false, "illegal lifecycle transition: {current} -> {next}");
			}
			return Err(TransitionError {
				from: current,
				to: next,
			});
		}
		self.state.store(next.as_u8(), Ordering::Release);
		if !matches!(next, Phase::Degraded) {
			*self
				.degraded_reason
				.lock()
				.unwrap_or_else(std::sync::PoisonError::into_inner) = None;
		}
		Ok(())
	}

	/// 进入 `Degraded` 并记录原因（已 `Degraded` 时更新原因，不报错）。
	pub(crate) fn degrade(&self, reason: impl Into<String>) {
		*self
			.degraded_reason
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reason.into());
		let current = self.phase();
		if current != Phase::Degraded {
			let _ = self.transition(Phase::Degraded);
		}
	}

	/// 关闭阶段 1（Seal）：翻 `ShuttingDown`。
	pub(crate) fn begin_shutdown(&self) -> Result<(), TransitionError> {
		let current = self.phase();
		if current == Phase::ShuttingDown {
			return Ok(());
		}
		self.transition(Phase::ShuttingDown)
	}

	/// 关闭阶段 6 之后：翻 `Stopped`（幂等）。
	pub(crate) fn mark_stopped(&self) {
		if self.phase() != Phase::Stopped {
			let _ = self.transition(Phase::Stopped);
		}
	}
}

/// 启动/关闭进度回调：`(phase, step)`。
///
/// api 层把它实现为 `CoreEvent::CorePhase { phase: … , step }`；runtime 只
/// 负责在正确时机调用，不知道事件信封长什么样。
pub(crate) type PhaseEmitter = Arc<dyn Fn(Phase, Option<&str>) + Send + Sync>;

/// 启动进度记录器：`step("store.open")` 即发一条 `CORE_PHASE{Initializing, step}`。
pub(crate) struct Progress<'a> {
	pub(crate) lifecycle: &'a Lifecycle,
	pub(crate) emit: &'a PhaseEmitter,
}

impl Progress<'_> {
	/// 记录一步启动进度（phase 取当前 FSM 值，`init` 期间恒为 `New`）。
	pub(crate) fn step(&self, step: &'static str) {
		(self.emit)(self.lifecycle.phase(), Some(step));
	}
}

// ---------------------------------------------------------------------------
// 并发初始化原语（§4.4.8：三组并发 join）
// ---------------------------------------------------------------------------

/// 并发执行三组初始化并 join（§4.4.8 的 store ∥ cas ∥ net 三组）。
///
/// 依赖关系由调用方用 channel 交接（见 `api/core/lifecycle.rs::Core::try_init`）；
/// 本函数只保证三组各自在独立线程里**同时**起跑并一起 join。
pub(crate) fn join3<A, B, C, FA, FB, FC>(a: FA, b: FB, c: FC) -> (A, B, C)
where
	A: Send,
	B: Send,
	C: Send,
	FA: FnOnce() -> A + Send,
	FB: FnOnce() -> B + Send,
	FC: FnOnce() -> C + Send,
{
	std::thread::scope(|scope| {
		let ha = scope.spawn(a);
		let hb = scope.spawn(b);
		let hc = scope.spawn(c);
		(
			ha.join().expect("init group panicked"),
			hb.join().expect("init group panicked"),
			hc.join().expect("init group panicked"),
		)
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn fsm_starts_new_and_follows_documented_paths() {
		let lc = Lifecycle::new();
		assert_eq!(lc.phase(), Phase::New);
		lc.transition(Phase::Running).unwrap();
		assert_eq!(lc.phase(), Phase::Running);
		lc.degrade("net bind failed");
		assert_eq!(lc.phase(), Phase::Degraded);
		assert_eq!(lc.degraded_reason().as_deref(), Some("net bind failed"));
		lc.transition(Phase::Running).unwrap();
		assert!(
			lc.degraded_reason().is_none(),
			"恢复 Running 必须清空降级原因"
		);
		lc.begin_shutdown().unwrap();
		assert!(lc.phase().is_stopping());
		lc.mark_stopped();
		assert_eq!(lc.phase(), Phase::Stopped);
	}

	#[test]
	fn illegal_transitions_are_rejected() {
		let lc = Lifecycle::new();
		assert!(
			lc.transition(Phase::Stopped).is_err(),
			"New -> Stopped 非法"
		);
		lc.transition(Phase::Running).unwrap();
		assert!(lc.transition(Phase::New).is_err(), "Running 不得回 New");
		lc.begin_shutdown().unwrap();
		assert!(
			lc.transition(Phase::Running).is_err(),
			"ShuttingDown 不得回 Running"
		);
	}

	#[test]
	fn shutdown_and_stopped_are_idempotent() {
		let lc = Lifecycle::new();
		let _ = lc.begin_shutdown();
		assert!(lc.begin_shutdown().is_ok());
		lc.mark_stopped();
		lc.mark_stopped();
		assert_eq!(lc.phase(), Phase::Stopped);
	}

	#[test]
	fn new_can_go_straight_to_shutdown() {
		let lc = Lifecycle::new();
		assert!(lc.begin_shutdown().is_ok());
		assert_eq!(lc.phase(), Phase::ShuttingDown);
	}

	#[test]
	fn degraded_before_running_is_allowed() {
		let lc = Lifecycle::new();
		lc.degrade("cas reconcile failed");
		assert_eq!(lc.phase(), Phase::Degraded);
	}

	#[test]
	fn join3_returns_all_group_results() {
		let (a, b, c) = join3(|| 1usize, || 2usize, || 3usize);
		assert_eq!((a, b, c), (1, 2, 3));
	}

	#[test]
	fn progress_emits_current_phase_and_step() {
		use std::sync::Mutex as StdMutex;
		type Seen = Arc<StdMutex<Vec<(Phase, Option<String>)>>>;
		let lc = Lifecycle::new();
		let seen: Seen = Arc::new(StdMutex::new(Vec::new()));
		let sink = Arc::clone(&seen);
		let emit: PhaseEmitter = Arc::new(move |phase, step| {
			sink.lock().unwrap().push((phase, step.map(str::to_owned)));
		});
		let progress = Progress {
			lifecycle: &lc,
			emit: &emit,
		};
		progress.step("store.open");
		let log = seen.lock().unwrap();
		assert_eq!(log.len(), 1);
		assert_eq!(log[0].0, Phase::New);
		assert_eq!(log[0].1.as_deref(), Some("store.open"));
	}
}
