// H3：init 失败回滚的回归测试（覆盖 logs.open / store.open / cas.init 三条失败路径与回滚收敛）。
//
// 三个用例共用同一条不变量：`Core::try_init` 失败时**以 Err 返回**（不 panic），
// 并且在返回前按逆序收敛已建立的执行体 —— 证据是 `InitError::rollback()` 里
// 出现的动作名（引擎实际执行过），以及失败后同一路径可以立刻重试成功。
use std::path::Path;
use std::sync::Arc;

use crate::api::{AppConfig, Core, CoreConfig, CoreEventSink, InitError};

mod init_rollback_tests {
	use super::*;
	use std::sync::atomic::{AtomicUsize, Ordering};
	use std::time::Duration;

	struct NoopSink;
	impl CoreEventSink for NoopSink {
		fn emit(&self, _event_json: String) {}
	}

	/// 计数 sink：验证 init 失败返回后**不再有任何事件回调**（event pump 已 join）。
	struct CountingSink {
		events: Arc<AtomicUsize>,
	}
	impl CoreEventSink for CountingSink {
		fn emit(&self, _event_json: String) {
			self.events.fetch_add(1, Ordering::AcqRel);
		}
	}

	fn cfg(data_dir: &Path, cache_dir: &Path) -> CoreConfig {
		CoreConfig {
			device_id: "dev-init-rollback".to_string(),
			device_name: "dev".to_string(),
			account_uid: "acct-init-rollback".to_string(),
			account_password: "test_password".to_string(),
			data_dir: data_dir.to_string_lossy().into_owned(),
			cache_dir: cache_dir.to_string_lossy().into_owned(),
			app_config: AppConfig::default(),
			disable_network: true,
		}
	}

	/// 断言 init **返回 Err 而不是 panic**（Ok 说明测试前提失效，先收敛再失败）。
	fn expect_init_error(cfg: CoreConfig) -> InitError {
		expect_init_error_with(cfg, Arc::new(NoopSink))
	}

	fn expect_init_error_with(cfg: CoreConfig, sink: Arc<dyn CoreEventSink>) -> InitError {
		match Core::try_init(cfg, sink) {
			Ok(core) => {
				core.shutdown();
				drop(core);
				panic!("try_init must fail for an unusable path");
			}
			Err(error) => error,
		}
	}

	/// 断言回滚动作名按**建立顺序的逆序**出现。
	fn assert_rollback_covers(rollback: &[String], expected: &[&str]) {
		let positions: Vec<usize> = expected
			.iter()
			.map(|name| {
				rollback
					.iter()
					.position(|done| done.starts_with(name))
					.unwrap_or_else(|| panic!("回滚必须覆盖 {name}，实际执行: {rollback:?}"))
			})
			.collect();
		assert!(
			positions.windows(2).all(|pair| pair[0] < pair[1]),
			"回滚必须逆序（后建立的执行体先撤销）：{rollback:?}"
		);
	}

	/// ①：路径不可用 → `Err`（step=`logs.open`），不是 panic；修好路径后立即可用。
	#[test]
	fn try_init_returns_err_instead_of_panicking_when_data_dir_is_unusable() {
		let root = tempfile::tempdir().unwrap();
		// data_dir 指向普通文件：LogStore::open 必然失败（跨平台确定，不依赖权限模型）。
		let unusable_data_dir = root.path().join("data-is-a-file");
		std::fs::write(&unusable_data_dir, b"not a directory").unwrap();

		let error = expect_init_error(cfg(&unusable_data_dir, &root.path().join("cache")));
		assert_eq!(error.step(), "logs.open");
		assert!(
			error.rollback().is_empty(),
			"尚未建立任何执行体，不应有回滚动作: {:?}",
			error.rollback()
		);
		assert!(error.to_string().contains("logs.open"));

		// 同一进程、同一 root：换合法 data_dir 后重试必须成功。
		let data_dir = root.path().join("data");
		let core = Core::try_init(
			cfg(&data_dir, &root.path().join("cache")),
			Arc::new(NoopSink),
		)
		.expect("retry after fixing data_dir");
		core.shutdown();
		drop(core);
	}

	/// ②+③：CAS 组失败（log writer / store host / event pump / runtime 已建立）→
	/// 全部逆序回滚；**连续失败 3 次后仍能成功一次**，且失败不留文件句柄。
	#[test]
	fn cas_init_failure_rolls_back_started_executors_and_stays_retryable() {
		let root = tempfile::tempdir().unwrap();
		let data_dir = root.path().join("data");
		let cache_file = root.path().join("cache-is-a-file");
		std::fs::write(&cache_file, b"not a directory").unwrap();

		for attempt in 1..=3 {
			let events = Arc::new(AtomicUsize::new(0));
			let sink: Arc<dyn CoreEventSink> = Arc::new(CountingSink {
				events: Arc::clone(&events),
			});
			let error = expect_init_error_with(cfg(&data_dir, &cache_file), sink);
			assert_eq!(error.step(), "cas.init", "attempt {attempt}");
			// 返回后不得再有回调：event pump 已被回滚动作 close + join。
			let delivered = events.load(Ordering::Acquire);
			std::thread::sleep(Duration::from_millis(50));
			assert_eq!(
				events.load(Ordering::Acquire),
				delivered,
				"attempt {attempt}: init 失败返回后事件泵必须已退出（不再回调壳）"
			);
			// 建立顺序：log writer → event pump → runtime → store host；
			// 回滚顺序必须是 store host → runtime → event pump → log writer。
			assert_rollback_covers(
				error.rollback(),
				&[
					"init-rollback.store-host",
					"init-rollback.runtime",
					"init-rollback.event-pump",
					"init-rollback.log-writer",
				],
			);
			assert!(
				error
					.rollback()
					.iter()
					.all(|done| !done.ends_with("FAILED") && !done.ends_with("TIMEOUT")),
				"attempt {attempt}: 回滚动作必须都按期完成: {:?}",
				error.rollback()
			);
		}

		// 资源真的释放了：Windows 上若 cb-store / cb-log-writer 仍持有 sqlite 文件，
		// 这里会因“文件被占用”失败；能整体删除即证明线程与写连接都已 join。
		std::fs::remove_dir_all(&data_dir)
			.expect("init 失败后 data_dir 必须可整体回收（没有残留执行体持有文件）");

		// ③：连续失败 3 次后仍能成功一次。
		let core = Core::try_init(
			cfg(&data_dir, &root.path().join("cache")),
			Arc::new(NoopSink),
		)
		.expect("success after three consecutive init failures");
		core.shutdown();
		drop(core);
	}

	/// ② 的另一半：store 组失败但 CAS 已建立 → 回滚必须覆盖 CAS/durability worker。
	#[test]
	fn store_open_failure_rolls_back_cas_durability_worker() {
		let root = tempfile::tempdir().unwrap();
		let data_dir = root.path().join("data");
		std::fs::create_dir_all(&data_dir).unwrap();
		// `core.db` 占位成目录：logs.db 能建（log executor 起来），
		// core.db 打不开 → store 组失败，而 CAS 组会成功。
		std::fs::create_dir_all(data_dir.join("core.db")).unwrap();
		let cache_dir = root.path().join("cache");

		let error = expect_init_error(cfg(&data_dir, &cache_dir));
		assert_eq!(error.step(), "store.open");
		assert_rollback_covers(
			error.rollback(),
			&[
				"init-rollback.cas-durability",
				"init-rollback.runtime",
				"init-rollback.event-pump",
				"init-rollback.log-writer",
			],
		);
		assert!(
			error
				.rollback()
				.iter()
				.all(|done| !done.starts_with("init-rollback.store-host")),
			"store host 从未建立，不应出现它的回滚动作: {:?}",
			error.rollback()
		);

		// 修好 core.db（删掉占位目录）后立即可重试成功。
		std::fs::remove_dir_all(data_dir.join("core.db")).unwrap();
		let core = Core::try_init(cfg(&data_dir, &cache_dir), Arc::new(NoopSink))
			.expect("success after store.open failure");
		core.shutdown();
		drop(core);
	}

	/// L2 回归：log writer 的回滚动作 deadline 仍是 5s，但**内部 join 必须更短**
	/// （回滚是有界尽力，可放弃）。内部 join 若复用 `LOG_SINK_JOIN_TIMEOUT`（10s > 5s），
	/// 动作会在自己的 deadline 处被引擎放弃，而内部 join 还挂在 10s 上限上。
	#[test]
	fn log_writer_rollback_joins_within_its_action_deadline() {
		use crate::api::init::log_executor_rollback;
		use crate::logs::LogStore;
		use crate::planes::log::{LogExecutor, SharedStore};
		use crate::runtime::budget;
		use crate::runtime::shutdown::{run_rollback, PhaseStatus};
		use std::sync::Mutex;

		let dir = tempfile::tempdir().unwrap();
		let store: SharedStore = Arc::new(Mutex::new(LogStore::open(dir.path()).unwrap()));
		let executor = LogExecutor::spawn(Arc::clone(&store));

		let action = log_executor_rollback(executor.clone());
		assert_eq!(
			action.deadline,
			budget::SHUTDOWN_DRAIN_STORE_DEADLINE,
			"回滚动作 deadline 保持 5s"
		);
		assert!(
			budget::INIT_ROLLBACK_LOG_JOIN_TIMEOUT < action.deadline,
			"内部 join 必须小于动作 deadline，否则回滚失去上界"
		);

		let outcomes = run_rollback(vec![action]);
		assert_eq!(outcomes[0].status, PhaseStatus::Ok);
		assert!(
			outcomes[0].elapsed_ms < budget::INIT_ROLLBACK_LOG_JOIN_TIMEOUT.as_millis() as u64,
			"健康 writer 必须远早于 join 上限退出"
		);
		let _ = executor.shutdown(std::time::Duration::from_secs(1));
	}
}
