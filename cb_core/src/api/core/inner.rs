// cb_core/src/api/core/inner.rs
//
// 从 `api/mod.rs` 原样搬来（纯移动，零行为变更）：`Inner` 字段定义、
// 六阶段关闭编排（§4.4.9）与 `Drop`（释放 durability worker / 事件泵 / store 宿主）。
//
// H5（god object 收敛）：字段一律**私有**——本模块之外只能走 `impl Inner` 的
// “能力访问器”段落（只读引用；8 个零外部访问的字段连访问器都不给），构造收口到
// 组装期 DTO `InnerInit`（只许出现在本文件与 `lifecycle.rs`）。这两条由
// `cb_core/tests/arch.rs` 的 H5 三连断言（白名单 / 字段私有 / 组装 DTO）钉住。
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::api::sink::EventSink;
use crate::api::CoreEventSink;
use crate::cas::Cas;
use crate::logs::LogSink;
use crate::net::NetCmd;
use crate::planes::event::{EventPump, PeerRegistry};
use crate::planes::log::{LogExecutor, SharedStore};
use crate::planes::store::{StoreHandle, StoreHost};
use crate::runtime::CoreRuntime;
use crate::store::StoreReader;

use super::config::CoreConfig;
use super::maintenance::WalCheckpointers;

pub struct ContentFetchRequest {
	pub item_id: String,
	pub file_id: Option<String>,
	// pub prefer_peer: Option<String>, // 未来 M3 完整版添加
	// pub is_force: bool,
}

pub struct Inner {
	core_config: CoreConfig,
	sink: Arc<dyn CoreEventSink>,
	is_shutdown: AtomicBool,
	/// t19 / §4.4.2：`core.db` 单写者执行体的命令面句柄（`Clone` 共享）。
	///
	/// 写连接只存在于 `cb-store` 线程内部；这里拿到的只是命令面 + 共享只读池 +
	/// health 原子。授权读（TOFU/出站准入/入站准入/内容准入/peer_rule/item_mime）
	/// 也必须走本句柄的写连接（`run_write` / 具名命令），因为它们要和写同一个
	/// 一致性视图；纯验证读走 [`Self::store_reader`]。
	store: StoreHandle,
	/// `cb-store` 线程宿主（唯一持有写连接与线程句柄）。
	///
	/// `Inner::drop` 显式释放它：最后一份 `StoreHost` 的 channel 关闭后，`cb-store`
	/// 线程的 `blocking_recv` 返回 `None` 自然退出（不需要跨执行体的阻塞 join，
	/// 也就不会在 async 上下文里 panic）。
	store_host: Mutex<Option<StoreHost>>,
	/// 查询专用只读连接池（WAL 快照；`query_only=ON`）。
	///
	/// 只服务**非授权**的只读查询（FFI history/item/stats、`list_peers` 展示、
	/// 会话里不影响准入/持久化的展示字段）；写路径与需要事务一致性的读取
	/// （GC、对账、TOFU、peer 策略授权、内容准入、删除/serve 的 owner 校验）
	/// 继续用 `store` 的写连接。**池只有一份**：`store_reader == store.reader()`。
	store_reader: Arc<StoreReader>,
	/// P5：core.db / logs.db 的 WAL 维护器（周期 PASSIVE，超阈值 PASSIVE+RESTART，
	/// 关闭时 TRUNCATE）。
	wal_checkpointers: WalCheckpointers,
	/// 过渡兼容（t23）：FFI 仍直接 `lock()` 的 `logs.db` 连接。
	///
	/// G3b 之后内部写路径（api/net/session）一律走 `log_sink` 命令面，本字段只服务
	/// `crates/cb_core_ffi` 的 9 个日志入口；t23 把它们迁到命令面后本字段删除，
	/// 届时 `logs.db` 连接只由 `planes::log` 执行体线程持有。
	log_store: SharedStore,
	/// 日志执行体句柄（`cb-log-writer` 线程 + 命令面；唯一拥有 logs.db 写路径）。
	log_executor: LogExecutor,
	/// 运行时路径使用的命令面入口（内部有专用 writer 线程；写入永不阻塞）。
	log_sink: LogSink,
	/// t17（§4.4.2 / §4.4.5 / §4.5.6）：事件生产者端。所有 Core 事件先进入它有界
	/// 队列（4096，关键/进度双通道），再由 `cb-event-pump` 线程唯一回调壳；
	/// `sink` 字段就是它的 `CoreEventSink` 代理（过渡期，旧 producer 无需改动）。
	event_sink: EventSink,
	/// t17：`cb-event-pump` 线程句柄；`Inner::shutdown`/`Drop` 负责关闭队列并
	/// 有界 join（§4.4.9 阶段 6：之后保证不再有任何回调）。
	event_pump: EventPump,
	/// t17：对等体内存投影。事件泵消费 `PEER_*` 时更新；`list_peers` 只做无锁读
	/// （§4.5.1「查询只读内存快照，不跨执行体往返」）。
	peer_registry: Arc<PeerRegistry>,
	cas: Cas,
	net: Option<mpsc::Sender<NetCmd>>,
	/// F12：每个账号保留的历史行数（`0` = 关闭按行数保留）。
	history_retention_rows: i64,
	/// t21 / §4.5.1：执行体基座（阻塞任务池 + CPU 槽位）。
	///
	/// ingest 的 sha256/落盘经 [`CoreRuntime::spawn_blocking_cpu`] 在这里执行，
	/// 调用线程（FFI/壳线程）只做「硬上限校验 + request_id + 投递」。
	/// 生命周期/closing 编排由 t23 接管（本任务不实现）。
	runtime: CoreRuntime,
	/// t23（§4.4.8）：5 态生命周期权威（`Arc` 共享给 health/queries/shutdown）。
	lifecycle: Arc<crate::runtime::Lifecycle>,
	/// t23（§4.4.9）：关闭配置（Quiet 窗口可注入，测试可设 0）。
	shutdown_config: crate::runtime::ShutdownConfig,
	/// t23：最近一次关闭报告（`get_status().health.shutdown` 直接读）。
	shutdown_report: Mutex<Option<crate::runtime::ShutdownReport>>,
	/// §4.4.1 I5：Core 级异步任务归属（t46 只加字段；t47/t48 迁移 spawn 点）。
	tasks: crate::runtime::CoreTasks,

	/// D5-G3（t55）测试钩子专用：Core 级传输注册表（默认空）。
	///
	/// **生产路径不读它**；只有 `Core::__test_transfer_finish`（`#[doc(hidden)]`，
	/// 供 `cb_core/tests/transfer_cancel.rs`）驱动，用来在无网络环境构造“传输进行中”
	/// 并验证 `finish_transfer` 的幂等与“未完成内容不得标 present”。空表成本可忽略。
	test_transfer_registry: Mutex<crate::session::TransferRegistry>,

	/// 单元测试探针（t40）：本 Core 执行过多少次 `run_gc` 的 CAS 整树遍历。
	///
	/// t21 起 ingest 的 `run_gc` 在 CPU 槽位线程执行：thread-local 计数只会写进
	/// 那条 worker 线程，测试线程永远读到 0（`api::gc_walk_regression_tests`
	/// 因此误判）。per-Core 原子既跨线程可见，又不会在并行测试间互相污染。
	#[cfg(test)]
	gc_cas_full_walks: std::sync::atomic::AtomicUsize,
}

/// `Inner` 的**组装期**入参（H5：god object 收敛）。
///
/// 为什么需要它：字段私有之后，`Core::try_init` 里的结构体字面量不再合法
/// （E0451）。两条路——23 参位置构造（`clippy::too_many_arguments` + 同型参数
/// 易错位）或“具名字段的一次性组装 DTO”。选后者：组装点自解释，不用
/// `#[allow(clippy::too_many_arguments)]`。
///
/// `InnerInit` **不是第二个能力面**：没有任何访问器返回它、没有任何函数接收
/// `&InnerInit`，它只允许出现在 `inner.rs`（定义）与 `lifecycle.rs`（构造）两处
/// ——由 `cb_core/tests/arch.rs::h5_inner_access_whitelist` 锁定。
pub(crate) struct InnerInit {
	pub(crate) core_config: CoreConfig,
	pub(crate) sink: Arc<dyn CoreEventSink>,
	pub(crate) is_shutdown: AtomicBool,
	pub(crate) store: StoreHandle,
	pub(crate) store_host: Mutex<Option<StoreHost>>,
	pub(crate) store_reader: Arc<StoreReader>,
	pub(crate) wal_checkpointers: WalCheckpointers,
	pub(crate) log_store: SharedStore,
	pub(crate) log_executor: LogExecutor,
	pub(crate) log_sink: LogSink,
	pub(crate) event_sink: EventSink,
	pub(crate) event_pump: EventPump,
	pub(crate) peer_registry: Arc<PeerRegistry>,
	pub(crate) cas: Cas,
	pub(crate) net: Option<mpsc::Sender<NetCmd>>,
	pub(crate) history_retention_rows: i64,
	pub(crate) runtime: CoreRuntime,
	pub(crate) lifecycle: Arc<crate::runtime::Lifecycle>,
	pub(crate) shutdown_config: crate::runtime::ShutdownConfig,
	pub(crate) shutdown_report: Mutex<Option<crate::runtime::ShutdownReport>>,
	pub(crate) tasks: crate::runtime::CoreTasks,
	pub(crate) test_transfer_registry: Mutex<crate::session::TransferRegistry>,
	#[cfg(test)]
	pub(crate) gc_cas_full_walks: std::sync::atomic::AtomicUsize,
}

impl Inner {
	/// 唯一构造路径（H5）：把组装期入参收口成 `Inner`。
	///
	/// 字段私有化只约束**读**；写/构造仍然只发生在 `api/core/lifecycle.rs` 的
	/// `Core::try_init` 组装点（此时所有执行体刚建好，还没有任何读者）。
	pub(crate) fn new(init: InnerInit) -> Self {
		Self {
			core_config: init.core_config,
			sink: init.sink,
			is_shutdown: init.is_shutdown,
			store: init.store,
			store_host: init.store_host,
			store_reader: init.store_reader,
			wal_checkpointers: init.wal_checkpointers,
			log_store: init.log_store,
			log_executor: init.log_executor,
			log_sink: init.log_sink,
			event_sink: init.event_sink,
			event_pump: init.event_pump,
			peer_registry: init.peer_registry,
			cas: init.cas,
			net: init.net,
			history_retention_rows: init.history_retention_rows,
			runtime: init.runtime,
			lifecycle: init.lifecycle,
			shutdown_config: init.shutdown_config,
			shutdown_report: init.shutdown_report,
			tasks: init.tasks,
			test_transfer_registry: init.test_transfer_registry,
			#[cfg(test)]
			gc_cas_full_walks: init.gc_cas_full_walks,
		}
	}

	// ========================================================================
	// 能力访问器（H5）：`Inner` 字段对本模块之外一律私有，跨模块只能用下面这些
	// **窄访问器**（只读引用；不提供 `&mut`、不提供整包 `&Inner`）。
	//
	// 约定：访问器名 == 字段名（除 `is_shutdown` → `is_shutting_down()` 这种
	// “读语义”改写），这样 `self.inner.store()` 在调用点仍然说明来源。
	// 需要多步状态机操作的状态（`store_host` / `shutdown_report` /
	// `test_transfer_registry`）**不提供**访问器：它们只由关闭编排与本文件的
	// 具名钩子驱动。
	//
	// 新增/使用访问器时，必须同步更新 `cb_core/tests/arch.rs::h5_inner_access_whitelist`
	// 的“能力组 → 访问器”表与“文件 → 允许组”白名单（否则 arch 门禁直接红）。
	// ========================================================================

	/// `core.db` 单写者命令面句柄（只读引用；写一律经它的具名命令）。
	pub(crate) fn store(&self) -> &StoreHandle {
		&self.store
	}

	/// 查询专用只读连接池（非授权只读查询；授权读仍走 [`Self::store`]）。
	pub(crate) fn store_reader(&self) -> &StoreReader {
		self.store_reader.as_ref()
	}

	/// 单元测试探针（t21/t40）：`run_gc` 的 CAS 整树遍历次数。
	///
	/// **只在测试构建里存在**：字段本身就是 `#[cfg(test)]`，生产 `Inner` 没有它，
	/// 因此不占生产 struct 的字段位（H5 审计项）。
	#[cfg(test)]
	pub(crate) fn gc_cas_full_walks(&self) -> &std::sync::atomic::AtomicUsize {
		&self.gc_cas_full_walks
	}

	/// 日志命令面（`cb-log-writer` 线程；写入永不阻塞）。
	pub(crate) fn log_sink(&self) -> &LogSink {
		&self.log_sink
	}

	/// 过渡兼容（t23/G3b）：`logs.db` 原始连接的共享垫片。
	///
	/// 只服务 FFI 的 9 个日志入口；普通日志走 [`Self::log_sink`]。
	pub(crate) fn log_store(&self) -> &SharedStore {
		&self.log_store
	}

	/// `cb-log-writer` 的健康快照（`get_status().health` 的日志项）。
	///
	/// 不给 `&LogExecutor`：执行体句柄能 `shutdown()`，那属于关闭编排的能力，
	/// 不该出现在健康投影里。
	pub(crate) fn log_executor_health(&self) -> crate::planes::log::LogHealth {
		self.log_executor.health()
	}

	/// 事件生产者端句柄（类型化事件入口；生产代码统一走 `Core::emit_event`）。
	pub(crate) fn event_sink(&self) -> &EventSink {
		&self.event_sink
	}

	/// 对等体内存投影快照（无锁、不跨执行体往返；返回的 `Arc` 可在锁外遍历）。
	///
	/// 不给 `&PeerRegistry`：注册表的写面（事件泵消费 `PEER_*`）属于
	/// `cb-event-pump` 线程，读方只该拿到一次快照。
	pub(crate) fn peers_snapshot(&self) -> Arc<crate::planes::event::PeerSnapshot> {
		self.peer_registry.snapshot()
	}

	/// `cb-net-manager` 命令队列的投递句柄（`None` = 本 Core 关闭了网络）。
	pub(crate) fn net(&self) -> Option<&mpsc::Sender<NetCmd>> {
		self.net.as_ref()
	}

	/// 执行体基座（阻塞池 + CPU 槽位；只负责投递，不等待结果）。
	pub(crate) fn runtime(&self) -> &CoreRuntime {
		&self.runtime
	}

	/// 5 态生命周期权威（只读相位；迁移仍由 `Core::try_init` 与关闭编排驱动）。
	pub(crate) fn lifecycle(&self) -> &crate::runtime::Lifecycle {
		self.lifecycle.as_ref()
	}

	/// 仍存活的 Core 级任务数（健康投影用；不给 `&CoreTasks`，避免任意 `spawn`）。
	pub(crate) fn tasks_alive(&self) -> usize {
		self.tasks.len()
	}

	/// 最近一次关闭报告的副本（`get_status().health.shutdown` 用）。
	///
	/// 返回副本而不是 `&Mutex<..>`：关闭报告是“只读历史”，写入只发生在
	/// [`Inner::shutdown`] 的阶段表内部。
	pub(crate) fn shutdown_report(&self) -> Option<crate::runtime::ShutdownReport> {
		self.shutdown_report
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
			.clone()
	}

	/// 模型配置（只读：`CoreConfig` 初始化后不可变）。
	pub(crate) fn config(&self) -> &CoreConfig {
		&self.core_config
	}

	/// 是否已进入/完成关闭（`AtomicBool` 的语义化读法）。
	///
	/// 写只发生在 [`Inner::shutdown`] 的幂等门里；跨模块一律用本方法，不要再
	/// 拿原子句柄自己 `load`/`store`。
	pub(crate) fn is_shutting_down(&self) -> bool {
		self.is_shutdown.load(Ordering::Acquire)
	}

	/// 内容寻址存储句柄（blob / 复制视图 / 下载缓存；只读引用）。
	pub(crate) fn cas(&self) -> &Cas {
		&self.cas
	}

	/// F12：每个账号保留的历史行数（`0` = 关闭按行数保留）。
	pub(crate) fn history_retention_rows(&self) -> i64 {
		self.history_retention_rows
	}

	/// D5-G3（t55）测试钩子的**唯一实现**（`Core::__test_transfer_finish` 只是转发）。
	///
	/// 为什么在 `Inner` 而不是 `impl Core`：`test_transfer_registry` 字段私有后
	/// （H5），`api/mod.rs` 不再能摸它。把注册表操作收进本文件，**公开面零变化**
	/// （`Core::__test_transfer_finish` 的签名 / `#[doc(hidden)]` / 测试调用方式
	/// 都不变），字段也**不需要**额外访问器。
	///
	/// `first_sighting` 由调用方的一次性 seen 集合决定：首次见到才 `register`
	/// （生产里幂等靠 `finish_transfer` 完成后移除槽位；钩子没有那一步，所以由
	/// 调用方保证同一 id 只登记一次，否则幂等测试会被自身假绿）。
	///
	/// 生产路径不调用它：命名 `finish_test_transfer` + 仅 `pub(crate)` + 唯一调用方是
	/// `#[doc(hidden)]` 的 `Core::__test_transfer_finish`。
	pub(crate) fn finish_test_transfer(
		&self,
		transfer_id: &str,
		outcome: &crate::session::TransferOutcome,
		cache_sha256: Option<&str>,
		first_sighting: bool,
	) -> bool {
		let mut registry = self
			.test_transfer_registry
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		if first_sighting {
			let _ = registry.register(
				transfer_id,
				None,
				Vec::new(),
				cache_sha256.map(str::to_string),
			);
		}
		let effects =
			crate::session::SessionTransferEffects::new(Arc::clone(&self.sink), self.store.clone());
		registry.finish_transfer(transfer_id, outcome, &effects)
	}

	pub(crate) fn emit(&self, event_json: String) {
		// shutdown 后不允许再回调
		if self.is_shutdown.load(Ordering::Acquire) {
			return;
		}
		self.sink.emit(event_json);
	}

	/// 六阶段关闭编排（§4.4.9）。
	///
	/// 阶段表见 [`Self::build_shutdown_actions`]；本函数只做两件事：
	/// 1. 幂等交给 [`crate::runtime::shutdown::run`]（`is_shutdown` 原子做门，
	///    第二次调用立即返回成功）；
	/// 2. 把 `ShutdownReport` 存进 `Inner`，供 `get_status().health.shutdown`
	///    展示超时执行体（指名道姓 + 超时毫秒数）。
	pub(crate) fn shutdown(self: &Arc<Self>) {
		let mut report =
			crate::runtime::shutdown::run(self.build_shutdown_actions(), &self.is_shutdown);
		if report.already_shut_down {
			return;
		}
		report.final_phase = self.lifecycle.phase().as_str().to_string();
		*self
			.shutdown_report
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner) = Some(report);
	}

	/// 构建 §4.4.9 的六阶段表（Seal → Quiet → Quiesce → DrainNet →
	/// DrainStore → StopPump）。
	///
	/// 每阶段在独立线程执行、由 [`crate::runtime::shutdown::run`] 施加
	/// deadline；超时即放弃并记录“哪个执行体未退出”，绝不死等。
	fn build_shutdown_actions(self: &Arc<Self>) -> Vec<crate::runtime::ShutdownAction> {
		use crate::runtime::{budget, shutdown, ShutdownAction};

		let mut actions = Vec::with_capacity(budget::SHUTDOWN_PHASE_COUNT);

		// 1. Seal：翻 FSM + 发 CORE_PHASE{ShuttingDown}。
		//    这条事件必须绕过 producer 静默门（门在阶段 1 就置位了），
		//    因此直接走 event_sink（它自己也有 closed 保护）。
		{
			let inner = Arc::clone(self);
			actions.push(ShutdownAction::new(
				"Seal",
				budget::SHUTDOWN_SEAL_DEADLINE,
				move || {
					let _ = inner.lifecycle.begin_shutdown();
					inner
						.event_sink
						.emit(crate::api::events::CoreEvent::CorePhase {
							phase: crate::api::events::CorePhase::ShuttingDown,
							step: Some("seal".to_string()),
						});
					Ok(())
				},
			));
		}

		// 2. Quiet：静默窗口（50–100ms；测试可通过 CB_SHUTDOWN_QUIET_MS=0 注入）。
		actions.push(shutdown::quiet_action(self.shutdown_config));

		// 3. Quiesce：拒绝新工作 + 停维护信号。
		{
			let inner = Arc::clone(self);
			actions.push(ShutdownAction::new(
				"Quiesce",
				budget::SHUTDOWN_QUIESCE_DEADLINE,
				move || {
					// 网络执行体：投递 Shutdown（幂等；队列满也不能阻塞关闭）。
					if let Some(tx) = &inner.net {
						let _ = tx.try_send(NetCmd::Shutdown);
					}
					// 持久化 worker：只发停止信号（不 join，排空在阶段 5 兜底）。
					inner.cas.stop_durability_worker();
					Ok(())
				},
			));
		}

		// 4. Drain net：等 cb-net-manager 退出，然后**显式**关闭 Core 任务 tracker
		//    （close → 有界 wait；deadline 复用 budget::SHUTDOWN_DRAIN_NET_DEADLINE）。
		{
			let inner = Arc::clone(self);
			actions.push(ShutdownAction::new(
				"DrainNet",
				budget::SHUTDOWN_DRAIN_NET_DEADLINE,
				move || {
					crate::runtime::shutdown::drain_net_and_core_tasks(
						inner.net.clone(),
						&inner.tasks,
					)
				},
			));
		}
		// 5. Drain store/content：cb-store join + cb-log-writer 排空 + WAL TRUNCATE。
		//    durable 队列未完成的行保持 durable=0，下次启动 sweep 兜底（§4.4.9）。
		{
			let inner = Arc::clone(self);
			actions.push(ShutdownAction::new(
				"DrainStore",
				budget::SHUTDOWN_DRAIN_STORE_DEADLINE,
				move || {
					// P5：唯一允许 TRUNCATE 的时机。放在日志排空之前，让结果日志也能落库。
					inner.wal_checkpointers.shutdown_truncate(&inner.log_sink);
					// cb-log-writer：停队列 → 排空 → 有界 join；超时只记日志。
					if !inner
						.log_executor
						.shutdown(crate::logs::LOG_SINK_JOIN_TIMEOUT)
					{
						eprintln!(
							"[logs] cb-log-writer did not exit before shutdown deadline; \
							 queued records may be dropped (counted by sink)"
						);
					}
					let host = inner
						.store_host
						.lock()
						.unwrap_or_else(std::sync::PoisonError::into_inner)
						.take();
					if let Some(host) = host {
						// 阻塞 join（引擎把它放在独立线程里，超时可放弃）。
						host.shutdown();
					}
					Ok(())
				},
			));
		}

		// 6. Stop pump & join：关闭事件队列 → 泵排空 → 发 CORE_PHASE{Stopped}
		//    → join。返回后 producer 门已置位 + 泵线程已退出 = 永久静默。
		{
			let inner = Arc::clone(self);
			let join_budget = budget::SHUTDOWN_STOP_PUMP_DEADLINE
				.saturating_sub(std::time::Duration::from_millis(50));
			actions.push(ShutdownAction::new(
				"StopPump",
				budget::SHUTDOWN_STOP_PUMP_DEADLINE,
				move || {
					inner.event_sink.close();
					if !inner.event_pump.join(join_budget) {
						return Err(format!(
							"cb-event-pump did not exit within {} ms; callbacks may still occur",
							join_budget.as_millis()
						));
					}
					inner.lifecycle.mark_stopped();
					Ok(())
				},
			));
		}

		actions
	}
}

impl Drop for Inner {
	fn drop(&mut self) {
		// 最后一个 `Core` 句柄释放时停止后台 durability worker：该线程持有
		// `Store` 的 Arc 克隆，不退出会延迟数据库/临时目录释放（Windows 上尤其明显）。
		// `Core::shutdown` 已经发过停止信号时，这里是幂等重复。
		self.cas.stop_durability_worker();

		// t17：未显式 shutdown 的 Core 也必须让 `cb-event-pump` 退出，
		// 否则会残留线程（并可能在壳已卸载后继续回调）。
		self.event_sink.close();
		let _ = self.event_pump.join(Duration::from_millis(500));

		// t19：显式释放 `cb-store` 执行体宿主。最后一份 `StoreHost` 的 channel
		// 关闭后，`cb-store` 线程的 `blocking_recv` 返回 None 自然退出（写连接随
		// 线程栈一起释放），因此这里只做「移出并 drop」，不做跨执行体阻塞 join。
		drop(
			self.store_host
				.lock()
				.unwrap_or_else(std::sync::PoisonError::into_inner)
				.take(),
		);
	}
}
