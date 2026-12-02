// cb_core/src/store/reader/filter_tests.rs
//
// F2：`cb_list_history` 的 kind / device_id / from_ms / to_ms 过滤用例。
//
// 拆分原因：G9（§4.3.4）单文件 600 行硬预算；本文件从 `page_tests.rs` 搬出。

use super::*;
use crate::store::test_util::*;

// ---------------------------------------------------------------------------
// F2：过滤字段（kind / device_id / from_ms / to_ms）
//
// 判据的核心是“过滤不能破坏 keyset”：`limit+1` 取的是**匹配行**的连续一段，
// 所以 `has_more` / `prev_seq` / `next_seq` 必须只由匹配行决定。先取页再筛会
// 同时弄坏这三者，下面的“匹配行刚好等于 limit”“匹配行比 limit 少”两个断言
// 就是专门钉这个的。
// ---------------------------------------------------------------------------

/// 6 条历史（`history_id` 1..=6 ↔ item-00..item-05）：text/image 交替，
/// `created_ts_ms` = 100/110/…/150，来源设备 peer-a（i%3==0）/ peer-b 交替。
fn mixed_kind_reader(dir: &std::path::Path) -> StoreReader {
	let mut store = Store::open(dir).unwrap();
	for i in 0..6_i64 {
		let mut meta = test_item_meta(&format!("item-{i:02}"), &format!("sha-{i:02}"));
		meta.created_ts_ms = 100 + i * 10;
		meta.kind = if i % 2 == 0 {
			ItemKind::Text
		} else {
			ItemKind::Image
		};
		meta.source_device_id = if i % 3 == 0 { "peer-a" } else { "peer-b" }.to_string();
		store.insert_meta_and_history("acct", &meta, i).unwrap();
	}
	StoreReader::open(dir)
}

fn kind_filter(kind: ItemKind) -> HistoryFilter<'static> {
	HistoryFilter {
		kind: Some(kind),
		..HistoryFilter::default()
	}
}

fn page_ids(page: &HistoryPage) -> Vec<&str> {
	page.items
		.iter()
		.map(|meta| meta.item_id.as_str())
		.collect()
}

/// F2 ①：`kind` 过滤下连续翻页不重不漏，且 `has_more` / `prev_seq` 只由匹配行决定。
#[test]
fn history_page_filters_by_kind_without_breaking_keyset() {
	let dir = tempfile::tempdir().unwrap();
	let reader = mixed_kind_reader(dir.path());
	let text = kind_filter(ItemKind::Text);

	// 第 1 页（limit=2）：倒序取最旧的两条 text —— 中间的 image 行被跳过。
	let page1 = reader
		.list_history_page("acct", None, None, 2, &text)
		.unwrap();
	assert_eq!(
		page_ids(&page1),
		vec!["item-04", "item-02"],
		"过滤后一页仍是匹配行的连续一段（image 行不占页）"
	);
	assert!(page1.has_more, "还有更旧的 text 行");
	assert_eq!(
		page1.prev_seq,
		Some(3),
		"prev_seq = 本页最小 history_id（item-02 是 3），而不是被跳过的 image 行"
	);

	// 第 2 页：只剩 item-00；匹配行取完 → has_more 必须是 false、不再给游标。
	let page2 = reader
		.list_history_page("acct", None, page1.prev_seq, 2, &text)
		.unwrap();
	assert_eq!(page_ids(&page2), vec!["item-00"]);
	assert!(
		!page2.has_more,
		"匹配行已取完：has_more 必须 false（先取页再筛会误报 true）"
	);
	assert_eq!(page2.prev_seq, None, "到最旧后不再给浏览游标");

	// 两页拼起来 = 全部 text、无重复、无遗漏。
	let mut seen: Vec<&str> = page_ids(&page1);
	seen.extend(page_ids(&page2));
	assert_eq!(seen, vec!["item-04", "item-02", "item-00"]);
	seen.sort_unstable();
	seen.dedup();
	assert_eq!(seen.len(), 3, "过滤翻页不得重复/漏行");

	// 匹配行数（3）刚好等于 limit：一次取全且 has_more=false —— 未筛的 6 行里
	// 还有更旧的行，但凡按“未筛行数”算 has_more 就会在这里误报。
	let all = reader
		.list_history_page("acct", None, None, 3, &text)
		.unwrap();
	assert_eq!(page_ids(&all), vec!["item-04", "item-02", "item-00"]);
	assert!(!all.has_more, "limit 刚好覆盖全部匹配行 → 没有下一页");
	assert_eq!(all.prev_seq, None);

	// 过滤到“空集”的 kind 组合：image 也只有 3 条，仍不重复。
	let image = kind_filter(ItemKind::Image);
	let images = reader
		.list_history_page("acct", None, None, 10, &image)
		.unwrap();
	assert_eq!(page_ids(&images), vec!["item-05", "item-03", "item-01"]);
	assert!(!images.has_more);
}

/// F2 ②：时间范围是**闭区间** `from_ms..=to_ms`（两端都命中），空区间返回空页
/// 而不是错误；`from_ms > to_ms` 是参数错误。
#[test]
fn history_page_filter_time_range_is_closed_on_both_ends() {
	let dir = tempfile::tempdir().unwrap();
	let reader = mixed_kind_reader(dir.path());

	// 两端都含：ts 110/120/130 的行都在（等于 from_ms 与等于 to_ms 都命中）。
	let ranged = reader
		.list_history_page(
			"acct",
			None,
			None,
			10,
			&HistoryFilter {
				from_ms: Some(110),
				to_ms: Some(130),
				..HistoryFilter::default()
			},
		)
		.unwrap();
	assert_eq!(
		page_ids(&ranged),
		vec!["item-03", "item-02", "item-01"],
		"from_ms..=to_ms 是闭区间：等于两端点的时间戳必须命中"
	);
	assert_eq!(ranged.next_seq, 6, "浏览页仍报账号 MAX(change_seq)");
	assert!(!ranged.has_more);

	// 单点区间（from == to）合法。
	let point = reader
		.list_history_page(
			"acct",
			None,
			None,
			10,
			&HistoryFilter {
				from_ms: Some(120),
				to_ms: Some(120),
				..HistoryFilter::default()
			},
		)
		.unwrap();
	assert_eq!(
		page_ids(&point),
		vec!["item-02"],
		"from_ms == to_ms 是单点闭区间"
	);

	// 落在行与行之间的空区间：不是错误，返回空页（水位照旧给）。
	let between = reader
		.list_history_page(
			"acct",
			None,
			None,
			10,
			&HistoryFilter {
				from_ms: Some(121),
				to_ms: Some(129),
				..HistoryFilter::default()
			},
		)
		.unwrap();
	assert_eq!(page_ids(&between).len(), 0, "区间内没有行 → 空页");
	assert_eq!(between.deleted.len(), 0, "空区间页没有 deleted 行");
	assert!(!between.has_more);
	assert_eq!(between.prev_seq, None);
	assert_eq!(between.next_seq, 6, "空过滤页仍报账号水位");

	// 上界早于所有行。
	let too_old = reader
		.list_history_page(
			"acct",
			None,
			None,
			10,
			&HistoryFilter {
				from_ms: Some(0),
				to_ms: Some(99),
				..HistoryFilter::default()
			},
		)
		.unwrap();
	assert_eq!(page_ids(&too_old).len(), 0, "上界早于所有行 → 空页");

	// 反向区间是**参数错误**，绝不当成“查不到行”。
	let error = reader
		.list_history_page(
			"acct",
			None,
			None,
			10,
			&HistoryFilter {
				from_ms: Some(200),
				to_ms: Some(100),
				..HistoryFilter::default()
			},
		)
		.expect_err("from_ms > to_ms 必须报错（空区间不是“没有历史”）");
	assert!(
		format!("{error:#}").contains("from_ms"),
		"错误必须点名 from_ms（实际: {error:#}）"
	);
}

/// F2 ③：`device_id` 过滤（`items.owner_device_id`）可与 `kind` 组合。
#[test]
fn history_page_filters_by_owner_device() {
	let dir = tempfile::tempdir().unwrap();
	let reader = mixed_kind_reader(dir.path());

	// peer-a 拥有 item-00（text）/ item-03（image）。
	let peer_a = reader
		.list_history_page(
			"acct",
			None,
			None,
			10,
			&HistoryFilter {
				device_id: Some("peer-a"),
				..HistoryFilter::default()
			},
		)
		.unwrap();
	assert_eq!(page_ids(&peer_a), vec!["item-03", "item-00"]);

	// 组合过滤：peer-a 且 text → 只剩 item-00。
	let peer_a_text = reader
		.list_history_page(
			"acct",
			None,
			None,
			10,
			&HistoryFilter {
				kind: Some(ItemKind::Text),
				device_id: Some("peer-a"),
				..HistoryFilter::default()
			},
		)
		.unwrap();
	assert_eq!(page_ids(&peer_a_text), vec!["item-00"]);

	// 不存在的设备 → 空页（不是“忽略该条件”）。
	let unknown = reader
		.list_history_page(
			"acct",
			None,
			None,
			10,
			&HistoryFilter {
				device_id: Some("peer-unknown"),
				..HistoryFilter::default()
			},
		)
		.unwrap();
	assert_eq!(page_ids(&unknown).len(), 0, "不存在的设备 → 空页");
	assert!(!unknown.has_more);

	// 来源设备只有 peer-a / peer-b：数量加起来等于全量。
	let peer_b = reader
		.list_history_page(
			"acct",
			None,
			None,
			10,
			&HistoryFilter {
				device_id: Some("peer-b"),
				..HistoryFilter::default()
			},
		)
		.unwrap();
	assert_eq!(page_ids(&peer_b).len() + page_ids(&peer_a).len(), 6);
}

/// F2 ④：过滤不改变软删/硬删的归属——匹配过滤的软删行仍以 `deleted` 报出，
/// 而 `items` 行已被硬删的历史行无法参与 kind 判定（带过滤时不出现）。
#[test]
fn filtered_page_keeps_soft_delete_and_drops_unclassifiable_hard_deletes() {
	let dir = tempfile::tempdir().unwrap();
	let reader = mixed_kind_reader(dir.path());
	let mut store = Store::open(dir.path()).unwrap();
	// 软删一条 text（item-02）：它的 items 行还在，所以仍能判定“匹配 text”。
	assert!(store.soft_delete_item("acct", "item-02", 10).unwrap());
	// 硬删一条 image（item-01）的 items 行：history 行还在、kind 已不可知。
	super::page_tests::hard_delete_items_row(&store, "item-01");

	let text = kind_filter(ItemKind::Text);
	let filtered = reader
		.list_history_page("acct", None, None, 10, &text)
		.unwrap();
	assert_eq!(
		page_ids(&filtered),
		vec!["item-04", "item-00"],
		"软删的 text 行不进 items"
	);
	assert_eq!(
		filtered.deleted,
		vec!["item-02".to_string()],
		"匹配过滤的软删行仍以 deleted 报出（软删路径不变）"
	);
	assert!(
		!filtered.deleted.iter().any(|item_id| item_id == "item-01"),
		"items 行已被硬删的历史行无法参与 kind 判定，带过滤时不会出现在 deleted（已文档化）"
	);

	// 不带过滤时两条都照旧报出：过滤只是“用 items 侧条件缩小结果”。
	let unfiltered = reader
		.list_history_page("acct", None, None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		unfiltered.deleted,
		vec!["item-02".to_string(), "item-01".to_string()],
		"不带过滤字段时硬删/软删的归属与 F2 之前逐行一致（倒序：软删 hid 3 在前）"
	);
}

/// F2 ⑤：增量方向同样按 `items` 条件过滤 `history_changes`，`next_seq` 只推进到
/// 本页**最后一条匹配变更**——被过滤掉的变更下次重扫，绝不漏行。
#[test]
fn filtered_incremental_page_never_loses_matching_changes() {
	let dir = tempfile::tempdir().unwrap();
	let reader = mixed_kind_reader(dir.path());
	let text = kind_filter(ItemKind::Text);

	// 6 条 insert（change 1..=6）：text = item-00/02/04（change 1/3/5）。
	// `after_seq = Some(0)` 是“首拉水位”（等同未指定，走浏览方向），所以增量这里
	// 从 1 起扫：change 2（image）必须被过滤，且不占水位。
	let first = reader
		.list_history_page("acct", Some(1), None, 10, &text)
		.unwrap();
	assert_eq!(
		page_ids(&first),
		vec!["item-02", "item-04"],
		"增量只报匹配 kind 的插入（change_seq 升序，image 变更被过滤）"
	);
	assert_eq!(
		first.next_seq, 5,
		"水位推进到最后一条匹配变更（change 2/6 的 image 变更被跳过）"
	);
	assert!(!first.has_more);

	// 用这个水位再拉一次：没有新的匹配变更，水位不动（重扫被过滤的变更幂等）。
	let caught_up = reader
		.list_history_page("acct", Some(first.next_seq), None, 10, &text)
		.unwrap();
	assert_eq!(page_ids(&caught_up).len(), 0);
	assert_eq!(caught_up.deleted.len(), 0, "追平后没有新的匹配变更");
	assert_eq!(caught_up.next_seq, first.next_seq);

	// 之后一次性追加 image（change 7）+ text（change 8）：水位停滞也**不会漏掉**
	// 新出现的 text 行（跳过的那条 image 变更只是被重新扫过一遍）。
	let mut store = Store::open(dir.path()).unwrap();
	let mut late_image = test_item_meta("item-06", "sha-06");
	late_image.kind = ItemKind::Image;
	late_image.created_ts_ms = 200;
	store
		.insert_meta_and_history("acct", &late_image, 7)
		.unwrap();
	let mut late_text = test_item_meta("item-07", "sha-07");
	late_text.created_ts_ms = 210;
	store
		.insert_meta_and_history("acct", &late_text, 8)
		.unwrap();

	let delta = reader
		.list_history_page("acct", Some(caught_up.next_seq), None, 10, &text)
		.unwrap();
	assert_eq!(page_ids(&delta), vec!["item-07"]);
	assert_eq!(delta.next_seq, 8, "水位推进到这条 text 变更");

	// 匹配过滤的软删同样被增量发现；不匹配的软删（image）不会出现在这个人视图里。
	assert!(store.soft_delete_item("acct", "item-02", 9).unwrap());
	assert!(store.soft_delete_item("acct", "item-03", 10).unwrap());
	let deleted_delta = reader
		.list_history_page("acct", Some(delta.next_seq), None, 10, &text)
		.unwrap();
	assert_eq!(
		deleted_delta.deleted,
		vec!["item-02".to_string()],
		"只报匹配 kind 的删除（item-03 是 image）"
	);
	assert_eq!(deleted_delta.next_seq, 9);
}
