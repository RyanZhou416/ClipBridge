// cb_core/src/store/schema/changes/tests.rs
//
// CF1 变更日志的测试：四个写点（插入 / 用户软删 / 保留策略软删 / 保留策略硬删）、
// `change_seq` 的单调与不复用、TTL 裁剪、账号隔离，以及 v5 -> v6 迁移的回填顺序。
//
// 单独成文件的原因：`changes.rs` 必须留在 ≤600 行的文件预算内（§4.3.4 G9 是纯硬
// 预算），与 `reader.rs` + `reader/tests.rs`、`schema.rs` + `schema/tests.rs` 同一套
// “实现与测试分文件”的约定。

use super::super::super::test_util::*;
use super::super::test_fixtures::{create_v5_db, index_exists, user_version};
use super::*;

use crate::model::ItemMeta;
use crate::store::SCHEMA_VERSION;

/// 日志行投影：`(change_seq, account_uid, item_id, kind, changed_at_ms)`。
fn change_rows(store: &Store) -> Vec<(i64, String, String, i64, i64)> {
	let mut stmt = store
		.conn
		.prepare(
			r"SELECT change_seq, account_uid, item_id, kind, changed_at_ms
               FROM history_changes
               ORDER BY change_seq ASC",
		)
		.unwrap();
	let rows = stmt
		.query_map([], |r| {
			Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
		})
		.unwrap();
	rows.map(Result::unwrap).collect()
}

fn change_count(store: &Store, account_uid: &str) -> i64 {
	store
		.conn
		.query_row(
			"SELECT COUNT(*) FROM history_changes WHERE account_uid=?1",
			params![account_uid],
			|r| r.get(0),
		)
		.unwrap()
}

fn insert(store: &mut Store, account_uid: &str, item_id: &str, now_ms: i64) {
	let meta: ItemMeta = test_item_meta(item_id, &format!("sha-{item_id}"));
	assert!(store
		.insert_remote_item(account_uid, &meta, now_ms)
		.unwrap());
}

/// 两个插入写点（`insert_remote_item` / `insert_meta_and_history`）都必须
/// 各追加一条 `kind=insert`；幂等重放（同账号同 item）不得再追加。
#[test]
fn inserts_append_one_insert_change_and_replays_are_idempotent() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();

	insert(&mut store, "acct", "item-remote", 1_000);
	let meta = test_item_meta("item-local", "sha-item-local");
	store.insert_meta_and_history("acct", &meta, 2_000).unwrap();

	let rows = change_rows(&store);
	assert_eq!(rows.len(), 2, "两次真实插入各一条变更: {rows:?}");
	assert_eq!(rows[0].1, "acct");
	assert_eq!(rows[0].2, "item-remote");
	assert_eq!(rows[0].3, HISTORY_CHANGE_INSERT);
	assert_eq!(rows[0].4, 1_000, "changed_at_ms 取调用方传入的 now_ms");
	assert_eq!(rows[1].2, "item-local");
	assert_eq!(rows[1].3, HISTORY_CHANGE_INSERT);
	assert_eq!(rows[1].4, 2_000);

	// 幂等：同一 (account_uid, item_id) 已存在 → 不新增历史行、也不新增变更。
	let before = change_rows(&store);
	assert!(!store
		.insert_remote_item(
			"acct",
			&test_item_meta("item-remote", "sha-item-remote"),
			3_000
		)
		.unwrap());
	assert_eq!(change_rows(&store), before, "幂等重放不得追加变更");
}

/// 用户软删（`soft_delete_item`）：日志 +1 且 `kind=delete`；重复删除不再追加。
#[test]
fn soft_delete_appends_delete_change_once() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();

	insert(&mut store, "acct", "item-a", 1_000);
	insert(&mut store, "acct", "item-b", 1_001);
	let after_inserts = change_rows(&store);
	assert_eq!(after_inserts.len(), 2);

	assert!(store.soft_delete_item("acct", "item-a", 5_000).unwrap());
	let after_delete = change_rows(&store);
	assert_eq!(after_delete.len(), 3, "软删必须追加一条变更");
	let added = after_delete.last().unwrap();
	assert_eq!(added.2, "item-a");
	assert_eq!(added.3, HISTORY_CHANGE_DELETE, "kind=delete(1)");
	assert_eq!(added.4, 5_000);
	assert_eq!(
		added.0,
		after_inserts.last().unwrap().0 + 1,
		"change_seq 递增"
	);

	// 重复删除：行仍是 is_deleted=1，状态没变，不追加变更。
	assert!(store.soft_delete_item("acct", "item-a", 6_000).unwrap());
	assert_eq!(change_rows(&store), after_delete, "重复删除不得追加变更");
}

/// 保留策略软删（`soft_delete_history_keep_latest`）：每条被软删的行各一条日志。
#[test]
fn keep_latest_soft_delete_appends_one_change_per_row() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();

	for i in 0..5_i64 {
		let mut meta = test_item_meta(&format!("item-{i:02}"), &format!("sha-{i}"));
		meta.created_ts_ms = i;
		store.insert_remote_item("acct", &meta, i).unwrap();
	}
	let after_inserts = change_rows(&store).len() as i64;
	assert_eq!(after_inserts, 5);

	assert_eq!(
		store
			.soft_delete_history_keep_latest("acct", 2, 9_000)
			.unwrap(),
		3
	);
	let rows = change_rows(&store);
	let deletes = &rows[after_inserts as usize..];
	assert_eq!(deletes.len(), 3, "软删 3 行 → 3 条 delete 变更");
	assert!(deletes.iter().all(|r| r.3 == HISTORY_CHANGE_DELETE));
	assert!(deletes.iter().all(|r| r.4 == 9_000));
	// 被软删的是最旧的三条（item-00..item-02），保留 item-03/item-04。
	let mut ids: Vec<&str> = deletes.iter().map(|r| r.2.as_str()).collect();
	ids.sort_unstable();
	assert_eq!(ids, ["item-00", "item-01", "item-02"]);

	// 已在上限以内：不再软删、也不追加变更。
	let before = change_rows(&store);
	assert_eq!(
		store
			.soft_delete_history_keep_latest("acct", 2, 9_500)
			.unwrap(),
		0
	);
	assert_eq!(change_rows(&store), before);
}

/// 保留策略硬删（`purge_history_oldest_excess`）：**先写日志再删行**，每条被删
/// 的行各一条 delete 变更；`change_seq` 跨硬删仍然单调、不复用。
#[test]
fn retention_hard_delete_appends_delete_changes_and_keeps_seq_monotonic() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();

	for i in 0..25_i64 {
		let mut meta = test_item_meta(&format!("item-{i:03}"), &"5".repeat(64));
		meta.created_ts_ms = i;
		store.insert_remote_item("acct", &meta, i).unwrap();
	}
	// 另一个账号的数据绝不能被误删，也不能串到 acct 的日志里。
	for i in 0..3_i64 {
		let mut meta = test_item_meta(&format!("other-{i}"), &"6".repeat(64));
		meta.created_ts_ms = i;
		store.insert_remote_item("acct-other", &meta, i).unwrap();
	}
	assert_eq!(store.history_total_count_for_account("acct").unwrap(), 25);
	let max_insert_seq = change_rows(&store).last().unwrap().0;

	let deleted = store
		.purge_history_beyond_retention("acct", 10, 7_000)
		.unwrap();
	assert_eq!(deleted, 15);
	assert_eq!(
		store.history_total_count_for_account("acct-other").unwrap(),
		3,
		"其他账号的历史不得被保留策略删除"
	);

	let rows = change_rows(&store);
	let deletes: Vec<_> = rows
		.iter()
		.filter(|r| r.1 == "acct" && r.3 == HISTORY_CHANGE_DELETE)
		.collect();
	assert_eq!(deletes.len(), 15, "硬删 15 行 → 15 条 delete 变更");
	assert!(deletes.iter().all(|r| r.4 == 7_000));
	assert_eq!(
		deletes.last().unwrap().0,
		max_insert_seq + 15,
		"硬删的变更序号紧接在插入之后，单调递增"
	);
	assert_eq!(
		change_count(&store, "acct-other"),
		3,
		"另一个账号只有自己的 3 条 insert 日志"
	);

	// 硬删之后继续插入：新序号必须严格大于所有已分配的序号（不复用）。
	let highest = rows.last().unwrap().0;
	insert(&mut store, "acct", "item-after-purge", 8_000);
	let newest = change_rows(&store).last().unwrap().0;
	assert!(
		newest > highest,
		"change_seq 不得因硬删回退或复用（{newest} <= {highest}）"
	);

	// 真正的“删掉当前最大序号再插入”也不会复用：先裁掉最新一条，再插入。
	assert_eq!(store.prune_history_changes(i64::MAX, 1).unwrap(), 1);
	insert(&mut store, "acct", "item-after-prune", 9_000);
	assert!(
		change_rows(&store).last().unwrap().0 > newest,
		"AUTOINCREMENT 不复用已删除的最大序号"
	);
}

/// TTL 裁剪：只删 `changed_at_ms < cutoff` 的行，且单次受 `limit` 约束。
#[test]
fn ttl_pruning_drops_only_expired_rows_and_respects_limit() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();

	// 三条“很旧”的插入（ts=1_000..1_002）与两条“很新”的插入（ts=9_000..）。
	for i in 0..3_i64 {
		insert(&mut store, "acct", &format!("item-old-{i}"), 1_000 + i);
	}
	for i in 0..2_i64 {
		insert(&mut store, "acct", &format!("item-new-{i}"), 9_000 + i);
	}
	assert_eq!(change_rows(&store).len(), 5);

	// cutoff 落在新旧之间：最旧的 3 条过期。
	assert_eq!(store.prune_history_changes(5_000, 1_000).unwrap(), 3);
	let rows = change_rows(&store);
	assert_eq!(rows.len(), 2);
	assert!(
		rows.iter().all(|r| r.4 >= 9_000),
		"TTL 只允许删过期行: {rows:?}"
	);

	// 再跑一次没有可删的（幂等）。
	assert_eq!(store.prune_history_changes(5_000, 1_000).unwrap(), 0);
	// limit <= 0 是 no-op（不是“删全部”）。
	assert_eq!(store.prune_history_changes(i64::MAX, 0).unwrap(), 0);
	assert_eq!(store.prune_history_changes(i64::MAX, -1).unwrap(), 0);

	// 单次上限生效：3 条过期行 + limit=2 需要两轮。
	for i in 0..3_i64 {
		insert(&mut store, "acct", &format!("item-exp-{i}"), 100 + i);
	}
	assert_eq!(store.prune_history_changes(1_000, 2).unwrap(), 2);
	assert_eq!(store.prune_history_changes(1_000, 2).unwrap(), 1);
	assert_eq!(store.prune_history_changes(1_000, 2).unwrap(), 0);
}

/// 不同账号的日志互不干扰：写入/软删只影响自己账号的日志行。
#[test]
fn change_log_is_isolated_per_account() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();

	insert(&mut store, "acct-a", "item-a", 1_000);
	insert(&mut store, "acct-b", "item-b", 1_000);
	assert!(store.soft_delete_item("acct-a", "item-a", 2_000).unwrap());

	let a = store
		.conn
		.prepare("SELECT item_id, kind FROM history_changes WHERE account_uid='acct-a' ORDER BY change_seq")
		.unwrap()
		.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
		.unwrap()
		.collect::<rusqlite::Result<Vec<_>>>()
		.unwrap();
	assert_eq!(
		a,
		vec![
			("item-a".to_string(), HISTORY_CHANGE_INSERT),
			("item-a".to_string(), HISTORY_CHANGE_DELETE),
		]
	);

	let b = store
		.conn
		.prepare("SELECT item_id, kind FROM history_changes WHERE account_uid='acct-b' ORDER BY change_seq")
		.unwrap()
		.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
		.unwrap()
		.collect::<rusqlite::Result<Vec<_>>>()
		.unwrap();
	assert_eq!(
		b,
		vec![("item-b".to_string(), HISTORY_CHANGE_INSERT)],
		"另一个账号不得看到 acct-a 的删除变更"
	);

	// acct-a 的软删不得把 acct-b 的行也标成删除。
	assert_eq!(
		store
			.conn
			.query_row(
				"SELECT COUNT(*) FROM history WHERE account_uid='acct-b' AND is_deleted=0",
				[],
				|r| r.get::<_, i64>(0),
			)
			.unwrap(),
		1,
		"软删必须按账号隔离"
	);
}

/// F12（原 `store/gc.rs` 的用例，随变更日志一起搬来）：按行数保留最新 N 条，
/// 且只影响目标账号；用户软删除的用户操作不变。
#[test]
fn history_retention_purges_oldest_rows_and_keeps_newest() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();

	for i in 0..25_i64 {
		let mut meta = test_item_meta(&format!("item-{i:03}"), &"5".repeat(64));
		meta.created_ts_ms = i;
		store.insert_remote_item("acct", &meta, i).unwrap();
	}
	// 另一个账号的数据绝不能被误删。
	for i in 0..3_i64 {
		let mut meta = test_item_meta(&format!("other-{i}"), &"6".repeat(64));
		meta.created_ts_ms = i;
		store.insert_remote_item("acct-other", &meta, i).unwrap();
	}
	assert_eq!(store.history_total_count_for_account("acct").unwrap(), 25);

	// 保留最新 10 条：删除最旧 15 条。
	let deleted = store
		.purge_history_beyond_retention("acct", 10, 1_000)
		.unwrap();
	assert_eq!(deleted, 15);
	assert_eq!(store.history_total_count_for_account("acct").unwrap(), 10);
	assert_eq!(
		store.history_total_count_for_account("acct-other").unwrap(),
		3,
		"其他账号的历史不得被保留策略删除"
	);

	// 留下的是最新的 10 条（item-015..item-024），按 sort_ts 倒序返回。
	let metas = store.list_history_metas("acct", 100).unwrap();
	assert_eq!(metas.len(), 10);
	assert_eq!(metas.first().unwrap().item_id, "item-024");
	assert_eq!(metas.last().unwrap().item_id, "item-015");

	// 幂等：已经在上限以内时不再删除。
	assert_eq!(
		store
			.purge_history_beyond_retention("acct", 10, 1_100)
			.unwrap(),
		0
	);

	// 软删除的行也属于“总行数”，同样会被最旧优先的保留策略清掉。
	assert!(store.soft_delete_item("acct", "item-015", 1_200).unwrap());
	for i in 25..30_i64 {
		let mut meta = test_item_meta(&format!("item-{i:03}"), &"7".repeat(64));
		meta.created_ts_ms = i;
		store.insert_remote_item("acct", &meta, i).unwrap();
	}
	assert_eq!(store.history_total_count_for_account("acct").unwrap(), 15);
	assert_eq!(
		store
			.purge_history_beyond_retention("acct", 10, 1_300)
			.unwrap(),
		5
	);
	assert_eq!(store.history_total_count_for_account("acct").unwrap(), 10);
}

/// 整库重置（`clear_core_db`）：变更日志一并清空，但**不**逐行写删除变更；
/// `sqlite_sequence` 不回退，所以重置后的新变更序号仍然单调、不复用。
#[test]
fn clear_core_db_wipes_the_log_without_allocating_change_rows() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();

	insert(&mut store, "acct", "item-a", 1_000);
	insert(&mut store, "acct", "item-b", 1_001);
	assert!(store.soft_delete_item("acct", "item-a", 2_000).unwrap());
	let before_clear = change_rows(&store);
	assert_eq!(before_clear.len(), 3);
	let highest_before_clear = before_clear.last().unwrap().0;

	store.clear_core_db().unwrap();
	assert!(
		change_rows(&store).is_empty(),
		"清库必须同时清空变更日志（不留指向已删条目的行）"
	);

	insert(&mut store, "acct", "item-after-clear", 3_000);
	let after_clear = change_rows(&store);
	assert_eq!(after_clear.len(), 1, "重置本身不产生变更行");
	assert!(
		after_clear[0].0 > highest_before_clear,
		"清库后 change_seq 必须继续单调（sqlite_sequence 不回退）"
	);
}

/// CF1 核心用例：一个 v5 库（3 条 history，插入顺序与 `sort_ts` 顺序刻意不同）
/// 打开后必须**迁移**到目标版本而不是重建；变更日志按 `history_id` 升序回填
/// `kind=insert`，且 v5 -> v6 不得再跑一次性 VACUUM（auto_vacuum 保持文件原值）。
#[test]
fn v5_db_migrates_to_v6_and_backfills_change_log_in_insertion_order() {
	let dir = tempfile::tempdir().unwrap();
	create_v5_db(dir.path());

	let mut store = Store::open(dir.path()).unwrap();
	assert!(!store.rebuilt, "v5 -> v6 是迁移，绝不能走 drop-and-rebuild");
	assert_eq!(user_version(&store.conn), SCHEMA_VERSION);
	assert!(index_exists(&store.conn, "idx_history_changes_account_seq"));
	// 夹具文件没有设过 auto_vacuum（默认 0）；若 v5 -> v6 又跑了一次 VACUUM，
	// 这里会变成 2 —— 这条断言就是「不要为一次纯 DDL 迁移重写整库」的守卫。
	assert_eq!(
		store
			.conn
			.pragma_query_value::<i64, _>(None, "auto_vacuum", |r| r.get(0))
			.unwrap(),
		0,
		"v5 -> v6 迁移链不跨 v5，不得再执行一次性 VACUUM"
	);
	assert_eq!(count_rows(&store.conn, "items"), 3);
	assert_eq!(count_rows(&store.conn, "history"), 3);

	// 回填顺序 = 插入顺序（history_id 1/2/3 = item-v5-b / item-v5-a / item-v5-c），
	// 而不是 sort_ts 顺序（a/c/b）。软删行同样回填（消费者用首拉建立基线）。
	assert_eq!(
		change_rows(&store),
		vec![
			(
				1,
				"acct-v5".to_string(),
				"item-v5-b".to_string(),
				HISTORY_CHANGE_INSERT,
				3_000
			),
			(
				2,
				"acct-v5".to_string(),
				"item-v5-a".to_string(),
				HISTORY_CHANGE_INSERT,
				1_000
			),
			(
				3,
				"acct-v5".to_string(),
				"item-v5-c".to_string(),
				HISTORY_CHANGE_INSERT,
				2_000
			),
		],
		"回填必须按 history_id 升序、kind=insert、changed_at_ms=sort_ts_ms"
	);

	// 迁移后继续写入：新变更接着回填的序号继续递增（不复用 1..3）。
	insert(&mut store, "acct-v5", "item-v6-new", 4_000);
	let next_seq = change_rows(&store).last().unwrap().0;
	assert_eq!(next_seq, 4, "回填之后的第一个新变更必须接着序号继续");
	drop(store);

	// 第二次打开：版本/指纹都匹配，不得重复迁移或重建（回填不会翻倍）。
	let reopened = Store::open(dir.path()).unwrap();
	assert!(!reopened.rebuilt);
	assert_eq!(user_version(&reopened.conn), SCHEMA_VERSION);
	assert_eq!(count_rows(&reopened.conn, "history_changes"), 4);
}
