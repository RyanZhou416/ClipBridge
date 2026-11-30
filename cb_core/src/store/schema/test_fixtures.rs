// cb_core/src/store/schema/test_fixtures.rs
//
// t18 机械拆分：从 store/schema.rs 的 `mod tests` 原样搬出的测试夹具（纯移动，零行为变更）。
// 旧库构造（v3/v4）与 PRAGMA 查询辅助函数；可见性由模块内私有放宽到 `pub(super)`，
// 供 `schema::tests` 使用。

use super::*;

pub(super) fn user_version(conn: &Connection) -> i64 {
	conn.pragma_query_value(None, "user_version", |r| r.get(0))
		.unwrap()
}

pub(super) fn item_columns(conn: &Connection) -> Vec<String> {
	let mut stmt = conn.prepare("PRAGMA table_info(items)").unwrap();
	stmt.query_map([], |r| r.get::<_, String>(1))
		.unwrap()
		.map(Result::unwrap)
		.collect()
}

pub(super) fn index_exists(conn: &Connection, name: &str) -> bool {
	let n: i64 = conn
		.query_row(
			"SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name=?1",
			params![name],
			|r| r.get(0),
		)
		.unwrap();
	n > 0
}

/// v3 的完整 DDL（测试专用）：用于构造“升级前”的旧库。
///
/// 与 v4 的 [`SCHEMA_DDL`] 唯一区别是没有 `idx_items_kind_created`——这正是
/// v3 -> v4 迁移要补上的增量。
pub(super) const V3_SCHEMA_DDL: &str = r"
        CREATE TABLE items (
          item_id TEXT PRIMARY KEY,
          kind TEXT NOT NULL CHECK (kind IN ('text','image','file_list')),
          owner_device_id TEXT NOT NULL,
          created_ts_ms INTEGER NOT NULL,
          size_bytes INTEGER NOT NULL,
          mime TEXT NOT NULL,
          sha256_hex TEXT NOT NULL,
          preview_json TEXT,
          files_json TEXT
        );
        CREATE INDEX idx_items_created ON items(created_ts_ms);
        CREATE INDEX idx_items_sha256 ON items(sha256_hex);
        CREATE INDEX idx_items_owner_created ON items(owner_device_id, created_ts_ms);

        CREATE TABLE history (
          history_id INTEGER PRIMARY KEY AUTOINCREMENT,
          account_uid TEXT NOT NULL,
          item_id TEXT NOT NULL REFERENCES items(item_id) ON DELETE CASCADE,
          sort_ts_ms INTEGER NOT NULL,
          source_device_id TEXT,
          is_deleted INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX idx_history_account_sort ON history(account_uid, sort_ts_ms DESC);
        CREATE INDEX idx_history_item ON history(item_id);
        CREATE UNIQUE INDEX idx_history_account_item ON history(account_uid, item_id);

        CREATE TABLE content_cache (
          sha256_hex TEXT PRIMARY KEY,
          total_bytes INTEGER NOT NULL,
          present INTEGER NOT NULL,
          durable INTEGER NOT NULL DEFAULT 1,
          last_access_ts_ms INTEGER NOT NULL,
          created_ts_ms INTEGER NOT NULL
        );
        CREATE INDEX idx_cache_lru ON content_cache(present, last_access_ts_ms);
        CREATE INDEX idx_cache_size ON content_cache(present, total_bytes);
        CREATE INDEX idx_cache_durable ON content_cache(durable);

        CREATE TABLE trusted_peers (
            account_uid TEXT NOT NULL,
            device_id TEXT NOT NULL,
            fingerprint_sha256 TEXT NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            PRIMARY KEY (account_uid, device_id)
        );

        CREATE TABLE peer_rules (
            account_uid TEXT NOT NULL,
            device_id TEXT NOT NULL,
            share_to_peer INTEGER NOT NULL DEFAULT 1,
            accept_from_peer INTEGER NOT NULL DEFAULT 1,
            updated_at_ms INTEGER NOT NULL,
            PRIMARY KEY (account_uid, device_id)
        );
    ";

/// 建一个结构完整、版本号为 3、且每张表都有数据的旧库。
pub(super) fn create_v3_db(dir: &std::path::Path) {
	let conn = Connection::open(dir.join("core.db")).unwrap();
	conn.execute_batch(V3_SCHEMA_DDL).unwrap();
	conn.execute_batch(
		r#"
            INSERT INTO content_cache
                (sha256_hex, total_bytes, present, durable, last_access_ts_ms, created_ts_ms)
                VALUES ('sha-v3-a', 10, 1, 1, 100, 90),
                       ('sha-v3-b', 20, 0, 1, 200, 190);
            INSERT INTO items
                (item_id, kind, owner_device_id, created_ts_ms, size_bytes, mime, sha256_hex, preview_json, files_json)
                VALUES ('item-v3-a', 'text', 'dev-v3', 1000, 10, 'text/plain', 'sha-v3-a', '{"text":"hello-v3"}', '[]'),
                       ('item-v3-b', 'image', 'dev-v3', 2000, 20, 'image/png', 'sha-v3-b', '{}', '[]');
            INSERT INTO history(account_uid, item_id, sort_ts_ms, source_device_id)
                VALUES ('acct-v3', 'item-v3-a', 1000, 'dev-v3');
            INSERT INTO trusted_peers(account_uid, device_id, fingerprint_sha256, updated_at_ms)
                VALUES ('acct-v3', 'peer-v3', 'fingerprint-v3', 1234);
            INSERT INTO peer_rules(account_uid, device_id, share_to_peer, accept_from_peer, updated_at_ms)
                VALUES ('acct-v3', 'peer-v3', 0, 1, 1234);
            PRAGMA user_version = 3;
            "#,
	)
	.unwrap();
	drop(conn);
}

/// 建一个结构完整、版本号为 4（v3 结构 + `idx_items_kind_created`）的旧库，
/// 用于验证 P3 的 v4 -> v5 auto-vacuum 迁移。
pub(super) fn create_v4_db(dir: &std::path::Path) {
	let conn = Connection::open(dir.join("core.db")).unwrap();
	conn.execute_batch(V3_SCHEMA_DDL).unwrap();
	conn.execute_batch(
		r#"
            CREATE INDEX idx_items_kind_created ON items(kind, created_ts_ms);
            INSERT INTO content_cache
                (sha256_hex, total_bytes, present, durable, last_access_ts_ms, created_ts_ms)
                VALUES ('sha-v4-a', 10, 1, 1, 100, 90),
                       ('sha-v4-b', 20, 0, 1, 200, 190);
            INSERT INTO items
                (item_id, kind, owner_device_id, created_ts_ms, size_bytes, mime, sha256_hex, preview_json, files_json)
                VALUES ('item-v4-a', 'text', 'dev-v4', 1000, 10, 'text/plain', 'sha-v4-a', '{"text":"hello-v4"}', '[]'),
                       ('item-v4-b', 'file_list', 'dev-v4', 2000, 20,
                        'application/x-clipbridge-filelist+json', 'sha-v4-b', '{}',
                        '[{"file_id":"f1","rel_name":"a.bin","size_bytes":5,"sha256":"child-sha-v4"}]');
            INSERT INTO history(account_uid, item_id, sort_ts_ms, source_device_id)
                VALUES ('acct-v4', 'item-v4-a', 1000, 'dev-v4'),
                       ('acct-v4', 'item-v4-b', 2000, 'dev-v4');
            INSERT INTO trusted_peers(account_uid, device_id, fingerprint_sha256, updated_at_ms)
                VALUES ('acct-v4', 'peer-v4', 'fingerprint-v4', 1234);
            INSERT INTO peer_rules(account_uid, device_id, share_to_peer, accept_from_peer, updated_at_ms)
                VALUES ('acct-v4', 'peer-v4', 1, 0, 1234);
            PRAGMA user_version = 4;
            "#,
	)
	.unwrap();
	drop(conn);
}

/// 建一个结构完整、版本号为 5 的旧库（CF1 之前的目标版本）：v4 结构 + 已迁移到
/// v5 的 PRAGMA，且**没有** `history_changes`。
///
/// 三条 `history` 行故意让插入顺序（`history_id`）与 `sort_ts_ms` 顺序相反，用来
/// 断言回填按 `history_id` 升序而不是按时间排序；其中一行是软删状态，用来断言
/// 回填覆盖“含已软删”的全部历史行。
pub(super) fn create_v5_db(dir: &std::path::Path) {
	let conn = Connection::open(dir.join("core.db")).unwrap();
	conn.execute_batch(V3_SCHEMA_DDL).unwrap();
	conn.execute_batch(
		r#"
            CREATE INDEX idx_items_kind_created ON items(kind, created_ts_ms);
            INSERT INTO content_cache
                (sha256_hex, total_bytes, present, durable, last_access_ts_ms, created_ts_ms)
                VALUES ('sha-v5-a', 10, 1, 1, 100, 90),
                       ('sha-v5-b', 20, 0, 1, 200, 190),
                       ('sha-v5-c', 30, 0, 1, 300, 290);
            INSERT INTO items
                (item_id, kind, owner_device_id, created_ts_ms, size_bytes, mime, sha256_hex, preview_json, files_json)
                VALUES ('item-v5-a', 'text', 'dev-v5', 1000, 10, 'text/plain', 'sha-v5-a', '{"text":"a"}', '[]'),
                       ('item-v5-b', 'text', 'dev-v5', 2000, 20, 'text/plain', 'sha-v5-b', '{"text":"b"}', '[]'),
                       ('item-v5-c', 'image', 'dev-v5', 3000, 30, 'image/png', 'sha-v5-c', '{}', '[]');
            -- 插入顺序（history_id 1/2/3）= b, a, c；sort_ts 顺序 = a(1000), c(2000), b(3000)。
            INSERT INTO history(account_uid, item_id, sort_ts_ms, source_device_id)
                VALUES ('acct-v5', 'item-v5-b', 3000, 'dev-v5'),
                       ('acct-v5', 'item-v5-a', 1000, 'dev-v5'),
                       ('acct-v5', 'item-v5-c', 2000, 'dev-v5');
            UPDATE history SET is_deleted=1 WHERE item_id='item-v5-c';
            INSERT INTO trusted_peers(account_uid, device_id, fingerprint_sha256, updated_at_ms)
                VALUES ('acct-v5', 'peer-v5', 'fingerprint-v5', 1234);
            INSERT INTO peer_rules(account_uid, device_id, share_to_peer, accept_from_peer, updated_at_ms)
                VALUES ('acct-v5', 'peer-v5', 1, 1, 1234);
            PRAGMA user_version = 5;
            "#,
	)
	.unwrap();
	drop(conn);
}
