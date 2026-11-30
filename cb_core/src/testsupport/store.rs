// cb_core/src/testsupport/store.rs
//
// G5（§4.10.1）：**内存 SQLite** 夹具（`InMemoryStore` 的替代品）。
//
// 设计约束（§4.11.3 明确否决“手写第二套内存实现”）：
// - **不复制 schema**：DDL 不是手写的，而是把生产 `Store::open` 建好的库里
//   `sqlite_master` 的原始 SQL 原样回放到 `:memory:`（即 `store/schema.rs` 的
//   `SCHEMA_DDL` 逐字执行后的结果）；连接级 PRAGMA 也按探针连接实测值回放，
//   因此夹具与真实库的约束行为（`foreign_keys=ON` 的级联删除等）一致；
// - **不新增生产代码路径**：只用公开入口 `Store::open` 与 crate 内可见的
//   `Store { conn, rebuilt }` 字段拼接，生产代码一行不改；
// - 每个 `TestStore` 拿到**独立的** `:memory:` 库：测试之间零共享、零文件锁。
//
// 代价：进程内首次调用会为“取一次 DDL”在临时目录跑一遍 `Store::open`
// （一次性，`OnceLock` 缓存；会打印一行 `[store] core.db created at v6`）。

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use rusqlite::Connection;

use crate::store::Store;
use crate::util::id::new_uuid_v4;

/// 需要从探针连接回放到 `:memory:` 的连接级 PRAGMA。
///
/// `journal_mode` 故意不在列表里：`:memory:` 库没有 `-wal` 文件，SQLite 会拒绝
/// WAL（返回 `memory`）；其余参数与生产 `init_pragmas` 对齐。
const REPLAYED_PRAGMAS: &[&str] = &[
	"foreign_keys",
	"busy_timeout",
	"cache_size",
	"temp_store",
	"synchronous",
	"journal_size_limit",
	"mmap_size",
];

/// 生产 schema/PRAGMA 的一次性探针结果（进程内缓存）。
struct SchemaProbe {
	ddl: String,
	auto_vacuum: i64,
	pragmas: Vec<(&'static str, i64)>,
	user_version: i64,
}

fn schema_probe() -> &'static SchemaProbe {
	static PROBE: OnceLock<SchemaProbe> = OnceLock::new();
	PROBE.get_or_init(build_probe)
}

fn build_probe() -> SchemaProbe {
	let dir = probe_dir();
	let store = Store::open(&dir).expect("testsupport: probe Store::open for the canonical schema");
	let ddl = collect_ddl(&store.conn);
	let auto_vacuum = read_pragma(&store.conn, "auto_vacuum");
	let user_version = read_pragma(&store.conn, "user_version");
	let pragmas = REPLAYED_PRAGMAS
		.iter()
		.map(|name| (*name, read_pragma(&store.conn, name)))
		.collect();
	drop(store);
	remove_dir_retry(&dir);
	SchemaProbe {
		ddl,
		auto_vacuum,
		pragmas,
		user_version,
	}
}

fn probe_dir() -> PathBuf {
	std::env::temp_dir().join(format!("cb-core-testsupport-schema-{}", new_uuid_v4()))
}

/// 把 `sqlite_master` 里的原始 DDL 拼成可一次性执行的 batch。
///
/// 只取“有 SQL 文本”的行（`sql IS NULL` 是内部 autoindex），并排除 `sqlite_%`
/// 内部表（`sqlite_sequence` 由 `AUTOINCREMENT` 自动创建，不能手工 CREATE）。
fn collect_ddl(conn: &Connection) -> String {
	let mut statement = conn
		.prepare(
			"SELECT sql FROM sqlite_master \
             WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' \
             ORDER BY rowid",
		)
		.expect("testsupport: read sqlite_master");
	let rows = statement
		.query_map([], |row| row.get::<_, String>(0))
		.expect("testsupport: iterate sqlite_master");
	let mut ddl = String::new();
	for row in rows {
		let sql = row.expect("testsupport: sqlite_master row");
		let sql = sql.trim();
		ddl.push_str(sql);
		if !sql.ends_with(';') {
			ddl.push(';');
		}
		ddl.push('\n');
	}
	ddl
}

fn read_pragma(conn: &Connection, name: &str) -> i64 {
	conn.pragma_query_value(None, name, |row| row.get(0))
		.unwrap_or_else(|error| {
			panic!("testsupport: PRAGMA {name} on the probe connection: {error}")
		})
}

/// 尽力删除探针临时目录（Windows 上 SQLite 关闭后短暂占用句柄）。
fn remove_dir_retry(path: &std::path::Path) {
	for _ in 0..50 {
		match std::fs::remove_dir_all(path) {
			Ok(()) => return,
			Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
			Err(_) => std::thread::sleep(Duration::from_millis(30)),
		}
	}
}

/// `sqlite_master` 的稳定指纹：`type:name:sql` 逐行排序，用于“夹具 schema 与
/// 生产 schema 完全一致”的自检。
fn schema_fingerprint(conn: &Connection) -> Vec<String> {
	let mut statement = conn
		.prepare(
			"SELECT type || ':' || name || ':' || COALESCE(sql, '') \
             FROM sqlite_master ORDER BY type, name",
		)
		.expect("testsupport: schema fingerprint query");
	let rows = statement
		.query_map([], |row| row.get::<_, String>(0))
		.expect("testsupport: schema fingerprint rows");
	rows.map(|row| row.expect("testsupport: schema fingerprint row"))
		.collect()
}

/// 进程内的 `:memory:` 版 `Store`（§4.10.1 的测试夹具）。
///
/// 用法：
/// ```text
/// let store = TestStore::in_memory();          // 独立 :memory: 库
/// store.store.get_cache_present(&sha)?;         // 直接调生产 Store 方法
/// ```
pub struct TestStore {
	pub store: Store,
}

impl TestStore {
	/// 新建一个独立的 `:memory:` 库，schema/PRAGMA 与生产 `Store::open` 一致。
	///
	/// 失败即 panic：这属于夹具自身错误（环境/编译问题），不该让每个用例写
	/// `unwrap()`。
	pub fn in_memory() -> Self {
		Self::try_in_memory().expect("testsupport: TestStore::in_memory")
	}

	/// `in_memory` 的 `Result` 版本，供需要显式传播错误的夹具自检使用。
	pub fn try_in_memory() -> anyhow::Result<Self> {
		let probe = schema_probe();
		let conn = Connection::open_in_memory()?;
		// auto_vacuum 必须在任何表创建之前设置（与生产 `init_pragmas` 顺序一致）。
		conn.pragma_update(None, "auto_vacuum", probe.auto_vacuum)?;
		for (name, value) in &probe.pragmas {
			conn.pragma_update(None, name, value)?;
		}
		conn.execute_batch(&probe.ddl)?;
		conn.pragma_update(None, "user_version", probe.user_version)?;
		Ok(Self {
			store: Store {
				conn,
				rebuilt: false,
			},
		})
	}

	/// 与生产库比较 schema 指纹（夹具自检用）。
	pub fn schema_fingerprint(&self) -> Vec<String> {
		schema_fingerprint(&self.store.conn)
	}
}

impl Default for TestStore {
	fn default() -> Self {
		Self::in_memory()
	}
}

#[cfg(test)]
mod tests {
	use super::{schema_fingerprint, TestStore};
	use crate::store::{Store, SCHEMA_VERSION};
	use crate::testsupport::dirs::TestDirs;

	fn pragma_i64(conn: &rusqlite::Connection, name: &str) -> i64 {
		conn.pragma_query_value(None, name, |row| row.get(0))
			.unwrap()
	}

	/// 夹具的 schema 必须与生产 `Store::open` 建出来的**逐行一致**：
	/// 这是“同一份 SCHEMA_DDL、不手写第二套实现”的可执行证据。
	#[test]
	fn in_memory_schema_matches_production_store() {
		let memory = TestStore::in_memory();
		let dirs = TestDirs::new("cb_core", "testsupport_store_schema_parity");
		let disk = Store::open(&dirs.data_dir).expect("disk store for parity check");

		assert_eq!(
			memory.schema_fingerprint(),
			schema_fingerprint(&disk.conn),
			":memory: 的 sqlite_master 必须与生产库逐行一致"
		);
		assert_eq!(
			pragma_i64(&memory.store.conn, "user_version"),
			SCHEMA_VERSION,
			"夹具必须带上生产 schema 版本"
		);
		assert_eq!(
			pragma_i64(&memory.store.conn, "foreign_keys"),
			pragma_i64(&disk.conn, "foreign_keys"),
			"foreign_keys 必须与生产连接一致（级联删除依赖它）"
		);
		assert_eq!(
			pragma_i64(&memory.store.conn, "cache_size"),
			pragma_i64(&disk.conn, "cache_size"),
			"连接级 PRAGMA 必须按生产连接回放"
		);
	}

	/// 两个 `TestStore` 之间完全隔离：不共享表、不共享写入。
	#[test]
	fn each_in_memory_store_is_isolated() {
		let first = TestStore::in_memory();
		let sha = crate::util::hash::sha256_hex(b"body");
		first
			.store
			.conn
			.execute(
				"INSERT INTO items \
                 (item_id, kind, owner_device_id, created_ts_ms, size_bytes, mime, sha256_hex) \
                 VALUES ('item-1', 'text', 'dev-1', 1, 4, 'text/plain', ?1)",
				rusqlite::params![sha],
			)
			.unwrap();

		let second = TestStore::in_memory();
		let rows: i64 = second
			.store
			.conn
			.query_row("SELECT COUNT(*) FROM items", [], |row| row.get(0))
			.unwrap();
		assert_eq!(rows, 0, "另一个 TestStore 必须是全新的空库");

		let first_rows: i64 = first
			.store
			.conn
			.query_row("SELECT COUNT(*) FROM items", [], |row| row.get(0))
			.unwrap();
		assert_eq!(first_rows, 1);
	}

	/// DDL 回放必须保留外键与唯一约束（不是“能建表”就算过）。
	#[test]
	fn in_memory_enforces_foreign_keys_and_unique_indexes() {
		let store = TestStore::in_memory();
		let violated = store.store.conn.execute(
			"INSERT INTO history (account_uid, item_id, sort_ts_ms) VALUES ('acct', 'missing', 1)",
			[],
		);
		assert!(
			violated.is_err(),
			"history.item_id 的外键必须生效（foreign_keys=ON）"
		);

		let sha = crate::util::hash::sha256_hex(b"body");
		store
			.store
			.conn
			.execute(
				"INSERT INTO items \
                 (item_id, kind, owner_device_id, created_ts_ms, size_bytes, mime, sha256_hex) \
                 VALUES ('item-1', 'text', 'dev-1', 1, 4, 'text/plain', ?1)",
				rusqlite::params![sha],
			)
			.unwrap();
		store
			.store
			.conn
			.execute(
				"INSERT INTO history (account_uid, item_id, sort_ts_ms) VALUES ('acct', 'item-1', 1)",
				[],
			)
			.unwrap();
		let duplicate = store.store.conn.execute(
			"INSERT INTO history (account_uid, item_id, sort_ts_ms) VALUES ('acct', 'item-1', 2)",
			[],
		);
		assert!(
			duplicate.is_err(),
			"idx_history_account_item 的唯一性必须生效"
		);
	}
}
