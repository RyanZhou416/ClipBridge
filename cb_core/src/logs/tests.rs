// cb_core/src/logs/tests.rs
//
// t18 机械拆分：从 `logs/mod.rs` 的 `mod tests` 原样搬出的 `LogStore` 测试（纯移动，零行为变更）。
// 断言逐字保留。

use super::*;

#[test]
fn after_id_pages_do_not_skip_rows_with_out_of_order_timestamps() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = LogStore::open(dir.path()).unwrap();
	let mut expected = Vec::new();
	for ts in [3000, 1000, 2000, 500] {
		expected.push(
			store
				.write(ts, 2, "Test", "Cursor", "match", None, None)
				.unwrap(),
		);
	}

	for filter in [None, Some("match")] {
		let first = store.query_after_id(0, 0, filter, 2, None).unwrap();
		assert_eq!(
			first.iter().map(|row| row.id).collect::<Vec<_>>(),
			expected[..2]
		);
		let second = store
			.query_after_id(first.last().unwrap().id, 0, filter, 2, None)
			.unwrap();
		assert_eq!(
			second.iter().map(|row| row.id).collect::<Vec<_>>(),
			expected[2..]
		);
	}
}

/// 写入 10 条 ID 顺序 1..=10、时间戳故意乱序的行。
///
/// 覆盖两类历史缺陷行：
/// - id 1：旧 ID + 最大时间（时钟前跳），按时间选 latest 时会把边界行挤出时间窗口；
/// - id 10：最新 ID + 最小时间（回拨/补写），按时间选 latest 时会掉出时间窗口。
fn write_shuffled_paging_rows(store: &mut LogStore) -> Vec<i64> {
	let ts_by_id = [
		9_000i64, 2_000, 3_000, 1_000, 5_000, 6_000, 7_000, 8_000, 8_500, 100,
	];
	ts_by_id
		.into_iter()
		.map(|ts| {
			store
				.write(ts, 2, "Test", "Paging", "match", None, None)
				.unwrap()
		})
		.collect()
}

fn entry_ids(rows: &[LogEntry]) -> Vec<i64> {
	rows.iter().map(|row| row.id).collect()
}

#[test]
fn latest_selects_the_highest_id_block_with_out_of_order_timestamps() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = LogStore::open(dir.path()).unwrap();
	let inserted = write_shuffled_paging_rows(&mut store);
	assert_eq!(
		inserted,
		(1..=10).collect::<Vec<_>>(),
		"ID 必须按写入顺序分配"
	);

	for filter in [None, Some("match")] {
		let latest = store.query_latest(0, filter, 4, None).unwrap();
		// 旧实现按 ts_utc DESC 会把 id 1（时间最新、ID 最旧）排到最前，
		// 返回 1、9、8、7 这类跨过 2..6 的非连续块；必须按 ID 选页。
		assert_eq!(
			entry_ids(&latest),
			vec![10, 9, 8, 7],
			"query_latest 必须按 ID 递减选页（filter={filter:?}）"
		);
	}
}

#[test]
fn before_id_selects_a_contiguous_id_block_then_returns_it_ascending() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = LogStore::open(dir.path()).unwrap();
	write_shuffled_paging_rows(&mut store);

	for filter in [None, Some("match")] {
		// 旧实现按 ts_utc DESC 会返回 5、6、1：既跨过 2..4，又把游标拖回 1，
		// 下一次 before-id 直接把 2..4 永久跳过。
		assert_eq!(
			entry_ids(&store.query_before_id(7, 0, filter, 3, None).unwrap()),
			vec![4, 5, 6],
			"query_before_id 必须先按 ID 递减选中连续块（filter={filter:?}）"
		);
		assert_eq!(
			entry_ids(&store.query_before_id(4, 0, filter, 3, None).unwrap()),
			vec![1, 2, 3]
		);
		assert!(
			store
				.query_before_id(1, 0, filter, 3, None)
				.unwrap()
				.is_empty(),
			"到达最小 ID 后必须为空，而不是回绕"
		);
	}
}

/// P4：logs.db 连接必须应用与 core.db 相同的 PRAGMA 调优。
#[test]
fn init_pragmas_are_applied() {
	let dir = tempfile::tempdir().unwrap();
	let store = LogStore::open(dir.path()).unwrap();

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

	// 回归：WAL 积压阈值必须严格大于 journal_size_limit。否则 RESTART 后
	// `-wal` 仍停在阈值上，`wal_bytes > threshold` 永远成立，维护线程会逐秒
	// 复位并逐秒写一条日志（日志又写 WAL），形成自持回路。
	assert!(
		crate::api::core::maintenance::LOGS_WAL_BACKLOG_THRESHOLD_BYTES > journal_size_limit as u64,
		"logs WAL backlog threshold must stay above journal_size_limit"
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

	// mmap_size 在禁用 mmap 的 SQLite 构建上读回 0；本机 bundled 构建应等于设置值。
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
fn schema_is_stamped_and_only_rebuilt_on_version_change() {
	let dir = tempfile::tempdir().unwrap();

	let store = LogStore::open(dir.path()).unwrap();
	assert!(store.rebuilt, "新文件 user_version=0，必须重建一次");
	let version: i64 = store
		.conn
		.pragma_query_value(None, "user_version", |r| r.get(0))
		.unwrap();
	assert_eq!(version, LOG_SCHEMA_VERSION);
	drop(store);

	let reopened = LogStore::open(dir.path()).unwrap();
	assert!(!reopened.rebuilt, "版本一致时不应清空日志");
	drop(reopened);

	// 人为写旧版本号，模拟下一次 schema 变更：必须整表重建并重新打戳。
	{
		let conn = Connection::open(dir.path().join("logs.db")).unwrap();
		conn.pragma_update(None, "user_version", LOG_SCHEMA_VERSION - 1)
			.unwrap();
	}
	let rebuilt = LogStore::open(dir.path()).unwrap();
	assert!(rebuilt.rebuilt);
	let version: i64 = rebuilt
		.conn
		.pragma_query_value(None, "user_version", |r| r.get(0))
		.unwrap();
	assert_eq!(version, LOG_SCHEMA_VERSION);
}
