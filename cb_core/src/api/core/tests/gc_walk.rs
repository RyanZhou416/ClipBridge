// 从 `api/mod.rs` 搬来（纯移动，断言零变更）。
use std::sync::Arc;

use crate::api::{AppConfig, Core, CoreConfig, CoreEventSink};
use crate::clipboard::ClipboardSnapshot;
use crate::util::now_ms;

/// 性能回归：摄入不再为每次拷贝做 O(缓存文件数) 的 CAS 整树遍历，
/// 但“超过上限必须驱逐”的语义不能丢。
#[cfg(test)]
mod ingest_gc_walk_regression {
	use super::*;

	struct NoopSink;
	impl CoreEventSink for NoopSink {
		fn emit(&self, _event_json: String) {}
	}

	fn make_core(root: &std::path::Path, gc_cas_max_bytes: i64) -> Core {
		let cfg = CoreConfig {
			device_id: "dev-ingest-gc-walk".to_string(),
			device_name: "dev".to_string(),
			account_uid: "acct-ingest-gc-walk".to_string(),
			account_password: "test_password".to_string(),
			data_dir: root.join("data").to_string_lossy().into_owned(),
			cache_dir: root.join("cache").to_string_lossy().into_owned(),
			app_config: AppConfig {
				gc_history_max_items: 50_000,
				gc_cas_max_bytes,
				..Default::default()
			},
			disable_network: true,
		};
		Core::try_init(cfg, Arc::new(NoopSink)).expect("Core must initialize")
	}

	fn full_walk_count(core: &Core) -> usize {
		core.inner
			.gc_cas_full_walks()
			.load(std::sync::atomic::Ordering::Relaxed)
	}

	/// 缓存远低于上限时，N 次摄入不应触发任何一次 CAS 整树遍历。
	#[test]
	fn ingest_under_limit_skips_full_cas_walk() {
		let root = tempfile::tempdir().unwrap();
		// 1 GiB 上限；20 条 ~120 B 文本的账面占用远低于 90% 阈值。
		let core = make_core(root.path(), 1024 * 1024 * 1024);
		let walks_after_init = full_walk_count(&core);

		for i in 0..20usize {
			core.ingest_local_copy_blocking(ClipboardSnapshot::Text {
				text_utf8: format!("gc-walk-under-limit {i:02} {}", "x".repeat(100)),
				ts_ms: now_ms() + i as i64,
			})
			.unwrap();
		}

		let present_bytes = core
			.inner
			.store()
			.run_write(|s| s.sum_present_bytes())
			.unwrap();
		assert!(present_bytes > 0, "ingest 之后缓存账面占用必须非零");
		assert_eq!(
			full_walk_count(&core),
			walks_after_init,
			"缓存远低于上限时 ingest 不应触发 run_gc 的整树遍历"
		);

		core.shutdown();
	}

	/// 上限很小、账面占用跨过 90% 阈值时，完整核算 + LRU 驱逐必须照常发生。
	#[test]
	fn tiny_cap_still_evicts_when_exceeded() {
		let root = tempfile::tempdir().unwrap();
		// 50 B 上限：第二条 40 B 内容摄入后账面 80 B >= 45 B（90%），必须触发
		// 完整核算并驱逐 LRU，真实磁盘占用最终回到上限以内。
		let core = make_core(root.path(), 50);
		// 本用例验证的是“超限必须做完整核算并驱逐”，与隐式 GC 的时间节流正交：
		// 隐式 GC 默认 1 s 才跑一次，第二条内容的摄入会被跳过，所以这里显式
		// 关掉节流，保留旧前提（每次 ingest 都结算一次维护窗口）。
		core.probe_set_gc_after_ingest_interval_ms(0);
		let walks_after_init = full_walk_count(&core);

		let b1 = vec![1u8; 40];
		let b2 = vec![2u8; 40];
		let sha1 = crate::util::sha256_hex(&b1);
		let sha2 = crate::util::sha256_hex(&b2);

		core.ingest_local_copy_blocking(ClipboardSnapshot::Image {
			bytes: b1,
			mime: "image/png".to_string(),
			ts_ms: now_ms(),
		})
		.unwrap();
		core.ingest_local_copy_blocking(ClipboardSnapshot::Image {
			bytes: b2,
			mime: "image/png".to_string(),
			ts_ms: now_ms() + 1,
		})
		.unwrap();

		assert!(
			full_walk_count(&core) > walks_after_init,
			"接近/超过上限时 run_gc 必须做完整账实核算"
		);

		let real = core.inner.cas().total_size_bytes().unwrap();
		assert!(
			real <= 50,
			"驱逐后真实磁盘占用必须回到上限内，实际 {real} B"
		);

		// LRU 时间戳可能同毫秒，具体驱逐哪一条由 sha 兜底排序决定：只断言
		// 恰好留下一条，且 content_cache 的 present 与磁盘上的 blob 一致。
		let sha1_q = sha1.clone();
		let sha2_q = sha2.clone();
		let present = {
			let store = core.inner.store();
			(
				store
					.run_write(move |s| s.get_cache_present(&sha1_q))
					.unwrap(),
				store
					.run_write(move |s| s.get_cache_present(&sha2_q))
					.unwrap(),
			)
		};
		assert_eq!(
			usize::from(present.0) + usize::from(present.1),
			1,
			"超限时必须驱逐到只剩一条 present"
		);
		assert_eq!(
			core.inner.cas().blob_exists(&sha1),
			present.0,
			"sha1 的 present 必须与磁盘一致"
		);
		assert_eq!(
			core.inner.cas().blob_exists(&sha2),
			present.1,
			"sha2 的 present 必须与磁盘一致"
		);

		core.shutdown();
	}
}
