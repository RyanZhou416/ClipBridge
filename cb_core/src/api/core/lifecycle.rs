// cb_core/src/api/core/lifecycle.rs
//
// H3（§4.4.8 + 复用 §4.4.9 引擎）：`Core::try_init` —— 三组执行体（store ∥ cas ∥
// net）并发初始化、降级处理、启动对账与 durability worker 启动。
//
// 初始化是**分步、可回滚**的：每成功建立起一个执行体，就把「如何撤销它」登记进
// [`InitRollback`]；任何后续步骤失败时按**逆序**执行这些动作（复用
// `runtime::shutdown` 的 `ShutdownAction` 引擎与 deadline 机制：一套机制、两个
// 用途），再返回 [`InitError`]。路径/DB 失败因此以 `Err` 返回而不是 panic ——
// FFI 的 `catch_unwind` 只是最后一道保险，不再是唯一失败路径。
use std::sync::{atomic::AtomicBool, Arc, Mutex};

use crate::api::error::InitError;
use crate::api::init::{
	cas_rollback, event_pump_rollback, log_executor_rollback, store_host_rollback, InitRollback,
};
use crate::api::sink::{EventSeq, EventSinkProxy, EVENT_QUEUE_CAPACITY};
use crate::api::{Core, CoreEventSink};
use crate::cas::{Cas, FsyncPolicy};
use crate::logs::LogStore;
use crate::planes::event::{EventPump, PeerRegistry};
use crate::planes::log::{LogExecutor, SharedStore};
use crate::planes::store::{StoreHandle, StoreHost};
use crate::runtime::budget;
use crate::runtime::shutdown::ShutdownAction;
use crate::runtime::CoreRuntime;
use crate::util::now_ms;

use super::config::CoreConfig;
use super::durability::ensure_durability_worker;
use super::inner::{Inner, InnerInit};
use super::maintenance::{
	reconcile_cache_presence, resolve_history_retention, sweep_orphan_blobs_best_effort,
	HistoryRetention, WalCheckpointers,
};

impl Core {
	/**
	 * 初始化核心实例（**唯一**启动入口）。
	 *
	 * 任何“路径/DB 不可用”的失败都以 [`InitError`] 返回，并且在返回前**逆序回滚**
	 * 已经建立的执行体（log executor / store host / CAS 持久化 worker /
	 * core runtime / event pump），不会把线程与写连接泄漏给下一次重试。
	 * 启动失败是可预期的结果，不是 panic。
	 *
	 * @param cfg 核心配置信息
	 * @param sink 事件回调接口实现
	 * @return 成功返回 Core；失败返回指名道姓的 [`InitError`]（已回滚）
	 */
	// `cfg` / `sink` 按值接收是 FFI 与测试边界的既定契约：内部会把 `cfg` clone
	// 给 NetManager / SessionActor，改成引用会让 C ABI 侧承担生命周期负担。
	#[allow(clippy::needless_pass_by_value)]
	pub fn try_init(cfg: CoreConfig, sink: Arc<dyn CoreEventSink>) -> Result<Self, InitError> {
		// 回滚登记表：每一步成功建立执行体后立刻登记撤销动作（见 `InitRollback`）。
		let mut rollback = InitRollback::new();

		// 初始化日志存储（需要先创建才能记录日志）。失败发生在任何执行体线程
		// 启动之前，直接以 Err 返回（不 panic）。
		let log_store = LogStore::open(&cfg.data_dir)
			.map_err(|error| InitError::new("logs.open", format!("{error:#}")))?;
		// `logs.db` 与 `core.db` 一样把 WAL 自动 checkpoint 阈值抬高到安全网值
		// （理由见 `store::Store::init_pragmas`）：正常路径由 `cb-durability-sync`
		// 维护线程用独立连接对 logs.db 做 PASSIVE（见 `WalCheckpointers::logs`），
		// 阈值只在维护线程缺失时兜底，避免 `-wal` 无界增长拖慢读。
		if let Err(error) = log_store.conn.pragma_update(
			None,
			"wal_autocheckpoint",
			crate::store::WAL_AUTOCHECKPOINT_PAGES,
		) {
			eprintln!("[logs] failed to raise WAL auto-checkpoint threshold: {error}");
		}
		let logs_rebuilt = log_store.rebuilt;
		let log_store_arc: SharedStore = Arc::new(Mutex::new(log_store));
		// 专用日志 writer 线程：运行时（NetManager / SessionActor）只调用
		// `log_sink.log_*`（try_send，永不阻塞），查询路径继续共享
		// `log_store_arc`（FFI 线程阻塞等待 SQLite 是可接受的）。
		// 顺序：writer 线程在 Core 初始化期间启动，`Core::shutdown` 负责
		// 关闭队列、排空并 join（见 `Inner::shutdown`）。
		let log_executor = LogExecutor::spawn(Arc::clone(&log_store_arc));
		let log_sink = log_executor.handle();
		// 回滚登记 #1：停队列 → 排空 → 有界 join（与关闭阶段 5 同一入口）。
		rollback.push(log_executor_rollback(log_executor.clone()));

		// ADR-002 §3.7：fsync 策略只在本函数解析一次，随后由 `Cas` 持有并供所有
		// 会话共享。非法值绝不能 panic 或悄悄切换语义：记录 warn 后回退默认
		// `large-only`（小文件同步 fsync，大文件后台补同步）。
		let fsync_policy =
			match FsyncPolicy::parse(std::env::var(crate::cas::FSYNC_POLICY_ENV).ok().as_deref()) {
				Ok(policy) => policy,
				Err(invalid) => {
					log_sink.log_warn(
						"Init",
						&format!(
							"Invalid {}={invalid:?}; falling back to default '{}'",
							crate::cas::FSYNC_POLICY_ENV,
							FsyncPolicy::default().as_str()
						),
						Some(&format!(
							"{} 取值非法: {invalid:?}，已回退默认策略 '{}'",
							crate::cas::FSYNC_POLICY_ENV,
							FsyncPolicy::default().as_str()
						)),
					);
					FsyncPolicy::default()
				}
			};

		// 记录初始化开始日志
		{
			let device_id = &cfg.device_id;
			log_sink.log_info(
				"Init",
				&format!("Core initializing with device_id: {device_id}"),
				Some(&format!("核心正在初始化，设备 ID: {device_id}")),
			);
			// 日志库重建会清空旧日志，这条 warn 会作为新库里的第一条记录。
			if logs_rebuilt {
				log_sink.log_warn(
					"Init",
					&format!(
						"logs.db schema changed (-> v{}): diagnostic logs were dropped and the table rebuilt",
						crate::logs::LOG_SCHEMA_VERSION
					),
					Some(&format!(
						"日志库 schema 已切换到 v{}：诊断日志已清空并重建",
						crate::logs::LOG_SCHEMA_VERSION
					)),
				);
			}
		}

		// `stats.db` 是已移除的死子系统：它从未被写入过，三个统计接口改为按需从
		// `core.db` / CAS / `history` 计算。这里尽力删除旧版本留下的文件（含 WAL/SHM
		// 边车文件），失败只记录、不阻断启动。
		let stats_db = std::path::Path::new(&cfg.data_dir).join("stats.db");
		for path in [
			stats_db.clone(),
			stats_db.with_file_name("stats.db-wal"),
			stats_db.with_file_name("stats.db-shm"),
		] {
			match std::fs::remove_file(&path) {
				Ok(()) => {
					log_sink.log_info(
						"Init",
						&format!("Removed obsolete stats.db file: {}", path.display()),
						Some(&format!("已删除废弃的 stats.db 文件: {}", path.display())),
					);
				}
				Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
				Err(e) => {
					log_sink.log_warn(
						"Init",
						&format!(
							"Failed to remove obsolete stats.db file {}: {e}",
							path.display()
						),
						Some(&format!(
							"删除废弃的 stats.db 文件失败 {}: {e}",
							path.display()
						)),
					);
				}
			}
		}

		// =====================================================================
		// store ∥ cas ∥ net 三组并发初始化 + 逐阶段进度事件
		// =====================================================================
		//
		// 依赖关系：store/cas 两组互不依赖（并发打开）；net 组拿到两者的句柄后
		// 才启动（网络监督器需要 store/cas/log/事件 sink）。因此 net 组
		// 通过 channel 等待前两组的交接结果，三组仍**同时起跑、一起 join**：
		// store 组交接句柄后，网络组立刻开始 bind socket / mDNS，与 CAS 组后续的
		// reconcile / orphan sweep 重叠——这正是 §4.4.8 要求的并发窗口。
		let (event_sink, event_queue) = crate::api::sink::EventSink::open(
			crate::util::id::new_uuid_v4(),
			EventSeq::new(),
			EVENT_QUEUE_CAPACITY,
		);
		let peer_registry = Arc::new(PeerRegistry::new());
		let event_pump =
			EventPump::spawn(event_queue, Arc::clone(&sink), Arc::clone(&peer_registry));
		// 回滚登记 #2：关闭队列 → 排空 → 有界 join（与关闭阶段 6 同一入口）。
		// 事件队列的 `close()` 会取走共享发送端，因此失败路径上不需要先等
		// `event_proxy` 等本地克隆释放。
		rollback.push(event_pump_rollback(event_sink.clone(), event_pump.clone()));
		let event_proxy: Arc<dyn CoreEventSink> = Arc::new(EventSinkProxy::new(event_sink.clone()));

		let lifecycle = Arc::new(crate::runtime::Lifecycle::new());
		let phase_emitter: crate::runtime::PhaseEmitter = {
			let sink_for_phase = event_sink.clone();
			Arc::new(move |phase, step| {
				let core_phase = match phase {
					crate::runtime::Phase::New => crate::api::events::CorePhase::Initializing,
					crate::runtime::Phase::Running => crate::api::events::CorePhase::Running,
					crate::runtime::Phase::Degraded => crate::api::events::CorePhase::Degraded,
					crate::runtime::Phase::ShuttingDown => {
						crate::api::events::CorePhase::ShuttingDown
					}
					crate::runtime::Phase::Stopped => crate::api::events::CorePhase::Stopped,
				};
				sink_for_phase.emit(crate::api::events::CoreEvent::CorePhase {
					phase: core_phase,
					step: step.map(str::to_owned),
				});
			})
		};
		let progress = crate::runtime::Progress {
			lifecycle: lifecycle.as_ref(),
			emit: &phase_emitter,
		};
		progress.step("event.pump");
		// §4.4.1 I5：Core 级任务归属（字段在这里创建；spawn 点分布在各执行体）。
		let tasks = crate::runtime::CoreTasks::new();
		let tasks_for_net = tasks.clone();
		// F1：网络监督器要**跨重建复用**事件 sink 与生命周期权威——
		// - `event_sink_for_net` 是类型化事件出口（`NET_RECOVERING` /
		//   `NET_UNRECOVERABLE` / `CORE_PHASE`），重建时绝不新建序号源（`instance_id`
		//   与 `seq` 必须连续，否则外壳会误判 Core 重建并清空本地投影）；
		// - `lifecycle_for_net` 是阶段权威：监督器用它做 `Running ⇄ Degraded`
		//   的 CAS 迁移，并在 `ShuttingDown` 后**拒绝再起新平面**。
		let event_sink_for_net = event_sink.clone();
		let lifecycle_for_net = Arc::clone(&lifecycle);

		// §4.5.1：执行体基座（阻塞任务池 + CPU 槽位）。它不依赖 store/cas/net，
		// 因此**在并发组之前**建立：这样「若已建」的 runtime 也被回滚覆盖；成功路径
		// 经交接槽交给 `Inner`（见下方 `runtime_slot.take()`）。
		let runtime_slot = match CoreRuntime::new() {
			Ok(runtime) => {
				let slot = Arc::new(Mutex::new(Some(runtime)));
				// 回滚登记 #3：回收已建立的执行体基座（`Drop` = 非阻塞
				// `shutdown_background()`）——执行体没有需要排空的状态。
				let for_rollback = Arc::clone(&slot);
				rollback.push(ShutdownAction::new(
					"init-rollback.runtime",
					budget::SHUTDOWN_QUIESCE_DEADLINE,
					move || {
						drop(
							for_rollback
								.lock()
								.unwrap_or_else(std::sync::PoisonError::into_inner)
								.take(),
						);
						Ok(())
					},
				));
				slot
			}
			Err(error) => {
				return Err(rollback.fail(InitError::new("runtime.build", format!("{error:#}"))));
			}
		};

		// F12/P5：历史保留行数与 WAL 维护器只解析/构造一次。它们同时是**唯一**的
		// durability worker 配置来源 —— worker 在 net 组里、网络执行体启动之前
		// 启动（见下方注释）：配置只能来自 init。
		let history_retention_rows = resolve_history_retention(
			std::env::var(crate::store::HISTORY_RETENTION_ENV)
				.ok()
				.as_deref(),
		);
		// P5：WAL checkpoint 维护器（core.db + logs.db）。连接**惰性**打开，之后只由
		// `cb-durability-sync` 维护线程使用；打开失败时降级为“不做周期 checkpoint”
		// （自动 checkpoint 已关闭，最坏情况是 WAL 变大，关闭时仍有 TRUNCATE 兜底），
		// 只记录 warn，绝不影响启动。
		let wal_checkpointers = WalCheckpointers::new(&cfg.data_dir);
		let wal_for_worker = wal_checkpointers.clone();

		let (store_tx, store_rx) = std::sync::mpsc::channel::<StoreHandle>();
		let (cas_tx, cas_rx) = std::sync::mpsc::channel::<Cas>();
		let cfg_store = cfg.clone();
		let cfg_cas = cfg.clone();
		let cfg_net = cfg.clone();
		let log_store_group = log_sink.clone();
		let log_cas_group = log_sink.clone();
		let log_net_group = log_sink.clone();
		let proxy_net_group = event_proxy.clone();
		let groups = &progress;
		let (store_init, cas_init, net_init) = crate::runtime::lifecycle::join3(
			move || -> Result<(StoreHandle, StoreHost, Arc<crate::store::StoreReader>, bool), InitError> {
				let (store, reader, rebuilt) =
					crate::api::open_store_group(&cfg_store, &log_store_group, groups)?;
				let (handle, host) = StoreHost::spawn(store, Arc::clone(&reader));
				// 交接给网络组（网络组需要 store 句柄才能启动会话/内容服务）。
				let _ = store_tx.send(handle.clone());
				Ok((handle, host, reader, rebuilt))
			},
			move || -> Result<Cas, InitError> {
				groups.step("cas.init");
				match Cas::new_with_policy(&cfg_cas.cache_dir, fsync_policy) {
					Ok(c) => {
						log_cas_group.log_info(
							"Init",
							&format!(
								"CAS initialized successfully (fsync_policy={})",
								fsync_policy.as_str()
							),
							Some(&format!(
								"CAS 初始化成功（fsync 策略={}：always=每次传输同步；large-only=小于 8 MiB 同步、大文件后台补同步；never=不同步）",
								fsync_policy.as_str()
							)),
						);
						let _ = cas_tx.send(c.clone());
						Ok(c)
					}
					Err(e) => {
						log_cas_group.log_error(
							"Init",
							&format!("Failed to initialize CAS: {e}"),
							Some(&format!("CAS 初始化失败: {e}")),
							Some(&e.to_string()),
						);
						// §4.4.8：「路径/DB 失败」= 启动失败（与 LogStore 同级）。
						// H3 起不再 panic：`try_init` 会逆序回滚已建立的执行体。
						Err(InitError::new("cas.init", format!("{e:#}")))
					}
				}
			},
			move || {
				let Ok(store_handle) = store_rx.recv() else {
					return (
						None,
						Some("store init group exited before handing over its handle".to_string()),
					);
				};
				let Ok(cas) = cas_rx.recv() else {
					return (
						None,
						Some("cas init group exited before handing over its handle".to_string()),
					);
				};
				// F12/P3：durability worker 必须在 NetManager 启动**之前**抢占。
				// 不变量：**worker 的配置只能来自 init**。接收路径不启动 worker（它拿不到
				// 配置）；若网络先跑起来，一次入站 finalize 就可能让本进程的历史保留 /
				// WAL 维护永久失效。这里是唯一的 claim 点，`claim_durability_worker` 的
				// 原子标记保证它总是先赢。
				ensure_durability_worker(
					&cas,
					store_handle.clone(),
					wal_for_worker,
					&log_net_group,
					Some(HistoryRetention {
						account_uid: cfg_net.account_uid.clone(),
						keep_rows: history_retention_rows,
					}),
				);
				if cfg_net.disable_network {
					log_net_group.log_info(
						"Init",
						"NetManager disabled by config (tests/CI)",
						Some("配置已禁用网络管理器（测试/CI）"),
					);
					return (None, None);
				}
				groups.step("net.spawn");
				// F1：网络执行体由 **NetSupervisor** 持有（`cb-net-manager` 线程）。
				// 它先起第一个平面并回报就绪；端点死亡后自己按退避重建 Transport，
				// 因此 `NetHandle` 在整个 Core 生命周期里只有一份（跨重建稳定）。
				// 首启失败与后续重建失败走同一条路径（退避 + `NET_RECOVERING`），
				// 这里只把**首启就绪结果**转成 `Degraded`。
				match crate::net::spawn_net_supervisor(
					crate::net::PlaneDeps {
						config: cfg_net,
						store: store_handle,
						cas,
						tasks: tasks_for_net.clone(),
						event_sink: proxy_net_group,
						log_sink: log_net_group.clone(),
						// 这两项是**跨重建共享**的状态，不能跟着某个平面走：
						// - `status`：监督器会用自己的那份覆盖（这里只是显式给全字段）；
						// - `material`（证书 + rustls/QUIC 配置缓存）：从空开始，首次建
						//   平面时懒加载，之后**跨重建复用**（保住 TLS 会话恢复缓存）。
						status: Arc::new(crate::net::NetSupervisorStatus::default()),
						material: Mutex::new(None),
					},
					crate::net::NetRestartPolicy::from_env(),
					event_sink_for_net,
					Arc::clone(&lifecycle_for_net),
				) {
					Ok((handle, ready)) => {
						groups.step("net.ready");
						match ready.wait(crate::runtime::budget::NET_READY_TIMEOUT) {
							Ok(()) => {
								log_net_group.log_info(
									"Init",
									"NetManager started successfully",
									Some("网络管理器启动成功"),
								);
								(Some(handle), None)
							}
							Err(reason) => {
								log_net_group.log_warn(
									"Init",
									&format!(
										"Network degraded: {reason} \
										 (net supervisor will keep retrying with backoff)"
									),
									Some(&format!(
										"网络降级：{reason}（网络监督器会按退避继续重建；其余执行体继续）"
									)),
								);
								(Some(handle), Some(reason))
							}
						}
					}
					Err(e) => {
						log_net_group.log_warn(
							"Init",
							&format!(
								"NetSupervisor failed to start: {e} (continuing without network)"
							),
							Some(&format!(
								"网络监督器启动失败: {e}（将在无网络模式下继续）"
							)),
						);
						(None, Some(format!("spawn_net_supervisor failed: {e}")))
					}
				}
			},
		);

		// H3：任一致命组失败 → 先把**另一组已建立**的执行体登记为回滚动作，再
		// 逆序收敛（log executor / event pump / runtime 已在上面登记）。绝不让
		// 写连接或线程活到下一次 init。
		let ((store_handle, store_host, store_reader, store_rebuilt), cas) =
			match (store_init, cas_init) {
				(Ok(store), Ok(cas)) => (store, cas),
				(Err(error), cas_result) => {
					// store 失败但 CAS 可能已建立（含 durability worker 的归属）。
					if let Ok(cas) = cas_result {
						rollback.push(cas_rollback(cas));
					}
					return Err(rollback.fail(error));
				}
				(Ok((_, store_host, _, _)), Err(error)) => {
					// CAS 失败但 store 执行体已起来：写连接与线程都必须 join 掉。
					rollback.push(store_host_rollback(store_host));
					return Err(rollback.fail(error));
				}
			};
		let (net_tx, net_degraded) = net_init;
		if let Some(reason) = net_degraded {
			lifecycle.degrade(reason);
		}

		// 核心库整库重建后，`content_cache` 里的每一行都没了；磁盘上的 CAS 对象
		// 已经没有元数据引用它们，不清理就会变成永远无法被 LRU/GC 回收的孤儿。
		if store_rebuilt {
			let before_bytes = cas.total_size_bytes().unwrap_or(0);
			match cas.clear_all() {
				Ok(()) => {
					log_sink.log_warn(
						"Init",
						&format!(
							"core.db was rebuilt: cleared CAS cache (blobs/files/downloads/tmp), \
                             freed ~{before_bytes} bytes; content_cache is empty so all blobs were orphaned"
						),
						Some(&format!(
							"核心库已重建：已清空 CAS 缓存（blobs/files/downloads/tmp），约释放 {before_bytes} 字节；\
                             因为 content_cache 已清空，这些 blob 都已成为孤儿"
						)),
					);
				}
				Err(e) => {
					log_sink.log_error(
						"Init",
						&format!("core.db was rebuilt but CAS cleanup failed: {e}; orphan blobs may remain"),
						Some(&format!(
							"核心库已重建，但 CAS 缓存清理失败: {e}；可能仍残留孤儿 blob"
						)),
						Some(&e.to_string()),
					);
				}
			}
		}

		// 启动对账：`content_cache` 里声称 present=1、但 blob 文件已丢失的行改回 0。
		progress.step("cache.reconcile");
		match reconcile_cache_presence(&store_handle, &cas, now_ms()) {
			Ok(0) => {
				log_sink.log_debug(
					"Cache",
					"Startup cache reconciliation: no present row is missing its blob",
					Some("启动缓存对账：所有 present=1 的记录都能找到对应 blob"),
				);
			}
			Ok(count) => {
				log_sink.log_warn(
					"Cache",
					&format!(
						"Startup cache reconciliation: {count} content_cache row(s) claimed present=1 \
                         but their blob is missing -> present=0"
					),
					Some(&format!(
						"启动缓存对账：{count} 条 content_cache 记录声称 present=1 但 blob 缺失，已改为 present=0"
					)),
				);
			}
			Err(e) => {
				log_sink.log_error(
					"Cache",
					&format!("Startup cache reconciliation failed: {e}"),
					Some(&format!("启动缓存对账失败: {e}")),
					Some(&e.to_string()),
				);
				// §4.4.8：CAS 启动后失败（对账）→ 降级，不 panic。
				lifecycle.degrade(format!("startup cache reconciliation failed: {e}"));
			}
		}

		// F5.2：启动时先做一次有界孤儿 blob 清扫（在 reconcile 之后）。
		progress.step("orphan.sweep");
		sweep_orphan_blobs_best_effort(&cas, &store_handle, &log_sink, "Startup");

		// 执行体基座从交接槽取回（`None` 说明它已被回滚，属于内部不变量违反）。
		let runtime = runtime_slot
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
			.take()
			.expect("core runtime must still be owned before handover to Inner");

		let inner = Inner::new(InnerInit {
			core_config: cfg,
			// `sink` 是事件泵代理：`Inner::emit` 的两处调用点（`peer_changed` /
			// `ITEM_DELETED`，G10 豁免在册）经它收敛到 `cb-event-pump` 线程；类型化
			// 事件走 `event_sink`，不产生手拼 JSON。
			sink: event_proxy,
			is_shutdown: AtomicBool::new(false),
			store: store_handle,
			store_reader,
			store_host: Mutex::new(Some(store_host)),
			wal_checkpointers: wal_checkpointers.clone(),
			log_store: log_store_arc,
			log_executor,
			log_sink,
			event_sink,
			event_pump,
			peer_registry,
			lifecycle: Arc::clone(&lifecycle),
			shutdown_config: crate::runtime::ShutdownConfig::from_env(),
			shutdown_report: Mutex::new(None),
			test_transfer_registry: Mutex::new(crate::session::TransferRegistry::new()),
			#[cfg(test)]
			gc_cas_full_walks: std::sync::atomic::AtomicUsize::new(0),
			cas,
			net: net_tx,
			history_retention_rows,
			runtime,
			tasks: tasks.clone(),
		});
		// 走到这里所有回滚动作都没有执行：它们只持可克隆句柄（log executor /
		// event pump / CAS）或已交接的空槽（runtime），drop 掉没有副作用。
		drop(rollback);
		let core = Self {
			inner: Arc::new(inner),
		};
		// durability worker 已在 net 组里、网络执行体启动之前完成（配置只来自
		// init）；这里不再二次启动，避免“先到先得”的空配置抢跑。
		// 启动完成 → Running / Degraded（Degraded 是一等状态）。
		progress.step("ready");
		if core.inner.lifecycle().phase() != crate::runtime::Phase::Degraded {
			let _ = core
				.inner
				.lifecycle()
				.transition(crate::runtime::Phase::Running);
		}
		phase_emitter(core.inner.lifecycle().phase(), Some("ready"));
		let _ = core.run_gc("Startup");
		Ok(core)
	}
}
