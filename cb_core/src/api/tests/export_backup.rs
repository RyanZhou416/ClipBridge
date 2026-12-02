// cb_core/src/api/tests/export_backup.rs
//
// 备份导出（单向）与 F3 恢复（pre-init 覆盖式）的端到端测试：
// - 空/缺失目标目录可以导出，产出的 core.db / logs.db 可被 SQLite 正常打开；
// - 导出的行数与源库一致，manifest.json 字段完整；
// - 非空目标目录被拒绝；
// - include_content=true 会复制 CAS blob（且不复制 cache/tmp）；
// - 中途失败时 `<dest>.partial` 被清理，不会留下半个备份；
// - `restore_backup`：合法备份恢复到空目标后能真的 `cb_init` 且历史一致；
//   备份不完整 / schema 过新 → 拒绝且目标目录逐字节不变；非空目标要 `overwrite`；
//   目标库被占用 → `Busy`（`CORE_BUSY` 的 Core 侧来源）。

use super::common::*;
use crate::api::{
	export_test_hooks, restore_backup, AppConfig, Core, CoreConfig, CoreEventSink, RestoreReject,
	BACKUP_FORMAT,
};
use crate::clipboard::ClipboardSnapshot;
use crate::store::SCHEMA_VERSION;
use crate::util::now_ms;
use rusqlite::Connection;
use std::path::Path;
use std::sync::Arc;

fn count(path: &Path, table: &str) -> i64 {
	let conn = Connection::open(path).expect("open exported sqlite db");
	conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
		row.get(0)
	})
	.expect("count rows")
}

fn source_count(core: &crate::api::Core, table: &str) -> i64 {
	let sql = format!("SELECT COUNT(*) FROM {table}");
	core.inner
		.store()
		.run_write(move |store| {
			store
				.conn
				.query_row(&sql, [], |row| row.get::<_, i64>(0))
				.map_err(anyhow::Error::from)
		})
		.expect("count source rows")
}

fn partial_path(dest: &Path) -> std::path::PathBuf {
	dest.with_file_name(format!(
		"{}.partial",
		dest.file_name().unwrap().to_string_lossy()
	))
}

fn ingest_text(core: &crate::api::Core, text: &str) {
	core.ingest_local_copy_blocking(ClipboardSnapshot::Text {
		text_utf8: text.to_string(),
		ts_ms: now_ms(),
	})
	.expect("ingest text");
}

#[test]
fn export_to_empty_dir_creates_openable_snapshots_and_manifest() {
	let (core, dirs) = mk_core("export-backup-ok", 50_000, 1024 * 1024 * 1024);
	ingest_text(&core, "backup item one");
	ingest_text(&core, "backup item two");

	let dest = dirs.root.join("backup-ok");
	let info = core
		.export_backup(&dest, false)
		.expect("export into a missing directory");

	assert_eq!(info.dest, dest);
	assert_eq!(info.items, 2);
	assert_eq!(info.history, 2);
	assert!(info.core_db_bytes > 0, "core.db snapshot must not be empty");
	assert!(info.logs_db_bytes > 0, "logs.db snapshot must not be empty");
	assert_eq!(info.content_bytes, 0, "include_content=false copies no CAS");
	assert!(info.created_at_ms > 0);

	// 原子发布：最终目录存在，partial 不残留。
	assert!(dest.is_dir());
	assert!(!partial_path(&dest).exists());

	// 两个数据库都必须能被 SQLite 重新打开，且行数与源库一致。
	let exported_core = dest.join("core.db");
	let exported_logs = dest.join("logs.db");
	assert_eq!(count(&exported_core, "items"), source_count(&core, "items"));
	assert_eq!(
		count(&exported_core, "history"),
		source_count(&core, "history")
	);
	assert_eq!(
		count(&exported_core, "content_cache"),
		source_count(&core, "content_cache")
	);
	assert!(
		count(&exported_logs, "logs") > 0,
		"logs.db snapshot must contain the diagnostic log rows"
	);

	// manifest 必须自洽且能解析。
	let manifest: serde_json::Value =
		serde_json::from_slice(&std::fs::read(dest.join("manifest.json")).expect("read manifest"))
			.expect("manifest is valid JSON");
	assert_eq!(manifest["format"], BACKUP_FORMAT);
	assert_eq!(manifest["schema_version"], SCHEMA_VERSION);
	assert_eq!(manifest["app_version"], env!("CARGO_PKG_VERSION"));
	assert!(!manifest["include_content"].as_bool().unwrap());
	assert_eq!(manifest["created_at_ms"], info.created_at_ms);
	assert_eq!(manifest["counts"]["items"], 2);
	assert_eq!(manifest["counts"]["history"], 2);
	assert!(
		manifest["counts"]["logs"].as_i64().unwrap() > 0,
		"manifest must record the logs.db row count"
	);
	assert_eq!(
		count(&exported_logs, "logs"),
		manifest["counts"]["logs"].as_i64().unwrap()
	);
	assert_eq!(manifest["sizes"]["core_db_bytes"], info.core_db_bytes);
	assert_eq!(manifest["sizes"]["logs_db_bytes"], info.logs_db_bytes);
	assert_eq!(manifest["sizes"]["content_bytes"], 0);
	assert_eq!(
		manifest["sizes"]["total_bytes"],
		info.core_db_bytes + info.logs_db_bytes
	);

	// include_content=false 不应创建 cache/ 目录。
	assert!(!dest.join("cache").exists());

	core.shutdown();
}

#[test]
fn export_refuses_non_empty_destination() {
	let (core, dirs) = mk_core("export-backup-nonempty", 50_000, 1024 * 1024 * 1024);
	let dest = dirs.root.join("backup-nonempty");
	std::fs::create_dir_all(&dest).unwrap();
	std::fs::write(dest.join("keep.txt"), b"user data").unwrap();

	let error = core
		.export_backup(&dest, false)
		.expect_err("non-empty destination must be refused");
	assert!(
		error.to_string().contains("not empty"),
		"unexpected error: {error:#}"
	);

	// 用户文件原封不动，partial 也不存在。
	assert_eq!(std::fs::read(dest.join("keep.txt")).unwrap(), b"user data");
	assert!(!partial_path(&dest).exists());
	assert!(!dest.join("core.db").exists());

	core.shutdown();
}

#[test]
fn include_content_copies_cas_blobs_but_not_tmp() {
	let (core, dirs) = mk_core("export-backup-content", 50_000, 1024 * 1024 * 1024);
	let text = "content that must survive in the backup";
	let meta = core
		.ingest_local_copy_blocking(ClipboardSnapshot::Text {
			text_utf8: text.to_string(),
			ts_ms: now_ms(),
		})
		.expect("ingest text");
	let sha = meta.content.sha256.clone();
	let src_blob = core.inner.cas().blob_path(&sha).expect("blob path");
	assert!(src_blob.exists());

	let dest = dirs.root.join("backup-content");
	let info = core
		.export_backup(&dest, true)
		.expect("export with content");
	assert!(info.content_bytes > 0, "CAS bytes must be reported");

	let relative = src_blob
		.strip_prefix(core.inner.cas().cache_dir())
		.expect("blob lives under cache dir");
	let dst_blob = dest.join("cache").join(relative);
	assert!(dst_blob.exists(), "CAS blob must be copied");
	assert_eq!(
		std::fs::read(&dst_blob).unwrap(),
		std::fs::read(&src_blob).unwrap()
	);

	// cache/tmp 永远不复制。
	assert!(!dest.join("cache").join("tmp").exists());

	let manifest: serde_json::Value =
		serde_json::from_slice(&std::fs::read(dest.join("manifest.json")).expect("read manifest"))
			.expect("manifest is valid JSON");
	assert!(manifest["include_content"].as_bool().unwrap());
	assert!(manifest["sizes"]["content_bytes"].as_u64().unwrap() > 0);

	core.shutdown();
}

#[test]
fn failed_export_cleans_partial_directory() {
	let (core, dirs) = mk_core("export-backup-cleanup", 50_000, 1024 * 1024 * 1024);
	ingest_text(&core, "rollback me");
	let dest = dirs.root.join("backup-cleanup");

	export_test_hooks::set_fail_after_snapshot(true);
	let result = core.export_backup(&dest, false);
	export_test_hooks::set_fail_after_snapshot(false);

	let error = result.expect_err("injected failure must fail the export");
	assert!(
		error.to_string().contains("injected backup failure"),
		"unexpected error: {error:#}"
	);

	// 不能留下半备份：dest 与 `<dest>.partial` 都不存在。
	assert!(!dest.exists(), "failed export must not publish dest");
	assert!(!partial_path(&dest).exists(), "partial must be cleaned up");

	core.shutdown();
}

// ---------------------------------------------------------------------------
// F3：pre-init 覆盖式恢复（`restore_backup`）
// ---------------------------------------------------------------------------

struct NoopSink;
impl CoreEventSink for NoopSink {
	fn emit(&self, _event_json: String) {}
}

/// 造一份**内容完整**的备份：恢复要求 `cache/` 存在，因此必须 `include_content=true`。
fn make_content_backup(core: &Core, dest: &Path) {
	core.export_backup(dest, true)
		.expect("export backup with content");
}

/// 目标目录的逐字节快照（相对路径 → 内容；目录记为 `dir/`），用来断言
/// “拒绝时目标一动不动”。
fn dir_snapshot(root: &Path) -> Vec<(String, Vec<u8>)> {
	fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
		let Ok(entries) = std::fs::read_dir(dir) else {
			return;
		};
		for entry in entries.filter_map(Result::ok) {
			let path = entry.path();
			let rel = path
				.strip_prefix(root)
				.unwrap_or(&path)
				.to_string_lossy()
				.replace('\\', "/");
			if path.is_dir() {
				out.push((format!("{rel}/"), Vec::new()));
				walk(root, &path, out);
			} else {
				out.push((rel, std::fs::read(&path).unwrap_or_default()));
			}
		}
	}

	let mut out = Vec::new();
	walk(root, root, &mut out);
	out.sort();
	out
}

fn assert_incomplete(error: &anyhow::Error, needle: &str) {
	match error.downcast_ref::<RestoreReject>() {
		Some(RestoreReject::Incomplete(message)) => assert!(
			message.contains(needle),
			"unexpected reject message (want `{needle}`): {message}"
		),
		other => panic!("expected RestoreReject::Incomplete({needle}), got {other:?}: {error:#}"),
	}
}

fn assert_busy(error: &anyhow::Error) {
	match error.downcast_ref::<RestoreReject>() {
		Some(RestoreReject::Busy(message)) => assert!(
			message.contains("in use"),
			"unexpected busy message: {message}"
		),
		other => panic!("expected RestoreReject::Busy, got {other:?}: {error:#}"),
	}
}

/// 在给定目录上按 `mk_core` 的口径重新 `cb_init`（账号域必须与备份一致）。
fn init_on_dirs(data_dir: &Path, cache_dir: &Path) -> Core {
	let cfg = CoreConfig {
		device_id: "dev-1".to_string(),
		device_name: "dev1".to_string(),
		account_uid: "acct-uid-1".to_string(),
		account_password: "test_password".to_string(),
		data_dir: data_dir.to_string_lossy().into_owned(),
		cache_dir: cache_dir.to_string_lossy().into_owned(),
		app_config: AppConfig::default(),
		disable_network: true,
	};
	Core::try_init(cfg, Arc::new(NoopSink)).expect("restored core must initialize")
}

#[test]
fn restore_backup_round_trips_into_empty_target() {
	let (core, dirs) = mk_core("restore-roundtrip", 50_000, 1024 * 1024 * 1024);
	ingest_text(&core, "restore item one");
	ingest_text(&core, "restore item two");
	let source_items = core
		.list_history_page(None, None, 50, &crate::store::HistoryFilter::default())
		.expect("source history")["items"]
		.as_array()
		.map_or(0, Vec::len);
	assert_eq!(source_items, 2, "source must hold the two ingested items");

	let backup = dirs.root.join("backup-restore");
	make_content_backup(&core, &backup);
	core.shutdown();

	let target_data = dirs.root.join("restored-data");
	let target_cache = dirs.root.join("restored-cache");
	let info = restore_backup(&backup, &target_data, &target_cache, false)
		.expect("restore into an empty target must succeed");

	assert_eq!(info.data_dir, target_data);
	assert_eq!(info.cache_dir, target_cache);
	assert!(!info.replaced_existing, "空目标不得报告“替换了旧数据”");
	assert!(info.core_db_bytes > 0, "core.db 必须被换到目标");
	assert!(info.logs_db_bytes > 0, "logs.db 必须被换到目标");
	assert!(
		info.content_bytes > 0,
		"include_content=true 的备份必须带回 CAS"
	);
	assert!(target_data.join("core.db").is_file());
	assert!(target_data.join("logs.db").is_file());
	// staging 与旧目录都不残留：恢复只留下最终目录。
	assert!(!target_data
		.with_file_name("restored-data.restore-partial")
		.exists());
	assert!(!target_data
		.with_file_name("restored-data.restore-old")
		.exists());

	// 恢复出来的目录必须真的能被 cb_init 打开，且历史条数与备份一致。
	let restored = init_on_dirs(&target_data, &target_cache);
	let restored_items = restored
		.list_history_page(None, None, 50, &crate::store::HistoryFilter::default())
		.expect("restored history")["items"]
		.as_array()
		.map_or(0, Vec::len);
	assert_eq!(
		restored_items, source_items,
		"恢复后的历史条数必须与备份一致"
	);
	restored.shutdown();
}

#[test]
fn restore_backup_rejects_incomplete_backup_without_touching_target() {
	let (core, dirs) = mk_core("restore-incomplete", 50_000, 1024 * 1024 * 1024);
	ingest_text(&core, "incomplete guard");
	let backup = dirs.root.join("backup-incomplete");
	make_content_backup(&core, &backup);
	core.shutdown();

	// 目标：已有数据 + `overwrite=true`，确保拒绝原因只可能是“备份不完整”。
	let target_data = dirs.root.join("target-guarded");
	let target_cache = dirs.root.join("target-guarded-cache");
	std::fs::create_dir_all(&target_data).unwrap();
	std::fs::write(target_data.join("keep.txt"), b"untouched").unwrap();
	let before = dir_snapshot(&target_data);

	// (a) 备份缺 core.db。
	let missing_core = dirs.root.join("backup-missing-core");
	crate::api::copy_tree(&backup, &missing_core).expect("copy backup");
	std::fs::remove_file(missing_core.join("core.db")).unwrap();
	let error = restore_backup(&missing_core, &target_data, &target_cache, true)
		.expect_err("a backup without core.db must be refused");
	assert_incomplete(&error, "missing core.db");
	assert_eq!(
		dir_snapshot(&target_data),
		before,
		"备份不完整时目标目录必须逐字节不变"
	);

	// (b) `cache` 存在但不是目录（被破坏的备份）。注意：**缺** `cache/` 是合法的
	// 元数据-only 备份（`include_content=false`），由
	// `restore_backup_restores_metadata_only_backup_and_reconciles_present` 覆盖。
	let broken_cache = dirs.root.join("backup-broken-cache");
	crate::api::copy_tree(&backup, &broken_cache).expect("copy backup");
	std::fs::remove_dir_all(broken_cache.join("cache")).unwrap();
	std::fs::write(
		broken_cache.join("cache"),
		b"cache is a file, not a directory",
	)
	.unwrap();
	let error = restore_backup(&broken_cache, &target_data, &target_cache, true)
		.expect_err("a file named cache must be refused");
	assert_incomplete(&error, "cache is not a directory");
	assert_eq!(dir_snapshot(&target_data), before, "同上：目标零改动");

	// (c) core.db 的 user_version 高于本版本支持的 schema（“新 Core 的备份”）。
	let newer_schema = dirs.root.join("backup-newer-schema");
	crate::api::copy_tree(&backup, &newer_schema).expect("copy backup");
	let conn = Connection::open(newer_schema.join("core.db")).expect("open backup core.db");
	conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
		.expect("bump user_version");
	drop(conn);
	let error = restore_backup(&newer_schema, &target_data, &target_cache, true)
		.expect_err("a newer schema must be refused");
	assert_incomplete(&error, "user_version");
	assert_eq!(dir_snapshot(&target_data), before, "同上：目标零改动");
}

/// F3（产品决定）：**元数据-only 备份也必须可恢复**。
///
/// `include_content=false` 的备份只有 `core.db` + `logs.db`，**没有** `cache/` 内容镜像。
/// 这不叫“不完整”——“有元数据、无内容”（`content_cache.present=0`）本来就是合法状态，
/// 正文可以按需从对端重拉（`ContentGet` 链路）。恢复后即使库内还声称 `present=1`，
/// `cb_init` 的启动对账（`reconcile_cache_presence`）也会把它改回 0；本用例把这条链路
/// 端到端锁住：恢复成功 → `cb_init` 不崩 → 历史里条目在 → `present` 归零。
#[test]
fn restore_backup_restores_metadata_only_backup_and_reconciles_present() {
	let (core, dirs) = mk_core("restore-metadata-only", 50_000, 1024 * 1024 * 1024);
	let meta = core
		.ingest_local_copy_blocking(ClipboardSnapshot::Text {
			text_utf8: "metadata only payload".to_string(),
			ts_ms: now_ms(),
		})
		.expect("ingest text");
	let sha = meta.content.sha256.clone();

	// 元数据-only 备份：不复制 CAS，因此备份里没有 cache/ 目录。
	let backup = dirs.root.join("backup-metadata-only");
	let exported = core
		.export_backup(&backup, false)
		.expect("export a metadata-only backup");
	assert_eq!(exported.content_bytes, 0);
	assert!(
		!backup.join("cache").exists(),
		"include_content=false 不得产生 cache/ 目录"
	);
	core.shutdown();

	let target_data = dirs.root.join("restored-metadata-only-data");
	let target_cache = dirs.root.join("restored-metadata-only-cache");
	let restored = restore_backup(&backup, &target_data, &target_cache, false)
		.expect("a metadata-only backup must be restorable");
	assert_eq!(restored.content_bytes, 0, "没有内容镜像就没什么可合并");
	assert!(target_data.join("core.db").is_file());
	assert!(target_data.join("logs.db").is_file());

	// 恢复后的目录必须能真的 cb_init 起来（不崩），历史里仍然是那条条目。
	let reopened = init_on_dirs(&target_data, &target_cache);
	let page = reopened
		.list_history_page(None, None, 50, &crate::store::HistoryFilter::default())
		.expect("restored history");
	assert_eq!(
		page["items"].as_array().map(Vec::len),
		Some(1),
		"元数据必须先回来（正文后补）: {page}"
	);

	// blob 不在本机 → 启动对账必须把 present 改成 0（内容可从对端重拉）。
	let sha_q = sha.clone();
	let present = reopened
		.inner
		.store()
		.run_write(move |store| store.get_cache_present(&sha_q))
		.expect("read content_cache.present");
	assert!(
		!present,
		"blob 缺失时启动对账必须把 present 改成 0（有元数据、无内容是合法状态）"
	);
	reopened.shutdown();
}

#[test]
fn restore_backup_requires_overwrite_and_replaces_old_data() {
	let (core, dirs) = mk_core("restore-overwrite", 50_000, 1024 * 1024 * 1024);
	ingest_text(&core, "overwrite target");
	let backup = dirs.root.join("backup-overwrite");
	make_content_backup(&core, &backup);
	core.shutdown();

	// 目标“已有数据”：一个坏掉的旧 core.db + 用户文件。
	let target_data = dirs.root.join("target-replace");
	let target_cache = dirs.root.join("target-replace-cache");
	std::fs::create_dir_all(&target_data).unwrap();
	std::fs::write(target_data.join("stale.txt"), b"old data").unwrap();
	std::fs::write(target_data.join("core.db"), b"this is not a database").unwrap();

	let error = restore_backup(&backup, &target_data, &target_cache, false)
		.expect_err("a non-empty target without overwrite must be refused");
	assert_incomplete(&error, "overwrite");
	assert_eq!(
		std::fs::read(target_data.join("stale.txt")).unwrap(),
		b"old data",
		"被拒绝时旧数据必须原封不动"
	);
	assert_eq!(
		std::fs::read(target_data.join("core.db")).unwrap(),
		b"this is not a database",
		"被拒绝时旧 core.db 必须原封不动"
	);

	// 坏掉的旧 core.db 不该被当成“正在运行的 Core”（那正是要救的场景）：带
	// overwrite 时必须能恢复成功，并且旧数据被**整体替换**（不是叠加上去）。
	let info = restore_backup(&backup, &target_data, &target_cache, true)
		.expect("overwrite restore must succeed even if the old core.db is corrupt");
	assert!(info.replaced_existing, "替换已有数据时必须如实报告");
	assert!(
		!target_data.join("stale.txt").exists(),
		"旧文件必须随目录一起被替换（整目录替换，不是逐文件覆盖）"
	);
	assert_ne!(
		std::fs::read(target_data.join("core.db")).unwrap(),
		b"this is not a database",
		"目标 core.db 必须是备份里的库"
	);
	assert!(target_data.join("logs.db").is_file());

	let restored = init_on_dirs(&target_data, &target_cache);
	let restored_items = restored
		.list_history_page(None, None, 50, &crate::store::HistoryFilter::default())
		.expect("restored history")["items"]
		.as_array()
		.map_or(1, Vec::len);
	assert_eq!(restored_items, 1, "覆盖恢复后必须是备份里的那条历史");
	restored.shutdown();
}

#[test]
fn restore_backup_reports_busy_when_target_db_is_in_use() {
	let (core, dirs) = mk_core("restore-busy", 50_000, 1024 * 1024 * 1024);
	ingest_text(&core, "busy target");
	let backup = dirs.root.join("backup-busy");
	make_content_backup(&core, &backup);
	core.shutdown();

	let target_data = dirs.root.join("target-busy");
	let target_cache = dirs.root.join("target-busy-cache");
	restore_backup(&backup, &target_data, &target_cache, false).expect("first restore");

	// 模拟“Core 还在跑”：另一个连接持着 core.db 的写锁。
	let holder = Connection::open(target_data.join("core.db")).expect("open target core.db");
	holder
		.execute_batch("BEGIN IMMEDIATE")
		.expect("hold a write lock");
	let error = restore_backup(&backup, &target_data, &target_cache, true)
		.expect_err("a locked target must be refused");
	assert_busy(&error);
	holder.execute_batch("ROLLBACK").expect("release lock");
	drop(holder);

	// 锁释放后同一份备份必须能覆盖恢复成功（不是“被占用一次就永久坏掉”）。
	restore_backup(&backup, &target_data, &target_cache, true)
		.expect("restore after the lock is gone");
}
