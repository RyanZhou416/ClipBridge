// cb_core/src/api/init.rs
//
// H3：`Core::try_init` 的**回滚登记表**（初始化失败时逆序收敛已建立的执行体）。
//
// 为什么单独一个文件：登记表 + 四个回滚动作构造器 ≈ 120 行，放进
// `api/core/lifecycle.rs` 会超出 §4.3.4 的 600 行文件预算（G9 是纯硬预算）。
// 语义上它们与 `Core::try_init` 同属“初始化生命周期”，但与具体初始化顺序解耦。
//
// 设计约束（与六阶段关闭共用一套引擎，不新增框架）：
// - 动作类型直接复用 [`crate::runtime::shutdown::ShutdownAction`]；
// - 逆序执行直接复用 [`crate::runtime::shutdown::run_rollback`]（独立线程 +
//   逐动作 deadline，超时即放弃并记录，绝不死等）；
// - 每个动作都对应关闭阶段里已有的收口入口（log writer / event pump / CAS
//   durability worker / store host），**不改变**六阶段关闭的顺序与语义。

use crate::api::error::InitError;
use crate::api::sink::EventSink;
use crate::cas::Cas;
use crate::planes::event::EventPump;
use crate::planes::log::LogExecutor;
use crate::planes::store::StoreHost;
use crate::runtime::budget;
use crate::runtime::shutdown::{self, PhaseOutcome, PhaseStatus, ShutdownAction};

/// 回滚登记表：每成功建立起一个执行体就 push 一个撤销动作；失败时按**逆序**
/// 交给 [`crate::runtime::shutdown::run_rollback`]。
///
/// 成功路径直接 `drop` 它：动作闭包只持**可克隆**句柄（`LogExecutor` /
/// `EventPump` / `Cas`）或一个空交接槽（`CoreRuntime`），未执行时丢弃没有副作用。
pub(crate) struct InitRollback {
	actions: Vec<ShutdownAction>,
}

impl InitRollback {
	pub(crate) fn new() -> Self {
		Self {
			actions: Vec::new(),
		}
	}

	/// 登记一个回滚动作（登记顺序 = 建立顺序；执行时逆序）。
	pub(crate) fn push(&mut self, action: ShutdownAction) {
		self.actions.push(action);
	}

	/// 逆序执行已登记的回滚动作，并把「执行了哪些动作 / 哪些失败超时」附到错误上。
	///
	/// 回滚本身绝不吞掉原始错误：即使某个动作失败或超时，仍返回原 [`InitError`]
	/// （细节进 [`InitError::rollback`]），调用方永远能拿到“哪一步失败”。
	pub(crate) fn fail(mut self, mut error: InitError) -> InitError {
		let outcomes = shutdown::run_rollback(std::mem::take(&mut self.actions));
		error.set_rollback(summarize_rollback(&outcomes));
		error
	}
}

/// 把回滚结果压成稳定字符串列表（成功只留动作名；失败/超时带后缀）。
fn summarize_rollback(outcomes: &[PhaseOutcome]) -> Vec<String> {
	outcomes
		.iter()
		.map(|outcome| match outcome.status {
			PhaseStatus::Ok => outcome.phase.to_string(),
			PhaseStatus::Failed => format!("{}=FAILED", outcome.phase),
			PhaseStatus::Timeout => format!("{}=TIMEOUT", outcome.phase),
		})
		.collect()
}

/// 回滚动作：排空并 join `cb-log-writer`（与关闭阶段 5 的日志收口同一入口）。
///
/// **回滚是有界尽力**（可放弃）：动作 deadline 保持 5s，但内部 join 用回滚专用的
/// [`budget::INIT_ROLLBACK_LOG_JOIN_TIMEOUT`]（3s），**不是**日志正常关闭的
/// `LOG_SINK_JOIN_TIMEOUT`（10s）。后者大于动作 deadline：真的卡住时动作会被引擎
/// 在 5s 处放弃，而内部 join 还挂在 10s 上限上，回滚就失去上界。
pub(crate) fn log_executor_rollback(log_executor: LogExecutor) -> ShutdownAction {
	ShutdownAction::new(
		"init-rollback.log-writer",
		budget::SHUTDOWN_DRAIN_STORE_DEADLINE,
		move || {
			if log_executor.shutdown(budget::INIT_ROLLBACK_LOG_JOIN_TIMEOUT) {
				Ok(())
			} else {
				Err(format!(
					"cb-log-writer did not exit within {} ms (init rollback is bounded best-effort)",
					budget::INIT_ROLLBACK_LOG_JOIN_TIMEOUT.as_millis()
				))
			}
		},
	)
}

/// 回滚动作：关闭事件队列并 join `cb-event-pump`（与关闭阶段 6 同一入口）。
///
/// 必须先 `close()`：队列发送端由所有 `EventSink` 克隆共享，不关闭的话泵线程会
/// 一直等新事件，join 只能超时（失败路径上还有 `event_proxy` 等本地克隆未释放）。
pub(crate) fn event_pump_rollback(event_sink: EventSink, event_pump: EventPump) -> ShutdownAction {
	let join_budget =
		budget::SHUTDOWN_STOP_PUMP_DEADLINE.saturating_sub(std::time::Duration::from_millis(50));
	ShutdownAction::new(
		"init-rollback.event-pump",
		budget::SHUTDOWN_STOP_PUMP_DEADLINE,
		move || {
			event_sink.close();
			if event_pump.join(join_budget) {
				Ok(())
			} else {
				Err(format!(
					"cb-event-pump did not exit within {} ms; callbacks may still occur",
					join_budget.as_millis()
				))
			}
		},
	)
}

/// 回滚动作：停 CAS 的 durability worker（与关闭阶段 3 的停止信号同一语义；
/// 幂等，worker 尚未启动时只是置停止位）。
pub(crate) fn cas_rollback(cas: Cas) -> ShutdownAction {
	ShutdownAction::new(
		"init-rollback.cas-durability",
		budget::SHUTDOWN_QUIESCE_DEADLINE,
		move || {
			cas.stop_durability_worker();
			Ok(())
		},
	)
}

/// 回滚动作：有界停机 `cb-store` 执行体（投递 Shutdown + join 线程）。
///
/// 写连接由该线程独占，必须 join 掉：否则下一次 init 打开的 `core.db` 会与
/// 残留连接/WAL 竞争（Windows 上还可能因文件句柄未释放而直接失败）。
pub(crate) fn store_host_rollback(store_host: StoreHost) -> ShutdownAction {
	ShutdownAction::new(
		"init-rollback.store-host",
		budget::SHUTDOWN_DRAIN_STORE_DEADLINE,
		move || {
			store_host.shutdown();
			Ok(())
		},
	)
}
