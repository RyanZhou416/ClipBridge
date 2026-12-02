// cb_core/src/store/reader/page_tests.rs
//
// 机械拆分：从 `store/reader.rs` 的 `mod page_tests` 原样搬出的增量分页测试
// （纯移动，零行为变更）；A4 补齐**双向 keyset**（`before_seq` / `prev_seq`）契约；
// CF2 起增量方向改扫 `history_changes`（`change_seq`），因此新增“删除也能被发现”
// 的回归用例，并把预期水位从 `MAX(history_id)` 改为 `MAX(change_seq)`。

use super::*;
use crate::store::test_util::*;

/// §4.5.4 + CF2：增量分页 + 软删可见 + 首拉/`Some(0)` 等价 + `has_more`。
#[test]
fn history_page_is_incremental_and_reports_soft_deletes() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	for i in 0..5_i64 {
		let mut meta = test_item_meta(&format!("item-{i:02}"), &format!("sha-{i:02}"));
		meta.created_ts_ms = i;
		store.insert_meta_and_history("acct", &meta, i).unwrap();
	}
	assert!(store.soft_delete_item("acct", "item-02", 5).unwrap());

	let reader = StoreReader::open(dir.path());

	// 首拉：最新一页（倒序返回）+ next_seq = MAX(change_seq)（5 条 insert + 1 条 delete）；
	// 软删项进 deleted。
	let latest = reader
		.list_history_page("acct", None, None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(latest.items.len(), 4, "软删项不得出现在 items");
	assert_eq!(latest.deleted, vec!["item-02".to_string()]);
	assert_eq!(latest.next_seq, 6, "首拉水位是 change_seq（含删除变更）");
	assert!(!latest.has_more);
	assert_eq!(latest.prev_seq, None, "已到最旧：不返回浏览游标");
	assert_eq!(
		latest
			.items
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>(),
		vec!["item-04", "item-03", "item-01", "item-00"],
		"首拉必须倒序（最新在前）"
	);
	let as_zero = reader
		.list_history_page("acct", Some(0), None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(as_zero.next_seq, latest.next_seq, "Some(0) 等同 None");

	// 增量：after_seq=3 扫 change_seq 4..=6 → insert item-03 / insert item-04 /
	// delete item-02（升序）。
	let delta = reader
		.list_history_page("acct", Some(3), None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		delta
			.items
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>(),
		vec!["item-03", "item-04"]
	);
	assert_eq!(delta.deleted, vec!["item-02".to_string()]);
	assert_eq!(delta.next_seq, 6);
	assert_eq!(delta.prev_seq, None, "增量方向不返回浏览游标");

	// 分页：after_seq=1、limit=2 → 2 条变更 + has_more=true（还有第 3 条）。
	let page = reader
		.list_history_page("acct", Some(1), None, 2, &HistoryFilter::default())
		.unwrap();
	assert_eq!(page.items.len() + page.deleted.len(), 2);
	assert_eq!(page.next_seq, 3, "水位等于本页扫到的最大 change_seq");
	assert!(page.has_more);
}

/// A4（§4.5.4）：首拉（倒序）→ 用 `prev_seq` 当 `before_seq` 翻更旧页，无重复；
/// 软删出现在**所属页**（不是永远只见于首拉）。
#[test]
fn history_page_browses_backwards_via_prev_seq_without_overlap() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	// history_id 1..=7 ↔ item-00..item-06。
	for i in 0..7_i64 {
		let mut meta = test_item_meta(&format!("item-{i:02}"), &format!("sha-{i:02}"));
		meta.created_ts_ms = i;
		store.insert_meta_and_history("acct", &meta, i).unwrap();
	}
	// item-02 的 history_id = 3，落在第 2 页窗口。
	assert!(store.soft_delete_item("acct", "item-02", 5).unwrap());
	let reader = StoreReader::open(dir.path());

	// 第 1 页：最新 3 行（history_id 7/6/5），倒序。
	let page1 = reader
		.list_history_page("acct", None, None, 3, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		page1
			.items
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>(),
		vec!["item-06", "item-05", "item-04"]
	);
	assert_eq!(page1.deleted.len(), 0, "软删行不在本页窗口");
	assert_eq!(
		page1.next_seq, 8,
		"浏览页报账号 MAX(change_seq)（7 insert + 1 delete）"
	);
	assert_eq!(page1.prev_seq, Some(5), "prev_seq = 本页最小 history_id");
	assert!(page1.has_more, "还有更旧行");

	// 第 2 页：before_seq = 上一页 prev_seq(5) → history_id 4/3/2。
	let page2 = reader
		.list_history_page("acct", None, page1.prev_seq, 3, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		page2
			.items
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>(),
		vec!["item-03", "item-01"],
		"倒序 + 软删项不进 items"
	);
	assert_eq!(
		page2.deleted,
		vec!["item-02".to_string()],
		"软删必须出现在它所属的那一页"
	);
	assert_eq!(page2.next_seq, 8, "浏览页不得把增量水位推低");
	assert_eq!(page2.prev_seq, Some(2));
	assert!(page2.has_more);

	// 第 3 页：before_seq = 2 → 只剩 history_id 1，没有更旧行。
	let page3 = reader
		.list_history_page("acct", None, page2.prev_seq, 3, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		page3
			.items
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>(),
		vec!["item-00"]
	);
	assert!(!page3.has_more);
	assert_eq!(page3.prev_seq, None, "到最旧后不再给浏览游标");

	// 三页拼起来 = 全量、无重复、无遗漏。
	let mut seen: Vec<&str> = Vec::new();
	for page in [&page1, &page2, &page3] {
		seen.extend(page.items.iter().map(|m| m.item_id.as_str()));
		seen.extend(page.deleted.iter().map(String::as_str));
	}
	assert_eq!(seen.len(), 7, "双向翻页不得重复/漏行（实际 {seen:?}）");
	seen.sort_unstable();
	seen.dedup();
	assert_eq!(seen.len(), 7, "双向翻页不得重复（实际 {seen:?}）");

	// `after_seq = Some(0)` 是首拉水位（等同 `None`）：与 `before_seq` 同给不算互斥。
	let before_only = reader
		.list_history_page("acct", None, Some(3), 2, &HistoryFilter::default())
		.unwrap();
	let with_zero = reader
		.list_history_page("acct", Some(0), Some(3), 2, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		with_zero
			.items
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>(),
		before_only
			.items
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>()
	);
	assert_eq!(with_zero.prev_seq, before_only.prev_seq);
}

/// A4（§4.5.4）：`before_seq` 早于最旧行时返回空页，而不是退回最新页。
#[test]
fn history_page_before_the_oldest_returns_an_empty_page() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	for i in 0..3_i64 {
		let mut meta = test_item_meta(&format!("item-{i:02}"), &format!("sha-{i:02}"));
		meta.created_ts_ms = i;
		store.insert_meta_and_history("acct", &meta, i).unwrap();
	}
	let reader = StoreReader::open(dir.path());

	let page = reader
		.list_history_page("acct", None, Some(1), 10, &HistoryFilter::default())
		.unwrap();
	assert!(page.items.is_empty(), "最旧行之前没有条目");
	assert_eq!(page.deleted, Vec::<String>::new());
	assert!(!page.has_more);
	assert_eq!(page.prev_seq, None);
	assert_eq!(page.next_seq, 3, "空浏览页仍报账号水位");
}

/// A4（§4.5.4）：`after_seq` 与 `before_seq` 互斥 —— 同时给必须 `Err`。
#[test]
fn history_page_rejects_before_and_after_together() {
	let dir = tempfile::tempdir().unwrap();
	let _store = Store::open(dir.path()).unwrap();
	let reader = StoreReader::open(dir.path());

	let error = reader
		.list_history_page("acct", Some(3), Some(7), 10, &HistoryFilter::default())
		.expect_err("after_seq 与 before_seq 同时给必须失败");
	assert!(
		format!("{error:#}").contains("互斥"),
		"错误必须说清两个方向互斥（实际: {error:#}）"
	);
}

// ---------------------------------------------------------------------------
// CF2：增量方向改扫 `history_changes.change_seq`
// ---------------------------------------------------------------------------

/// 建 5 条历史（`history_id` 1..=5 ↔ `item-00`..`item-04`）并返回读者。
fn five_item_reader(dir: &std::path::Path) -> StoreReader {
	let mut store = Store::open(dir).unwrap();
	for i in 0..5_i64 {
		let mut meta = test_item_meta(&format!("item-{i:02}"), &format!("sha-{i:02}"));
		meta.created_ts_ms = i;
		store.insert_meta_and_history("acct", &meta, i).unwrap();
	}
	StoreReader::open(dir)
}

/// ① 插入：增量方向能把新插入的条目报出来（`change_seq` 升序）。
#[test]
fn incremental_reports_newly_inserted_items_in_change_order() {
	let dir = tempfile::tempdir().unwrap();
	let reader = five_item_reader(dir.path());
	let watermark = reader
		.list_history_page("acct", None, None, 10, &HistoryFilter::default())
		.unwrap()
		.next_seq;
	assert_eq!(watermark, 5, "5 条 insert 的 MAX(change_seq)");

	// 追平后没有任何变更。
	let caught_up = reader
		.list_history_page("acct", Some(watermark), None, 10, &HistoryFilter::default())
		.unwrap();
	assert!(caught_up.items.is_empty() && caught_up.deleted.is_empty());
	assert_eq!(caught_up.next_seq, watermark, "无新变更时水位不前进");
	assert!(!caught_up.has_more);

	// 再插入两条 → 增量按 change_seq 升序给出，水位推进到新的最大值。
	let mut store = Store::open(dir.path()).unwrap();
	for i in 5..7_i64 {
		let mut meta = test_item_meta(&format!("item-{i:02}"), &format!("sha-{i:02}"));
		meta.created_ts_ms = i;
		store.insert_meta_and_history("acct", &meta, i).unwrap();
	}
	let delta = reader
		.list_history_page("acct", Some(watermark), None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		delta
			.items
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>(),
		vec!["item-05", "item-06"],
		"增量按 change_seq 升序"
	);
	assert!(
		delta.deleted.is_empty(),
		"只有新插入时 deleted 必须为空: {:?}",
		delta.deleted
	);

	assert_eq!(delta.next_seq, 7);
}

/// ② CF2 核心：软删一条**旧**条目（`history_id` 远小于水位）后，增量方向仍能报出
/// 它 —— 这正是 `history_id` 水位做不到、本改动要解决的问题。
#[test]
fn incremental_reports_soft_delete_of_old_item_below_watermark() {
	let dir = tempfile::tempdir().unwrap();
	let reader = five_item_reader(dir.path());
	let watermark = reader
		.list_history_page("acct", None, None, 10, &HistoryFilter::default())
		.unwrap()
		.next_seq;
	assert_eq!(watermark, 5);

	// 删掉最旧的一条：history_id = 1，远小于水位 5。
	let mut store = Store::open(dir.path()).unwrap();
	assert!(store.soft_delete_item("acct", "item-00", 6).unwrap());

	let delta = reader
		.list_history_page("acct", Some(watermark), None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		delta.deleted,
		vec!["item-00".to_string()],
		"旧条目的软删必须被增量发现（只看新插入的增量实现会永远看不到）"
	);
	assert!(delta.items.is_empty(), "没有新插入，items 必须为空");
	assert_eq!(delta.next_seq, 6, "水位前进到这条 delete 变更");
	assert!(delta.next_seq > watermark);
	assert_eq!(delta.prev_seq, None);
	assert!(!delta.has_more);
}

/// ③ CF2：保留策略**硬删**（物理 `DELETE`）同样能被增量发现 —— `history` 里已经
/// 没有这些行，删除证据只在变更日志里（受 TTL 窗口限制）。
#[test]
fn incremental_reports_retention_hard_delete_of_gone_items() {
	let dir = tempfile::tempdir().unwrap();
	let reader = five_item_reader(dir.path());
	let watermark = reader
		.list_history_page("acct", None, None, 10, &HistoryFilter::default())
		.unwrap()
		.next_seq;

	// 保留最新 2 条 → 最旧 3 行被物理删除（items 之后才会被维护路径回收）。
	let mut store = Store::open(dir.path()).unwrap();
	assert_eq!(
		store.purge_history_beyond_retention("acct", 2, 6).unwrap(),
		3
	);

	let delta = reader
		.list_history_page("acct", Some(watermark), None, 10, &HistoryFilter::default())
		.unwrap();
	let mut deleted = delta.deleted.clone();
	deleted.sort_unstable();
	assert_eq!(
		deleted,
		vec![
			"item-00".to_string(),
			"item-01".to_string(),
			"item-02".to_string()
		],
		"硬删的条目必须在 deleted 里（history 里已经没有它们）"
	);
	assert!(delta.items.is_empty());
	assert_eq!(delta.next_seq, watermark + 3);

	// 反向证据：浏览/首拉方向完全看不到这三行（它们确实不在 history 里了），
	// 也就拿不到“它们被删了”的信息 —— 只有增量方向有。
	let browsed = reader
		.list_history_page("acct", None, None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(browsed.items.len(), 2);
	assert!(browsed.deleted.is_empty(), "硬删行不再出现在浏览方向");
}

/// ④ CF2：同一 item 在一页里有多条变更时按 `change_seq` 顺序折叠成**当前终态**，
/// 不会同时出现在 `items` 与 `deleted`。
#[test]
fn incremental_folds_changes_for_one_item_into_current_state() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	store
		.insert_meta_and_history("acct", &test_item_meta("item-a", "sha-a"), 1)
		.unwrap();
	store
		.insert_meta_and_history("acct", &test_item_meta("item-b", "sha-b"), 2)
		.unwrap();
	// insert(item-a)=1、insert(item-b)=2、delete(item-a)=3
	assert!(store.soft_delete_item("acct", "item-a", 3).unwrap());
	let reader = StoreReader::open(dir.path());

	let page = reader
		.list_history_page("acct", Some(0), None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		page.items
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>(),
		vec!["item-b"],
		"item-a 已删除：insert 变更不得把它放进 items"
	);
	assert_eq!(
		page.deleted,
		vec!["item-a".to_string()],
		"先 insert 后 delete → 终态是删除"
	);

	// 硬删掉 item-a 的 history 行（change 4），再以同一 item_id 重新入库（change 5）：
	// 一页里出现 delete → insert，终态是可见。
	assert_eq!(
		store.purge_history_beyond_retention("acct", 1, 4).unwrap(),
		1
	);
	assert!(store
		.insert_remote_item("acct", &test_item_meta("item-a", "sha-a"), 5)
		.unwrap());

	let replay = reader
		.list_history_page("acct", Some(3), None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		replay
			.items
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>(),
		vec!["item-a"],
		"先 delete 后 insert → 终态可见"
	);
	assert!(
		replay.deleted.is_empty(),
		"同一 item 不得同时出现在 items 与 deleted"
	);
	assert_eq!(replay.next_seq, 5);
}

/// ⑤ CF2：首拉的 `next_seq` 是 `MAX(change_seq)`（不是 `MAX(history_id)`）——
/// 消费者的下一次增量从“现在”开始，删除也占一个序号。
#[test]
fn first_pull_reports_change_seq_watermark_not_history_id() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	for i in 0..3_i64 {
		let mut meta = test_item_meta(&format!("item-{i:02}"), &format!("sha-{i:02}"));
		meta.created_ts_ms = i;
		store.insert_meta_and_history("acct", &meta, i).unwrap();
	}
	assert!(store.soft_delete_item("acct", "item-00", 4).unwrap());
	let reader = StoreReader::open(dir.path());

	let first = reader
		.list_history_page("acct", None, None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		first.next_seq, 4,
		"3 条 insert + 1 条 delete → MAX(change_seq)=4"
	);
	assert!(
		first.next_seq > 3,
		"必须大于 MAX(history_id)=3，否则两个序号空间被混用"
	);

	// 用首拉水位做增量：立刻追平，且不再重复报旧删除。
	let delta = reader
		.list_history_page(
			"acct",
			Some(first.next_seq),
			None,
			10,
			&HistoryFilter::default(),
		)
		.unwrap();
	assert!(delta.items.is_empty() && delta.deleted.is_empty());
	assert_eq!(delta.next_seq, first.next_seq);

	// 浏览页同样报 `MAX(change_seq)`，不会把水位推回 history_id 空间。
	let browse = reader
		.list_history_page("acct", None, Some(3), 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(browse.next_seq, 4, "浏览页的水位也是 change_seq");
}

// ---------------------------------------------------------------------------
// H1：history 分页批量化（三条方向各一条 JOIN，不再逐行查 meta）
// ---------------------------------------------------------------------------

/// 造出“历史行还在、`items` 行已被硬删”的漂移态。
///
/// 正常路径下 `history.item_id` 的外键是 `ON DELETE CASCADE`（删 items 会连历史一起
/// 删），所以只能临时关掉外键来复现。批量 SQL 用 LEFT JOIN + `deleted` 兜底：这种
/// “半行”既不能让分页报 NULL 类型错误，也不能被静默少一行（真实世界里它可能来自
/// 外部工具改库或旧库迁移，属于防御性覆盖）。
///
/// `pub(super)`：`filter_tests`（F2 的过滤用例）也要造同一个漂移态。
pub(super) fn hard_delete_items_row(store: &Store, item_id: &str) {
	store
		.conn
		.pragma_update(None, "foreign_keys", false)
		.unwrap();
	store
		.conn
		.execute("DELETE FROM items WHERE item_id=?1", params![item_id])
		.unwrap();
	store
		.conn
		.pragma_update(None, "foreign_keys", true)
		.unwrap();
}

/// H1 ①：meta 被硬删（`items` 行没了）时首拉不得报错，也不得把幽灵条目放进
/// `items`；该历史行归入 `deleted`（外壳据此移除它）。
#[test]
fn first_pull_reports_history_row_whose_meta_was_hard_deleted() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	for i in 0..3_i64 {
		let mut meta = test_item_meta(&format!("item-{i:02}"), &format!("sha-{i:02}"));
		meta.created_ts_ms = i;
		store.insert_meta_and_history("acct", &meta, i).unwrap();
	}
	hard_delete_items_row(&store, "item-01");
	let reader = StoreReader::open(dir.path());

	let page = reader
		.list_history_page("acct", None, None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		page.items
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>(),
		vec!["item-02", "item-00"],
		"meta 已被硬删的行不得出现在 items（其余行仍按倒序返回）"
	);
	assert_eq!(
		page.deleted,
		vec!["item-01".to_string()],
		"meta 缺失 → 归入 deleted（不再静默丢行）"
	);
	assert_eq!(page.next_seq, 3, "水位不受影响");
	assert_eq!(page.prev_seq, None);
	assert!(!page.has_more);
}

/// H1 ②：一页里同时有「已软删」「已硬删」「正常」三种行时归属必须正确 ——
/// 首拉/浏览与增量两条路径都只遍历一次结果集，判定不得串台。
#[test]
fn page_mixes_soft_deleted_hard_deleted_and_live_rows() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	// history_id 1/2/3 ↔ item-00/item-01/item-02。
	for i in 0..3_i64 {
		let mut meta = test_item_meta(&format!("item-{i:02}"), &format!("sha-{i:02}"));
		meta.created_ts_ms = i;
		store.insert_meta_and_history("acct", &meta, i).unwrap();
	}
	assert!(store.soft_delete_item("acct", "item-00", 10).unwrap());
	hard_delete_items_row(&store, "item-02");
	let reader = StoreReader::open(dir.path());

	// 首拉（history_id 倒序）：3=硬删、2=正常、1=软删。
	let page = reader
		.list_history_page("acct", None, None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		page.items
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>(),
		vec!["item-01"],
		"只有「正常」行进 items"
	);
	assert_eq!(
		page.deleted,
		vec!["item-02".to_string(), "item-00".to_string()],
		"倒序：硬删(history_id 3) 排在软删(history_id 1) 之前"
	);

	// 增量（change_seq 升序折叠）：after_seq=1 → 变更 2/3/4（insert 01/02 + delete 00）。
	let delta = reader
		.list_history_page("acct", Some(1), None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		delta
			.items
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>(),
		vec!["item-01"]
	);
	assert_eq!(
		delta.deleted,
		vec!["item-02".to_string(), "item-00".to_string()],
		"按首次出现的 change_seq 保序：硬删的 item-02(seq 3) 先于软删的 item-00(seq 4)"
	);
	assert_eq!(delta.next_seq, 4);
	for item in &delta.items {
		assert!(
			!delta.deleted.contains(&item.item_id),
			"同一 item 不得同时出现在 items 与 deleted：{}",
			item.item_id
		);
	}
}
