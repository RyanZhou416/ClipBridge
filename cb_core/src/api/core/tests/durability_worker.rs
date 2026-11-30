// 从 `api/mod.rs` 搬来（纯移动，断言零变更）。
use std::sync::{Arc, Mutex};

use crate::api::core::durability::{sweep_durability_pending, sync_pending_entry};
use crate::cas::Cas;
use crate::logs::{LogSink, LogStore};
use crate::planes::store::StoreHost;
use crate::store::{Store, StoreReader};

/// 后台 durability worker 的无 socket 测试。
///
/// 覆盖：`sync_pending_entry` 成功后把 durable 翻回 1；30 s sweep 只处理
/// `durable=0` 的行，且对“缓存键 ≠ blob 名”的 FileList 形态（候选解析）也能工作。
#[cfg(test)]
mod durability_worker_tests {
	use super::*;
	use crate::cas::PendingSync;

	fn temp_log_sink(dir: &std::path::Path) -> LogSink {
		let store = LogStore::open(dir).expect("open log store");
		LogSink::new(Arc::new(Mutex::new(store)))
	}

	fn insert_cache_row(store: &mut Store, sha: &str, present: bool, durable: bool) {
		// 测试夹具不引入 rusqlite 路径（D4）：值来自受控测试常量。
		store
			.conn
			.execute(
				&format!(
					r"INSERT INTO content_cache
                   (sha256_hex, total_bytes, present, durable, last_access_ts_ms, created_ts_ms)
                   VALUES ('{sha}', 16, {}, {}, 1, 1)",
					i32::from(present),
					i32::from(durable)
				),
				[],
			)
			.unwrap();
	}

	fn write_blob(cas: &Cas, sha: &str) {
		let path = cas.blob_path(sha).unwrap();
		std::fs::create_dir_all(path.parent().unwrap()).unwrap();
		std::fs::write(&path, b"durable-payload").unwrap();
	}

	/// t19 测试夹具：把裸 `Store` 装进 `cb-store` 执行体，返回命令面句柄与线程宿主。
	///
	/// 宿主必须活到测试结束（`_store_host`）：它是 channel 的最后一份发送端，
	/// 提前 drop 会让执行体线程退出，后续命令一律 `Closed`。
	fn test_store_handle(
		store: Store,
		dir: &std::path::Path,
	) -> (
		crate::planes::store::StoreHandle,
		crate::planes::store::StoreHost,
	) {
		let reader = Arc::new(StoreReader::open(dir));
		StoreHost::spawn(store, reader)
	}

	/// t36：`#[tokio::test]` 里断言 store 状态时，阻塞命令面必须走阻塞池
	/// （`StoreHandle` 的阻塞 API 禁止在 async task 内直接调用）。
	async fn in_blocking<T, F>(f: F) -> T
	where
		F: FnOnce() -> T + Send + 'static,
		T: Send + 'static,
	{
		tokio::task::spawn_blocking(f)
			.await
			.expect("blocking store task must not panic")
	}

	#[tokio::test]
	async fn sync_pending_entry_flips_durable_on_success() {
		let dir = tempfile::tempdir().unwrap();
		let cas = Cas::new(dir.path().join("cache")).unwrap();
		let sha = "a".repeat(64);
		write_blob(&cas, &sha);

		let mut store = Store::open(dir.path().join("data")).unwrap();
		insert_cache_row(&mut store, &sha, true, false);
		let (store, _store_host) = test_store_handle(store, dir.path());
		let log = temp_log_sink(dir.path());

		let ok = sync_pending_entry(
			&cas,
			&store,
			&log,
			&PendingSync {
				blob_sha256: sha.clone(),
				cache_sha256: sha.clone(),
			},
		)
		.await;
		assert!(ok, "同步成功必须返回 true");
		let sha_q = sha.clone();
		let store_q = store.clone();
		assert!(
			in_blocking(move || store_q.run_write(move |s| s.get_cache_durable(&sha_q)))
				.await
				.unwrap()
		);
		let store_q = store.clone();
		assert_eq!(
			in_blocking(move || store_q.run_write(|s| s.select_durability_pending(10)))
				.await
				.unwrap(),
			Vec::<String>::new()
		);
	}

	#[tokio::test]
	async fn sync_pending_entry_leaves_pending_when_blob_missing() {
		let dir = tempfile::tempdir().unwrap();
		let cas = Cas::new(dir.path().join("cache")).unwrap();
		let sha = "b".repeat(64);
		// 不创建 blob：sync_data 必须失败，durable 保持 0。
		let mut store = Store::open(dir.path().join("data")).unwrap();
		insert_cache_row(&mut store, &sha, true, false);
		let (store, _store_host) = test_store_handle(store, dir.path());
		let log = temp_log_sink(dir.path());

		let ok = sync_pending_entry(
			&cas,
			&store,
			&log,
			&PendingSync {
				blob_sha256: sha.clone(),
				cache_sha256: sha.clone(),
			},
		)
		.await;
		assert!(!ok);
		let sha_q = sha.clone();
		let store_q = store.clone();
		assert!(
			!in_blocking(move || store_q.run_write(move |s| s.get_cache_durable(&sha_q)))
				.await
				.unwrap()
		);
	}

	#[tokio::test]
	async fn sweep_syncs_only_pending_rows_and_resolves_file_list_blobs() {
		let dir = tempfile::tempdir().unwrap();
		let cas = Cas::new(dir.path().join("cache")).unwrap();

		let item_sha = "c".repeat(64); // content_cache 键（item content sha）
		let file_sha = "d".repeat(64); // FileList 实际 blob 名（单文件 sha）
		write_blob(&cas, &file_sha);

		let mut store = Store::open(dir.path().join("data")).unwrap();
		insert_cache_row(&mut store, &item_sha, true, false);
		// 已 durable 的行不能被 sweep 触碰。
		let done_sha = "e".repeat(64);
		write_blob(&cas, &done_sha);
		insert_cache_row(&mut store, &done_sha, true, true);
		// items 记录把缓存键映射到 FileList 的文件 sha。
		let files_json = format!(
			r#"[{{"file_id":"f1","rel_name":"a.bin","size_bytes":16,"sha256":"{file_sha}","local_path":null}}]"#
		);
		store
			.conn
			.execute(
				&format!(
					r"INSERT INTO items
                   (item_id, kind, owner_device_id, created_ts_ms, size_bytes, mime, sha256_hex, files_json)
                   VALUES ('item-1', 'file_list', 'dev-1', 1, 16, 'application/x-clipbridge-files', '{item_sha}', '{files_json}')"
				),
				[],
			)
			.unwrap();
		let (store, _store_host) = test_store_handle(store, dir.path());
		let log = temp_log_sink(dir.path());

		let synced = sweep_durability_pending(&cas, &store, &log).await;
		assert_eq!(synced, 1, "只有 durable=0 的行应被 sweep");
		let item_sha_q = item_sha.clone();
		let done_sha_q = done_sha.clone();
		let store_q = store.clone();
		assert!(
			in_blocking(move || store_q.run_write(move |s| s.get_cache_durable(&item_sha_q)))
				.await
				.unwrap()
		);
		let store_q = store.clone();
		assert!(
			in_blocking(move || store_q.run_write(move |s| s.get_cache_durable(&done_sha_q)))
				.await
				.unwrap()
		);
		let store_q = store.clone();
		assert_eq!(
			in_blocking(move || store_q.run_write(|s| s.select_durability_pending(10)))
				.await
				.unwrap(),
			Vec::<String>::new()
		);
	}
}
