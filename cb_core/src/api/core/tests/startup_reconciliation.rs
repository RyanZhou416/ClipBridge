// 从 `api/mod.rs` 搬来（纯移动，断言零变更）。
use std::sync::Arc;

use crate::api::{AppConfig, Core, CoreConfig, CoreEventSink};
use crate::clipboard::ClipboardSnapshot;
use crate::util::now_ms;

/// 启动对账回归：`present=1` 但 blob 丢失时，下次启动必须改回 `present=0`。
#[cfg(test)]
mod startup_reconciliation_tests {
	use super::*;

	struct NoopSink;
	impl CoreEventSink for NoopSink {
		fn emit(&self, _event_json: String) {}
	}

	#[test]
	fn missing_blob_is_marked_absent_on_next_startup() {
		let root = tempfile::tempdir().unwrap();
		let cfg = CoreConfig {
			device_id: "dev-reconcile".to_string(),
			device_name: "dev".to_string(),
			account_uid: "acct-reconcile".to_string(),
			account_password: "test_password".to_string(),
			data_dir: root.path().join("data").to_string_lossy().into_owned(),
			cache_dir: root.path().join("cache").to_string_lossy().into_owned(),
			app_config: AppConfig::default(),
			disable_network: true,
		};

		let core = Core::try_init(cfg.clone(), Arc::new(NoopSink)).expect("Core must initialize");
		let meta = core
			.ingest_local_copy_blocking(ClipboardSnapshot::Text {
				text_utf8: "reconcile me".to_string(),
				ts_ms: now_ms(),
			})
			.unwrap();
		let sha = meta.content.sha256.clone();
		let blob = core.inner.cas().blob_path(&sha).unwrap();
		assert!(blob.exists());
		// 模拟崩溃/外部清理：元数据还在，blob 已丢失。
		std::fs::remove_file(blob).unwrap();
		core.shutdown();
		drop(core);

		let reopened = Core::try_init(cfg, Arc::new(NoopSink)).expect("Core must initialize");
		let sha_q = sha.clone();
		let present = reopened
			.inner
			.store()
			.run_write(move |s| s.get_cache_present(&sha_q))
			.unwrap();
		assert!(!present, "blob 缺失的行必须在对账后 present=0");
		reopened.shutdown();
	}
}

/// A2（§4.4.2 / §4.4.5 / §4.4.8）：`status().health` 的 store 队列深度 / 丢弃计数投影。
///
/// 为什么放在本文件：`api/core/tests/` 的目录条目预算（G9：8 个 `.rs`）已满，不再新增
/// 文件；本文件是本目录里唯一已登记 `store` 能力组的 Core 级测试文件（H5 白名单
/// `cas` + `store`），而健康投影的端到端用例要的正是同一组能力（`inner.store()`）。
#[cfg(test)]
mod store_health_projection_tests {
	use std::sync::Arc;
	use std::time::Duration;

	use crate::api::{AppConfig, Core, CoreConfig, CoreEventSink};

	struct NoopSink;
	impl CoreEventSink for NoopSink {
		fn emit(&self, _event_json: String) {}
	}

	fn projection_core(root: &tempfile::TempDir) -> Core {
		let cfg = CoreConfig {
			device_id: "dev-health-store".to_string(),
			device_name: "health-store".to_string(),
			account_uid: "acct-health-store".to_string(),
			account_password: "test_password".to_string(),
			data_dir: root.path().join("data").to_string_lossy().into_owned(),
			cache_dir: root.path().join("cache").to_string_lossy().into_owned(),
			app_config: AppConfig::default(),
			disable_network: true,
		};
		Core::try_init(cfg, Arc::new(NoopSink)).expect("Core must initialize")
	}

	/// 构造“队列满导致可丢命令被丢弃”，断言 `status().health` 的两个读数。
	///
	/// # 为什么这里的断言是“区间/存在性”，不是精确值
	///
	/// 本用例跑在**真实 Core** 上，而 Core 自带后台维护线程（`cb-durability-sync`
	/// 启动即发一条 `SelectDurabilityPending`，此后每 30 s / 60 s 各一轮）。并行跑
	/// 全量测试时，这些命令可能恰好在“gate 已占住写线程、填充还没顶满”的窗口里抢走
	/// 一两个槽位，也可能在满队列期间被并发的可丢类命令多计一次 `dropped`——用
	/// “恰好 256 条 / 恰好丢 1 条”断言就会随调度翻。
	///
	/// 这里锁的是**契约**：`queues.store_cmd` 能看到队列深度（数值，不是省略/null）
	/// 且与投递口读数一致；`dropped.store` 至少能看到本轮那次丢弃，并且只增不减。
	/// “恰好 256 条容量”的精确契约由
	/// [`crate::planes::store::tests::full_queue_drops_droppable_command_and_updates_metrics`]
	/// 在独占执行体的 Store 上锁（那里没有第二个生产者，是确定性的）。
	///
	/// # 确定性来自哪里
	///
	/// 1. gate 是**我们自己控制的 channel**：闭包进入写线程后阻塞，`entered_rx` 收到
	///    信号即证明“写线程被占住”已经发生，不靠“容量恰好打满”猜时序；
	/// 2. 填充以 `try_send` 命中 `Full` 为终止条件（见
	///    [`crate::planes::store::StoreHandle::fill_queue_until_full_for_test`]），
	///    所以“队列此刻确实满”是确定性状态，与后台线程抢了几个槽位无关；
	/// 3. 排空用**可靠写屏障**（同一个队列里排队、等回复），不轮询、不 sleep。
	#[test]
	fn full_store_queue_is_projected_into_status_health() {
		let root = tempfile::tempdir().expect("tempdir");
		let core = projection_core(&root);
		let store = core.inner.store().clone();

		// 1. 确定性 gate：闭包阻塞在 channel 上，写线程不再消费队列。
		let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
		let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
		let gate_store = store.clone();
		let gate = std::thread::spawn(move || {
			let _ = gate_store.run_write(move |_store| {
				let _ = entered_tx.send(());
				let _ = release_rx.recv();
				Ok(())
			});
		});
		entered_rx
			.recv_timeout(Duration::from_secs(10))
			.expect("gate 命令必须进入 cb-store 写线程");

		// 2. 顶到满：以 `try_send` 命中 `Full` 为终止条件，“队列已满”是确定性状态。
		//    返回条数只做存在性断言——后台维护线程可能已经占走了一两条槽位。
		let filled = store.fill_queue_until_full_for_test();
		assert!(
			filled >= 1,
			"gate 占住写线程后必须能入队至少一条（实际 {filled}）"
		);
		let depth_when_full = store.queue_depth();
		assert!(
			depth_when_full >= 1,
			"队列必须已被顶满（深度 {depth_when_full}）"
		);

		// 3. 可丢/维护类（生产调用点：`reconcile_cache_presence` 的写回）：满 → 丢弃。
		let dropped = store
			.run_write_droppable(|_store| Ok(0_usize))
			.expect("可丢类在满队列时返回 Ok(None)，不是错误");
		assert_eq!(dropped, None, "满队列必须走丢弃路径（try_send 命中 Full）");

		// 4. 投影：`status().health` 必须给出同一份快照（数值，不是省略/null）。
		//    gate 仍占住写线程、队列仍是满的，所以深度在两次读之间不会变。
		let health = core
			.status()
			.expect("status")
			.get("health")
			.cloned()
			.expect("status().health");
		let projected_depth = health["queues"]["store_cmd"]
			.as_u64()
			.expect("queues.store_cmd 必须是数值（不得省略/null）");
		assert!(
			projected_depth >= 1,
			"满队列深度必须投影到 queues.store_cmd（实际 {projected_depth}）"
		);
		assert_eq!(
			projected_depth, depth_when_full as u64,
			"投影必须与投递口读数一致（gate 仍占住写线程时深度不应漂移）"
		);
		let dropped_store = health["dropped"]["store"]
			.as_u64()
			.expect("dropped.store 必须是数值（不得省略/null）");
		assert!(
			dropped_store >= 1,
			"满队列丢弃必须计入 dropped.store（实际 {dropped_store}）"
		);

		// 5. 放行 + 排空屏障：可靠写在同一个队列里排队并等回复，回复到达即证明此前
		//    入队的命令都已执行完（含后台维护线程可能插进来的那条），所以不需要
		//    “轮询到深度 0”这种时序假设。
		release_tx.send(()).expect("gate 闭包必须仍在等放行");
		gate.join().expect("gate 线程不得 panic");
		store.run_write(|_store| Ok(())).expect("排空屏障");

		let drained = core
			.status()
			.expect("status")
			.get("health")
			.cloned()
			.expect("status().health");
		assert_eq!(
			drained["queues"]["store_cmd"].as_u64(),
			Some(0),
			"排空后深度必须是可读的 0（不同于 null）"
		);
		let drained_dropped = drained["dropped"]["store"]
			.as_u64()
			.expect("dropped.store 必须是数值（不得省略/null）");
		assert!(
			drained_dropped >= dropped_store,
			"drop 计数只增不减（{drained_dropped} < {dropped_store}）"
		);
		assert!(
			store.dropped_commands() >= dropped_store,
			"投递口快照也只增不减（{} < {dropped_store}）",
			store.dropped_commands()
		);

		core.shutdown();
	}
}
