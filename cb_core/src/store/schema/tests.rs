// cb_core/src/store/schema/tests.rs
//
// t18 机械拆分：从 store/schema.rs 的 `mod tests` 原样搬出的迁移/PRAGMA 测试（纯移动，零行为变更）。
// 共享夹具见 `test_fixtures`；断言逐字保留。

use super::test_fixtures::*;
use super::*;

use crate::store::test_util::*;

/// P3 核心用例：一个 v4 库（含行数据）打开后必须迁移到目标版本、开启
/// `auto_vacuum=INCREMENTAL`（2）并保留全部数据；再打开不会重复迁移或重建。
#[test]
fn v4_db_migrates_to_v5_sets_auto_vacuum_and_preserves_all_rows() {
	let dir = tempfile::tempdir().unwrap();
	create_v4_db(dir.path());

	let store = Store::open(dir.path()).unwrap();
	assert!(!store.rebuilt, "v4 -> v5 是迁移，不得 drop-and-rebuild");
	assert_eq!(user_version(&store.conn), SCHEMA_VERSION);
	assert_eq!(
		store
			.conn
			.pragma_query_value::<i64, _>(None, "auto_vacuum", |r| r.get(0))
			.unwrap(),
		2,
		"one-time VACUUM after the v4 -> v5 migration must enable INCREMENTAL"
	);
	assert!(index_exists(&store.conn, "idx_items_kind_created"));
	assert_eq!(count_rows(&store.conn, "items"), 2);
	assert_eq!(count_rows(&store.conn, "content_cache"), 2);
	assert_eq!(count_rows(&store.conn, "history"), 2);
	assert_eq!(count_rows(&store.conn, "trusted_peers"), 1);
	assert_eq!(count_rows(&store.conn, "peer_rules"), 1);
	// v4 -> v6：变更日志按 history_id 升序回填 2 条 insert。
	assert_eq!(count_rows(&store.conn, "history_changes"), 2);
	assert!(index_exists(&store.conn, "idx_history_changes_account_seq"));

	// 行内容（含 FileList 的 files_json 子文件 sha）必须原样保留。
	let (mime, files): (String, String) = store
		.conn
		.query_row(
			"SELECT mime, files_json FROM items WHERE item_id='item-v4-b'",
			[],
			|r| Ok((r.get(0)?, r.get(1)?)),
		)
		.unwrap();
	assert_eq!(mime, "application/x-clipbridge-filelist+json");
	assert!(
		files.contains("child-sha-v4"),
		"files_json must survive the VACUUM: {files}"
	);
	assert_eq!(
		store
			.conn
			.pragma_query_value::<i64, _>(None, "user_version", |r| r.get(0))
			.unwrap(),
		SCHEMA_VERSION
	);
	drop(store);

	// 第二次打开：目标版本已是最新，不得再 VACUUM/迁移；auto_vacuum 保持 2。
	let reopened = Store::open(dir.path()).unwrap();
	assert!(!reopened.rebuilt);
	assert_eq!(user_version(&reopened.conn), SCHEMA_VERSION);
	assert_eq!(
		reopened
			.conn
			.pragma_query_value::<i64, _>(None, "auto_vacuum", |r| r.get(0))
			.unwrap(),
		2
	);
	assert_eq!(count_rows(&reopened.conn, "items"), 2);
}

#[test]
fn fresh_db_is_at_target_version_with_all_tables_and_indices_and_auto_vacuum() {
	let dir = tempfile::tempdir().unwrap();
	let store = Store::open(dir.path()).unwrap();
	assert_eq!(SCHEMA_VERSION, 6);
	assert_eq!(user_version(&store.conn), SCHEMA_VERSION);
	// P3：新库在 journal_mode=WAL 之前设置 auto_vacuum，必须以 auto-vacuum
	// 结构创建（无需再 VACUUM）。
	assert_eq!(
		store
			.conn
			.pragma_query_value::<i64, _>(None, "auto_vacuum", |r| r.get(0))
			.unwrap(),
		2,
		"fresh db must be created in INCREMENTAL auto-vacuum mode"
	);
	for table in [
		"items",
		"history",
		"content_cache",
		"trusted_peers",
		"peer_rules",
		// v6：变更日志（DDL 在 `schema/changes.rs`，与 `SCHEMA_DDL` 分两段执行）。
		"history_changes",
	] {
		let exists: i64 = store
			.conn
			.query_row(
				"SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
				params![table],
				|r| r.get(0),
			)
			.unwrap();
		assert_eq!(exists, 1, "missing table {table}");
	}
	for index in [
		"idx_items_created",
		"idx_items_sha256",
		"idx_items_owner_created",
		"idx_items_kind_created",
		"idx_history_account_sort",
		"idx_history_item",
		"idx_history_account_item",
		"idx_cache_lru",
		"idx_cache_size",
		"idx_cache_durable",
		"idx_history_changes_account_seq",
	] {
		assert!(
			index_exists(&store.conn, index),
			"fresh db is missing index {index}"
		);
	}
}

/// P1 核心用例：一个 v3 库（每张表都有行）打开后必须**迁移**到目标版本，而不是重建；
/// 行数据、身份/策略表全部保留，新索引存在，且再打开不会重复迁移。
/// （v3 -> v4 建索引，v4 -> v5 开 auto_vacuum 并做一次性 VACUUM，v5 -> v6 建变更日志。）
#[test]
fn v3_db_migrates_to_target_version_and_preserves_all_rows() {
	let dir = tempfile::tempdir().unwrap();
	create_v3_db(dir.path());

	let store = Store::open(dir.path()).unwrap();
	assert!(
		!store.rebuilt,
		"v3 -> 目标版本是迁移，绝不能走 drop-and-rebuild"
	);
	assert_eq!(user_version(&store.conn), SCHEMA_VERSION);
	assert!(index_exists(&store.conn, "idx_items_kind_created"));
	// P3：迁移链经过 v4 -> v5，一次性 VACUUM 后必须是 INCREMENTAL。
	assert_eq!(
		store
			.conn
			.pragma_query_value::<i64, _>(None, "auto_vacuum", |r| r.get(0))
			.unwrap(),
		2,
		"v4 -> v5 migration must convert the db to INCREMENTAL auto-vacuum"
	);
	assert_eq!(count_rows(&store.conn, "items"), 2);
	assert_eq!(count_rows(&store.conn, "content_cache"), 2);
	assert_eq!(count_rows(&store.conn, "history"), 1);
	assert_eq!(count_rows(&store.conn, "trusted_peers"), 1);
	assert_eq!(count_rows(&store.conn, "peer_rules"), 1);

	// 保留的不只是行数：列内容也必须原样可读。
	let (mime, preview, files): (String, String, String) = store
		.conn
		.query_row(
			"SELECT mime, preview_json, files_json FROM items WHERE item_id='item-v3-a'",
			[],
			|r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
		)
		.unwrap();
	assert_eq!(mime, "text/plain");
	assert_eq!(preview, r#"{"text":"hello-v3"}"#);
	assert_eq!(files, "[]");
	drop(store);

	// 第二次打开：版本/指纹都匹配，不应再迁移或重建；auto_vacuum 保持 2。
	let reopened = Store::open(dir.path()).unwrap();
	assert!(!reopened.rebuilt);
	assert_eq!(user_version(&reopened.conn), SCHEMA_VERSION);
	assert_eq!(count_rows(&reopened.conn, "items"), 2);
	assert_eq!(
		reopened
			.conn
			.pragma_query_value::<i64, _>(None, "auto_vacuum", |r| r.get(0))
			.unwrap(),
		2
	);
}

/// P1 失败语义：迁移步骤报错时 `open` 返回 Err，事务回滚，库停留在旧版本且
/// 数据完好；清除注入后同一库可以正常迁移。
#[test]
fn failed_migration_returns_err_and_leaves_db_at_previous_version() {
	let dir = tempfile::tempdir().unwrap();
	create_v3_db(dir.path());

	test_hooks::set_fail_v4_migration(true);
	let result = Store::open(dir.path());
	test_hooks::set_fail_v4_migration(false);

	let err = result
		.err()
		.expect("migration failure must make Store::open fail");
	assert!(
		format!("{err:#}").contains("injected failure"),
		"unexpected error: {err:#}"
	);

	// 直接读原库：版本号仍为 3、行数据完好、失败步骤的索引已回滚。
	let conn = Connection::open(dir.path().join("core.db")).unwrap();
	assert_eq!(user_version(&conn), 3, "失败的迁移不得推进 user_version");
	assert_eq!(count_rows(&conn, "items"), 2);
	assert_eq!(count_rows(&conn, "trusted_peers"), 1);
	assert!(
		!index_exists(&conn, "idx_items_kind_created"),
		"失败步骤的 DDL 必须随事务回滚"
	);
	drop(conn);

	let store = Store::open(dir.path()).unwrap();
	assert!(!store.rebuilt);
	assert_eq!(user_version(&store.conn), SCHEMA_VERSION);
	assert!(index_exists(&store.conn, "idx_items_kind_created"));
	assert_eq!(count_rows(&store.conn, "items"), 2);
	assert_eq!(
		store
			.conn
			.pragma_query_value::<i64, _>(None, "auto_vacuum", |r| r.get(0))
			.unwrap(),
		2,
		"重试成功后同样要完成 v4 -> v5 的 auto-vacuum 转换"
	);
}

/// P1 降级保护：`user_version` 高于当前构建时返回清晰错误，绝不写库/清库。
#[test]
fn newer_schema_version_is_rejected_without_data_loss() {
	let dir = tempfile::tempdir().unwrap();
	{
		let store = Store::open(dir.path()).unwrap();
		store
			.conn
			.execute(
				r"INSERT INTO items
                       (item_id, kind, owner_device_id, created_ts_ms, size_bytes, mime, sha256_hex)
                       VALUES ('item-future', 'text', 'dev', 1, 1, 'text/plain', 'sha-future')",
				[],
			)
			.unwrap();
	}
	{
		let conn = Connection::open(dir.path().join("core.db")).unwrap();
		conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
			.unwrap();
	}

	let err = Store::open(dir.path())
		.err()
		.expect("newer schema version must be rejected");
	let msg = format!("{err:#}");
	assert!(
		msg.contains("newer than this build supports"),
		"error must explain the downgrade: {msg}"
	);
	assert!(
		msg.contains(&(SCHEMA_VERSION + 1).to_string()),
		"error must include the found version: {msg}"
	);

	let conn = Connection::open(dir.path().join("core.db")).unwrap();
	assert_eq!(
		user_version(&conn),
		SCHEMA_VERSION + 1,
		"不得改写更高版本号"
	);
	assert_eq!(count_rows(&conn, "items"), 1, "拒绝打开时不得清库");
}

/// P1 损坏兜底：版本号已是目标版本、但指纹（v4 索引）缺失时，仍按旧策略
/// drop-and-rebuild，而不是带着坏结构运行。
#[test]
fn target_version_fingerprint_mismatch_rebuilds() {
	let dir = tempfile::tempdir().unwrap();
	{
		let store = Store::open(dir.path()).unwrap();
		store
			.conn
			.execute(
				r"INSERT INTO items
                       (item_id, kind, owner_device_id, created_ts_ms, size_bytes, mime, sha256_hex)
                       VALUES ('item-corrupt', 'text', 'dev', 1, 1, 'text/plain', 'sha-corrupt')",
				[],
			)
			.unwrap();
		store
			.conn
			.execute_batch("DROP INDEX idx_items_kind_created;")
			.unwrap();
	}

	let reopened = Store::open(dir.path()).unwrap();
	assert!(reopened.rebuilt, "目标版本缺索引时必须走损坏兜底重建");
	assert_eq!(user_version(&reopened.conn), SCHEMA_VERSION);
	assert!(index_exists(&reopened.conn, "idx_items_kind_created"));
	assert_eq!(
		count_rows(&reopened.conn, "items"),
		0,
		"损坏兜底会清空内容表（这是唯一允许丢数据的路径）"
	);
}

/// P4：core.db 连接必须带上调优后的 PRAGMA。
#[test]
fn init_pragmas_are_applied() {
	let dir = tempfile::tempdir().unwrap();
	let store = Store::open(dir.path()).unwrap();

	let cache_size: i64 = store
		.conn
		.pragma_query_value(None, "cache_size", |r| r.get(0))
		.unwrap();
	assert_eq!(cache_size, -16000, "cache_size 必须为 16 MB（负数 = KiB）");

	let journal_size_limit: i64 = store
		.conn
		.pragma_query_value(None, "journal_size_limit", |r| r.get(0))
		.unwrap();
	assert_eq!(journal_size_limit, 8_388_608);

	// 回归：WAL 积压阈值必须严格大于 journal_size_limit，避免 RESTART 后
	// 文件停在阈值上导致逐秒复位（日志自持回路）。
	assert!(
		crate::api::core::maintenance::CORE_WAL_BACKLOG_THRESHOLD_BYTES > journal_size_limit as u64,
		"core WAL backlog threshold must stay above journal_size_limit"
	);

	let temp_store: i64 = store
		.conn
		.pragma_query_value(None, "temp_store", |r| r.get(0))
		.unwrap();
	assert_eq!(temp_store, 2, "temp_store=2 表示 MEMORY");

	let journal_mode: String = store
		.conn
		.pragma_query_value(None, "journal_mode", |r| r.get(0))
		.unwrap();
	assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

	// P5：写连接把自动 checkpoint 阈值抬到 [`WAL_AUTOCHECKPOINT_PAGES`]
	// （安全网），正常路径由维护线程的独立连接做 PASSIVE（见 `WalMaintainer`）。
	let wal_autocheckpoint: i64 = store
		.conn
		.pragma_query_value(None, "wal_autocheckpoint", |r| r.get(0))
		.unwrap();
	assert_eq!(
		wal_autocheckpoint, WAL_AUTOCHECKPOINT_PAGES,
		"写连接的 wal_autocheckpoint 必须是安全网阈值（4000 页），不能是默认 1000"
	);

	// P3：新库必须在 WAL/建表之前设置 auto_vacuum，读回应为 2（INCREMENTAL）。
	let auto_vacuum: i64 = store
		.conn
		.pragma_query_value(None, "auto_vacuum", |r| r.get(0))
		.unwrap();
	assert_eq!(auto_vacuum, 2, "auto_vacuum=2 表示 INCREMENTAL");
	assert_eq!(
		store
			.conn
			.pragma_query_value::<i64, _>(None, "synchronous", |r| r.get(0))
			.unwrap(),
		1,
		"synchronous=NORMAL(1)"
	);

	// mmap_size 在禁用 mmap 的 SQLite 构建（SQLITE_MAX_MMAP_SIZE=0）上会读回 0；
	// 本机 bundled 构建应等于设置值。两种都接受，但绝不接受其它数值。
	let mmap_size: i64 = store
		.conn
		.pragma_query_value(None, "mmap_size", |r| r.get(0))
		.unwrap();
	assert!(
		mmap_size == 0 || mmap_size == 67_108_864,
		"unexpected mmap_size {mmap_size}"
	);
}

#[test]
fn fresh_db_is_stamped_and_reopened_without_rebuild() {
	let dir = tempfile::tempdir().unwrap();

	let store = Store::open(dir.path()).unwrap();
	assert!(store.rebuilt, "新文件 user_version=0，必须走一次重建");
	assert_eq!(user_version(&store.conn), SCHEMA_VERSION);
	drop(store);

	let reopened = Store::open(dir.path()).unwrap();
	assert!(!reopened.rebuilt, "版本一致且结构完整时不应重建");
}

#[test]
fn legacy_v2_without_files_json_is_rebuilt() {
	let dir = tempfile::tempdir().unwrap();
	let db_path = dir.path().join("core.db");
	{
		// 模拟 Dec 2025 的 migrate_v1..v3 时代：user_version=2，但 items 还没有
		// files_json，也没有 peer_rules。只信版本号会漏掉这种库。
		let conn = Connection::open(&db_path).unwrap();
		conn.execute_batch(
			r"
                CREATE TABLE items (
                  item_id TEXT PRIMARY KEY,
                  kind TEXT NOT NULL,
                  owner_device_id TEXT NOT NULL,
                  created_ts_ms INTEGER NOT NULL,
                  size_bytes INTEGER NOT NULL,
                  mime TEXT NOT NULL,
                  sha256_hex TEXT NOT NULL,
                  preview_json TEXT,
                  expires_ts_ms INTEGER
                );
                CREATE TABLE history (
                  history_id INTEGER PRIMARY KEY AUTOINCREMENT,
                  account_uid TEXT NOT NULL,
                  item_id TEXT NOT NULL,
                  sort_ts_ms INTEGER NOT NULL,
                  source_device_id TEXT,
                  is_deleted INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE content_cache (
                  sha256_hex TEXT PRIMARY KEY,
                  total_bytes INTEGER NOT NULL,
                  present INTEGER NOT NULL,
                  last_access_ts_ms INTEGER NOT NULL,
                  created_ts_ms INTEGER NOT NULL
                );
                CREATE TABLE trusted_peers (
                  account_uid TEXT NOT NULL,
                  device_id TEXT NOT NULL,
                  fingerprint_sha256 TEXT NOT NULL,
                  updated_at_ms INTEGER NOT NULL,
                  PRIMARY KEY (account_uid, device_id)
                );
                PRAGMA user_version = 2;
                ",
		)
		.unwrap();
	}

	let store = Store::open(dir.path()).unwrap();
	assert!(store.rebuilt, "旧 v2 结构指纹不符，必须整库重建");
	assert!(item_columns(&store.conn).iter().any(|c| c == "files_json"));
	assert_eq!(user_version(&store.conn), SCHEMA_VERSION);
}

#[test]
fn expires_column_is_gone_and_intermediate_v2_is_rebuilt() {
	let dir = tempfile::tempdir().unwrap();
	{
		// 先让新代码建出最终 v2 结构。
		let store = Store::open(dir.path()).unwrap();
		assert!(!item_columns(&store.conn)
			.iter()
			.any(|c| c == "expires_ts_ms"));
	}
	{
		// 模拟“Task 1 时代”的中间 v2：版本号相同，但 items 还留着 expires_ts_ms。
		let conn = Connection::open(dir.path().join("core.db")).unwrap();
		conn.execute_batch("ALTER TABLE items ADD COLUMN expires_ts_ms INTEGER;")
			.unwrap();
	}

	let reopened = Store::open(dir.path()).unwrap();
	assert!(reopened.rebuilt, "版本相同但结构指纹不符，仍必须重建");
	assert!(!item_columns(&reopened.conn)
		.iter()
		.any(|c| c == "expires_ts_ms"));
}

#[test]
fn kind_check_and_history_cascade_are_enforced() {
	let dir = tempfile::tempdir().unwrap();
	let store = Store::open(dir.path()).unwrap();

	store
		.conn
		.execute(
			r"INSERT INTO items
                   (item_id, kind, owner_device_id, created_ts_ms, size_bytes, mime, sha256_hex)
                   VALUES ('item-1', 'text', 'dev-1', 1, 1, 'text/plain', 'sha-1')",
			[],
		)
		.unwrap();
	// CHECK 只允许 kind_to_str 产出的三个值。
	assert!(store
		.conn
		.execute(
			r"INSERT INTO items
                   (item_id, kind, owner_device_id, created_ts_ms, size_bytes, mime, sha256_hex)
                   VALUES ('item-2', 'video', 'dev-1', 1, 1, 'video/mp4', 'sha-2')",
			[],
		)
		.is_err());

	store
		.conn
		.execute(
			"INSERT INTO history(account_uid, item_id, sort_ts_ms) VALUES ('acct', 'item-1', 1)",
			[],
		)
		.unwrap();
	// 现有删除路径都是软删除；这里验证硬删除时 FK cascade 不会留下悬空 history。
	store
		.conn
		.execute("DELETE FROM items WHERE item_id='item-1'", [])
		.unwrap();
	let remaining: i64 = store
		.conn
		.query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0))
		.unwrap();
	assert_eq!(remaining, 0);
}

/// 同一版本号、但 content_cache 缺 durable 列的旧库（v2 结构）必须重建，
/// 否则接收路径的 durable=0 写入会在老库上直接失败。
#[test]
fn missing_durable_column_forces_rebuild() {
	let dir = tempfile::tempdir().unwrap();
	{
		// 先建出 v3 结构，再把版本号伪装成 v3、删掉 durable 列。
		let _store = Store::open(dir.path()).unwrap();
		let conn = Connection::open(dir.path().join("core.db")).unwrap();
		conn.execute_batch(
			"DROP INDEX idx_cache_durable;
                 ALTER TABLE content_cache DROP COLUMN durable;
                 PRAGMA user_version = 3;",
		)
		.unwrap();
	}

	let reopened = Store::open(dir.path()).unwrap();
	assert!(reopened.rebuilt, "缺 durable 列时不能只信版本号");
	let has_durable = reopened
		.conn
		.prepare("PRAGMA table_info(content_cache)")
		.unwrap()
		.query_map([], |r| r.get::<_, String>(1))
		.unwrap()
		.map(Result::unwrap)
		.any(|c| c == "durable");
	assert!(has_durable);
	assert_eq!(user_version(&reopened.conn), SCHEMA_VERSION);
}
