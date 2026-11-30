// 从 `api/mod.rs` 搬来（纯移动，断言零变更）。
use std::sync::Arc;

use crate::api::{AppConfig, Core, CoreConfig, CoreEventSink};
use crate::clipboard::ClipboardSnapshot;
use crate::util::now_ms;

/// 统计接口回归：`stats.db` 已移除，三个查询必须从现存数据现算出真实内容。
#[cfg(test)]
mod stats_reporting_tests {
	use super::*;

	struct NoopSink;
	impl CoreEventSink for NoopSink {
		fn emit(&self, _event_json: String) {}
	}

	#[test]
	fn computed_stats_are_non_empty_and_no_stats_db_is_created() {
		let root = tempfile::tempdir().unwrap();
		let data_dir = root.path().join("data");
		std::fs::create_dir_all(&data_dir).unwrap();
		// 模拟旧版本遗留文件：启动时应被尽力删除。
		std::fs::write(data_dir.join("stats.db"), b"legacy").unwrap();

		let cfg = CoreConfig {
			device_id: "dev-stats".to_string(),
			device_name: "dev".to_string(),
			account_uid: "acct-stats".to_string(),
			account_password: "test_password".to_string(),
			data_dir: data_dir.to_string_lossy().into_owned(),
			cache_dir: root.path().join("cache").to_string_lossy().into_owned(),
			app_config: AppConfig::default(),
			disable_network: true,
		};
		let core = Core::init(cfg, Arc::new(NoopSink));

		let ts = now_ms();
		core.ingest_local_copy_blocking(ClipboardSnapshot::Text {
			text_utf8: "stats item one".to_string(),
			ts_ms: ts,
		})
		.unwrap();
		core.ingest_local_copy_blocking(ClipboardSnapshot::Text {
			text_utf8: "stats item two".to_string(),
			ts_ms: ts,
		})
		.unwrap();

		// cache_stats：当前占用非零，series 结构化且为累计字节。
		let cache = core.query_cache_stats(0, 0, 10).unwrap();
		assert!(
			cache["current_cache_bytes"].as_i64().unwrap() > 0,
			"ingest 之后 current_cache_bytes 必须大于 0"
		);
		let cache_series = cache["series"].as_array().unwrap();
		assert!(!cache_series.is_empty(), "cache series 不应为空");
		assert!(
			cache_series
				.iter()
				.all(|p| p["ts_ms"].is_i64() && p["cache_bytes"].as_i64().is_some_and(|b| b > 0)),
			"cache series 每个点都必须带 ts_ms 与正的 cache_bytes"
		);

		// activity_stats：两次 text ingest 的计数必须能对上。
		let activity = core.query_activity_stats(0, 0, 60).unwrap();
		let activity_series = activity["series"].as_array().unwrap();
		assert!(!activity_series.is_empty(), "activity series 不应为空");
		let text_total: i64 = activity_series
			.iter()
			.map(|p| p["text_count"].as_i64().unwrap())
			.sum();
		assert_eq!(text_total, 2);
		assert!(activity_series
			.iter()
			.all(|p| p["image_count"].is_i64() && p["files_count"].is_i64()));

		// net_stats：没有字节计数器，字段按契约给 0（不伪造趋势）。
		let net = core.query_net_stats(0, 0, 10).unwrap();
		let net_series = net["series"].as_array().unwrap();
		assert!(!net_series.is_empty(), "net series 应返回显式 0 点");
		assert_eq!(net_series[0]["bytes_sent"].as_i64(), Some(0));
		assert_eq!(net_series[0]["bytes_recv"].as_i64(), Some(0));

		// stats.db 不应再被创建，旧的也应被删除。
		assert!(!data_dir.join("stats.db").exists(), "stats.db 不应存在");
		assert!(!data_dir.join("stats.db-wal").exists());
		assert!(!data_dir.join("stats.db-shm").exists());

		core.shutdown();
	}
}
