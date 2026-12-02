// 从 `api/mod.rs` 搬来（纯移动，断言零变更）。
use std::sync::Arc;

use crate::api::{AppConfig, Core, CoreConfig, CoreEventSink};
use crate::logs::LogStore;
use crate::util::now_ms;

/// 关闭顺序回归：sink 中已入队的日志必须在 `Core::shutdown` 返回前落库。
#[cfg(test)]
mod log_sink_shutdown_tests {
	use super::*;

	struct NoopSink;
	impl CoreEventSink for NoopSink {
		fn emit(&self, _event_json: String) {}
	}

	#[test]
	fn shutdown_flushes_sink_queued_logs() {
		let root = tempfile::tempdir().unwrap();
		let data_dir = root.path().join("data");
		let cfg = CoreConfig {
			device_id: "dev-log-flush".to_string(),
			device_name: "dev".to_string(),
			account_uid: "acct-log-flush".to_string(),
			account_password: "test_password".to_string(),
			data_dir: data_dir.to_string_lossy().into_owned(),
			cache_dir: root.path().join("cache").to_string_lossy().into_owned(),
			app_config: AppConfig::default(),
			disable_network: true,
		};
		let core = Core::try_init(cfg, Arc::new(NoopSink)).expect("Core must initialize");

		let marker = format!("shutdown-flush-{}", now_ms());
		core.inner.log_sink().log_info(
			"Test",
			&format!("record queued before shutdown: {marker}"),
			Some(&format!("关闭前入队的记录: {marker}")),
		);
		assert_eq!(
			core.inner.log_sink().dropped_count(),
			0,
			"小批量入队不应触发丢弃"
		);

		// shutdown 内部会关闭队列、排空并 join writer；返回即代表已落库。
		core.shutdown();
		drop(core);

		// writer 已退出、连接已释放，重新打开日志库必须能看到该记录。
		let store = LogStore::open(&data_dir).unwrap();
		let entries = store.query_latest(0, Some(&marker), 10, None).unwrap();
		assert_eq!(entries.len(), 1, "shutdown 前入队的日志必须已落库");
		assert!(entries[0].message.contains(&marker));
	}
}
