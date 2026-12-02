// 从 `api/mod.rs` 搬来（纯移动，断言零变更）。
use std::sync::Arc;

use crate::api::{AppConfig, Core, CoreConfig, CoreEventSink};
use crate::clipboard::ClipboardSnapshot;
use crate::util::now_ms;

/// `clear_cache` 回归测试：清缓存只能清“内容”，不能把历史元数据一起藏起来。
#[cfg(test)]
mod clear_cache_regression {
	use super::*;

	struct NoopSink;
	impl CoreEventSink for NoopSink {
		fn emit(&self, _event_json: String) {}
	}

	/// 注入 `content_cache` 写回失败：SQLite 触发器让 `UPDATE content_cache` 直接 ABORT。
	///
	/// 与 `api/tests/gc.rs` 的 B8 注入同一手法：`clear_cache` 里**只有**
	/// `mark_all_cache_missing` 会写 `content_cache`，所以能精确地只让“写回 present”
	/// 这一步失败；读（`get_cache_present` / `get_cache_durable`）照常可用。
	fn inject_cache_write_back_failure(core: &Core, enable: bool) {
		let sql = if enable {
			r"CREATE TRIGGER b9_inject_cache_write_back BEFORE UPDATE ON content_cache
              BEGIN
                SELECT RAISE(ABORT, 'injected: content_cache write-back failure');
              END"
		} else {
			"DROP TRIGGER IF EXISTS b9_inject_cache_write_back"
		};
		core.inner
			.store()
			.run_write(move |store| {
				store.conn.execute_batch(sql)?;
				Ok(())
			})
			.expect("install/remove the content_cache write-back failure trigger");
	}

	fn cache_flags(core: &Core, sha: &str) -> (bool, bool) {
		let sha = sha.to_string();
		core.inner
			.store()
			.run_write(move |store| {
				Ok((
					store.get_cache_present(&sha)?,
					store.get_cache_durable(&sha)?,
				))
			})
			.expect("read content_cache present/durable")
	}

	/// B9 回归（`Core::clear_cache`）：必须先写回 `present=0/durable=0`，成功后才清空 blob。
	///
	/// 旧顺序「先 `cas.clear_all()`、后 `mark_all_cache_missing()`」：写回失败 → blob 全没、
	/// `present` 仍是 1（§4.5.1 不变量被破坏，且没有任何后续维护能修回来）。新顺序在同一
	/// 注入下**什么都不改**（blob 在、present=1、durable=1）并返回 `Err`，让调用方明确知道
	/// “这次没清、可以直接重试”。
	#[test]
	fn clear_cache_marks_missing_before_clearing_blobs() {
		let root = tempfile::tempdir().unwrap();
		let cfg = CoreConfig {
			device_id: "dev-clear-order".to_string(),
			device_name: "dev".to_string(),
			account_uid: "acct-clear-order".to_string(),
			account_password: "test_password".to_string(),
			data_dir: root.path().join("data").to_string_lossy().into_owned(),
			cache_dir: root.path().join("cache").to_string_lossy().into_owned(),
			app_config: AppConfig::default(),
			disable_network: true,
		};
		let core = Core::try_init(cfg, Arc::new(NoopSink)).expect("Core must initialize");

		let meta = core
			.ingest_local_copy_blocking(ClipboardSnapshot::Text {
				text_utf8: "clear_cache ordering must not lose content".to_string(),
				ts_ms: now_ms(),
			})
			.unwrap();
		let sha = meta.content.sha256.clone();
		assert!(core.inner.cas().blob_exists(&sha), "前置：blob 必须存在");
		assert_eq!(
			cache_flags(&core, &sha),
			(true, true),
			"前置：present/durable 必须都是 1"
		);

		// 1) 写回失败：命令返回 Err，磁盘与账面都不变（旧顺序会把 blob 全删掉）。
		inject_cache_write_back_failure(&core, true);
		let error = core
			.clear_cache()
			.expect_err("写回失败时 clear_cache 必须返回 Err（不得先清 blob）");
		assert!(
			format!("{error:#}").contains("injected:"),
			"错误必须来自注入的写回失败，实际: {error:#}"
		);
		assert!(
			core.inner.cas().blob_exists(&sha),
			"写回失败时不得清空 blob（旧顺序会先删光）"
		);
		assert_eq!(
			cache_flags(&core, &sha),
			(true, true),
			"写回失败时 present/durable 必须保持原值（这次什么都没写回）"
		);

		// 2) 解除注入后重跑：present/durable 归 0，blob 目录清空。
		inject_cache_write_back_failure(&core, false);
		core.clear_cache().expect("解除注入后 clear_cache 必须成功");
		assert!(
			!core.inner.cas().blob_exists(&sha),
			"成功后 blob 必须被清空"
		);
		assert_eq!(
			cache_flags(&core, &sha),
			(false, false),
			"成功后 present/durable 必须都为 0"
		);

		core.shutdown();
	}

	#[test]
	fn clear_cache_keeps_history_visible() {
		let root = tempfile::tempdir().unwrap();
		let cfg = CoreConfig {
			device_id: "dev-clear".to_string(),
			device_name: "dev".to_string(),
			account_uid: "acct-clear".to_string(),
			account_password: "test_password".to_string(),
			data_dir: root.path().join("data").to_string_lossy().into_owned(),
			cache_dir: root.path().join("cache").to_string_lossy().into_owned(),
			app_config: AppConfig::default(),
			disable_network: true,
		};
		let core = Core::try_init(cfg, Arc::new(NoopSink)).expect("Core must initialize");

		let meta = core
			.ingest_local_copy_blocking(ClipboardSnapshot::Text {
				text_utf8: "history must survive clear_cache".to_string(),
				ts_ms: now_ms(),
			})
			.unwrap();
		let sha = meta.content.sha256.clone();
		assert!(core.inner.cas().blob_exists(&sha));

		core.clear_cache().unwrap();

		// 内容确实清掉了
		assert!(!core.inner.cas().blob_exists(&sha));
		let sha_q = sha.clone();
		let present = core
			.inner
			.store()
			.run_write(move |s| s.get_cache_present(&sha_q))
			.unwrap();
		assert!(!present, "clear_cache 后 present 必须为 0");

		// 但历史/元数据查询必须仍能看到这条记录
		let list = core.list_history(10).unwrap();
		assert!(
			list.iter().any(|m| m.item_id == meta.item_id),
			"clear_cache 之后 list_history 不应丢失历史记录"
		);
		assert!(
			core.get_item_meta(&meta.item_id).unwrap().is_some(),
			"clear_cache 之后 get_item_meta 不应返回 None"
		);

		core.shutdown();
	}
}
