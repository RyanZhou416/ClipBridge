use super::common::*;

use crate::store::HistoryFilter;

#[test]
fn list_history_orders_newest_first() {
	let (core, _dirs) = mk_core("history", 1_000_000, 1_i64 << 60);

	let ts1 = crate::util::now_ms();
	let m1 = core
		.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Text {
			text_utf8: "older".to_string(),
			ts_ms: ts1,
		})
		.unwrap();

	let ts2 = ts1 + 10;
	let m2 = core
		.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Text {
			text_utf8: "newer".to_string(),
			ts_ms: ts2,
		})
		.unwrap();

	let list = core.list_history(10).unwrap();
	assert!(list.len() >= 2);

	// newest first
	assert_eq!(list[0].item_id, m2.item_id);
	assert_eq!(list[1].item_id, m1.item_id);
}

fn history_page_item_ids(page: &serde_json::Value) -> Vec<String> {
	page["items"]
		.as_array()
		.expect("items 必须是数组")
		.iter()
		.map(|item| {
			item["item_id"]
				.as_str()
				.expect("items[].item_id")
				.to_string()
		})
		.collect()
}

/// A4（§4.5.4）：`Core::list_history_page` 的**双向 keyset** 契约。
///
/// 复刻 `shell-owner` 在 A3 发现的场景：只有 `after_seq` 时，`has_more=true`
/// 却没有任何入口取到更旧行 —— 现在用 `prev_seq` 作为下一次的 `before_seq`。
#[test]
fn list_history_page_supports_bidirectional_keyset() {
	let (core, _dirs) = mk_core("history-pages", 1_000_000, 1_i64 << 60);
	let base = crate::util::now_ms();
	let mut ingests = Vec::new();
	for i in 0..5_i64 {
		let meta = core
			.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Text {
				text_utf8: format!("history page {i}"),
				ts_ms: base + i,
			})
			.unwrap();
		ingests.push(meta.item_id);
	}

	// 1. 首拉：最新 2 条（倒序）+ prev_seq 供向后翻页；JSON 字段齐全。
	let first = core
		.list_history_page(None, None, 2, &HistoryFilter::default())
		.unwrap();
	for key in ["items", "deleted", "next_seq", "prev_seq", "has_more"] {
		assert!(
			first.get(key).is_some(),
			"list_history_page 缺字段 `{key}`：{first}"
		);
	}
	assert_eq!(first["next_seq"].as_i64(), Some(5));
	assert_eq!(first["has_more"].as_bool(), Some(true));
	assert_eq!(
		history_page_item_ids(&first),
		vec![ingests[4].clone(), ingests[3].clone()],
		"首拉必须倒序（最新在前）"
	);
	let prev = first["prev_seq"]
		.as_i64()
		.expect("还有更旧行时必须返回 prev_seq");
	assert_eq!(prev, 4, "prev_seq = 本页最小 history_id");

	// 2. 第 2 页：before_seq = 上一页 prev_seq → history_id 3/2，且不重复。
	let second = core
		.list_history_page(None, Some(prev), 2, &HistoryFilter::default())
		.unwrap();
	let second_ids = history_page_item_ids(&second);
	assert_eq!(second_ids, vec![ingests[2].clone(), ingests[1].clone()]);
	assert_eq!(
		second["next_seq"].as_i64(),
		Some(5),
		"浏览页不得推低增量水位"
	);
	assert_eq!(second["has_more"].as_bool(), Some(true));
	assert_eq!(second["prev_seq"].as_i64(), Some(2));
	let first_ids = history_page_item_ids(&first);
	assert!(
		!second_ids.iter().any(|id| first_ids.contains(id)),
		"向后翻页不得重复上一页的条目"
	);

	// 3. 第 3 页：只剩 1 条 → has_more=false、prev_seq=null（没有更旧行）。
	let third = core
		.list_history_page(
			None,
			second["prev_seq"].as_i64(),
			2,
			&HistoryFilter::default(),
		)
		.unwrap();
	assert_eq!(history_page_item_ids(&third), vec![ingests[0].clone()]);
	assert_eq!(third["has_more"].as_bool(), Some(false));
	assert!(
		third["prev_seq"].is_null(),
		"到最旧后 prev_seq 必须是 null（不是伪造 0）"
	);

	// 4. 增量方向：after_seq=3 只回新条目（升序），prev_seq=null。
	let delta = core
		.list_history_page(Some(3), None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		history_page_item_ids(&delta),
		vec![ingests[3].clone(), ingests[4].clone()],
		"增量必须是升序、只含 history_id > 3 的条目"
	);
	assert!(delta["prev_seq"].is_null(), "增量方向不返回浏览游标");

	// 5. 双向混用：互斥 → Err（外壳传错必须显式失败，不能静默挑一个方向）。
	let error = core
		.list_history_page(Some(1), Some(2), 10, &HistoryFilter::default())
		.expect_err("after_seq 与 before_seq 同时给必须失败");
	assert!(
		format!("{error:#}").contains("互斥"),
		"错误必须说清两个方向互斥（实际: {error:#}）"
	);
}

/// CF2（§4.5.6）：`after_seq` 是 **`change_seq`** 水位，不是 `history_id` 插入序。
///
/// 复刻本任务的核心缺陷：删掉一条**旧**条目（`history_id` 小于水位）之后，旧的
/// `history_id > after_seq` 扫描永远看不到这条删除；改为扫 `history_changes` 后，
/// 增量方向必须在 `deleted` 里给出它。首拉的 `next_seq` 同时改为 `MAX(change_seq)`。
#[test]
fn list_history_page_incremental_sees_deletes_of_old_items() {
	let (core, _dirs) = mk_core("history-changes", 1_000_000, 1_i64 << 60);
	let base = crate::util::now_ms();
	let mut ingests = Vec::new();
	for i in 0..4_i64 {
		let meta = core
			.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Text {
				text_utf8: format!("change log {i}"),
				ts_ms: base + i,
			})
			.unwrap();
		ingests.push(meta.item_id);
	}

	// 首拉：next_seq = MAX(change_seq)（4 条 insert），与 history_id 水位同值但**同源已换**。
	let first = core
		.list_history_page(None, None, 10, &HistoryFilter::default())
		.unwrap();
	let watermark = first["next_seq"].as_i64().expect("next_seq 必须是数字");
	assert_eq!(watermark, 4, "首拉水位 = MAX(change_seq)");
	assert_eq!(first["deleted"].as_array().expect("deleted 数组").len(), 0);

	// 删掉最旧的一条（history_id = 1 < 水位 4）：旧的 history_id 扫描不可能发现它。
	core.delete_item_local(&ingests[0]).unwrap();

	let delta = core
		.list_history_page(Some(watermark), None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		delta["deleted"].as_array().expect("deleted 数组"),
		&vec![serde_json::json!(ingests[0])],
		"旧条目的删除必须出现在增量结果里（本任务的核心修复）: {delta}"
	);
	assert!(
		history_page_item_ids(&delta).is_empty(),
		"没有新插入时 items 必须为空: {delta}"
	);
	assert_eq!(
		delta["next_seq"].as_i64(),
		Some(watermark + 1),
		"水位前进到这条 delete 变更"
	);
	assert!(
		delta["prev_seq"].is_null(),
		"增量方向不返回浏览游标（prev_seq = null）"
	);

	// 追平之后：没有新变更 → 空结果、水位不前进（不会重复报同一条删除）。
	let caught_up = core
		.list_history_page(Some(watermark + 1), None, 10, &HistoryFilter::default())
		.unwrap();
	assert!(
		history_page_item_ids(&caught_up).is_empty(),
		"追平后不应再有新条目: {caught_up}"
	);

	assert_eq!(
		caught_up["deleted"].as_array().expect("deleted 数组").len(),
		0
	);
	assert_eq!(caught_up["next_seq"].as_i64(), Some(watermark + 1));

	// 浏览方向不受影响：仍是 history_id keyset 倒序 + 软删项进 deleted。
	let browsed = core
		.list_history_page(None, None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		browsed["deleted"].as_array().expect("deleted 数组").len(),
		1,
		"浏览/首拉方向继续从 history 视图报软删"
	);

	core.shutdown();
}

// ============================================================================
// B5：分页查询的关闭守卫（D3）与 `list_history` 去游标（D5）
// ============================================================================

/// B5/D5（回归）：`Core::list_history` 只保留 `limit`（cursor 参数已删除）。
///
/// 旧 cursor 是**单列** keyset（`h.sort_ts_ms < cursor`），而排序键是
/// `(sort_ts_ms DESC, history_id DESC)` 复合键：同一毫秒有多行时 `<` 会把整批
/// 同行值的行漏掉（“翻页丢行”）。cursor 接口已删除，分页只走
/// [`crate::api::Core::list_history_page`]；这里用“同毫秒多行”固定 limit 查询的
/// 不丢行与稳定排序。
#[test]
fn list_history_without_cursor_keeps_rows_sharing_one_sort_ts() {
	let (core, _dirs) = mk_core("history-no-cursor", 50_000, 1_i64 << 40);
	// 5 次摄入全部用同一个 `ts_ms`：`history.sort_ts_ms` 固定取 `created_ts_ms`，
	// 因此 5 行的排序键第一列完全相同（旧 cursor 的 `<` 会整批漏掉它们）。
	let sort_ts = crate::util::now_ms();
	let mut ingested = Vec::new();
	for i in 0..5 {
		let meta = core
			.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Text {
				text_utf8: format!("same-millisecond row {i}"),
				ts_ms: sort_ts,
			})
			.expect("ingest must succeed");
		assert_eq!(
			meta.created_ts_ms, sort_ts,
			"前提：5 行的 sort_ts_ms（created_ts_ms）必须相同"
		);
		ingested.push(meta.item_id);
	}

	let list = core.list_history(10).expect("list_history(limit)");
	assert_eq!(
		list.len(),
		5,
		"同一毫秒的 5 行必须全部返回（旧的单列 cursor 会把整批漏掉）"
	);
	let got: Vec<&str> = list.iter().map(|meta| meta.item_id.as_str()).collect();
	let expected: Vec<&str> = ingested.iter().rev().map(String::as_str).collect();
	assert_eq!(
		got, expected,
		"sort_ts_ms 相同时必须按 history_id 倒序稳定排序"
	);

	core.shutdown();
}

/// B5/D3（回归）：两条 §4.5.4 分页查询在关闭后必须拒绝。
///
/// 它们曾经绕过关守：`list_history_page` 直接读只读连接池、`list_peers_page` 直接
/// 读内存投影，shutdown 之后仍会返回“看起来正常”的旧快照（与 `api/queries.rs`
/// 的查询不一致）。修复后两条都先过 `ensure_query_ready`，返回同一条统一错误。
#[test]
fn page_queries_reject_after_shutdown() {
	let (core, _dirs) = mk_core("page-query-shutdown", 50_000, 1_i64 << 40);
	let ts = crate::util::now_ms();
	core.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Text {
		text_utf8: "before shutdown".to_string(),
		ts_ms: ts,
	})
	.expect("ingest");
	// 关闭前两条查询都必须照常可用（守卫不得拦住正常路径）。
	core.list_history_page(None, None, 10, &HistoryFilter::default())
		.expect("list_history_page before shutdown");
	core.list_peers_page(None)
		.expect("list_peers_page before shutdown");

	core.shutdown();

	let cases = [
		(
			"list_history_page",
			core.list_history_page(None, None, 10, &HistoryFilter::default())
				.unwrap_err(),
		),
		("list_peers_page", core.list_peers_page(None).unwrap_err()),
	];
	for (name, error) in cases {
		let message = format!("{error:#}");
		assert!(
			message.contains("shutdown") || message.contains("关闭"),
			"{name} 关闭后必须返回统一错误（实际: {message}）"
		);
	}
}

// ============================================================================
// F2：`cb_list_history` 的四个过滤字段（kind / device_id / from_ms / to_ms）
// ============================================================================

/// F2（§4.5.4）：过滤在 API 层生效，且**不改变** keyset 游标语义
/// （`has_more` / `prev_seq` 只由匹配行决定）；时间范围是**闭区间**。
#[test]
fn list_history_page_filters_by_kind_device_and_closed_time_range() {
	let (core, _dirs) = mk_core("history-filters", 1_000_000, 1_i64 << 60);
	let base = crate::util::now_ms();

	// 4 条 text（ts = base..base+3）+ 2 条 image（ts = base+10/base+11）。
	let mut texts = Vec::new();
	for i in 0..4_i64 {
		let meta = core
			.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Text {
				text_utf8: format!("filter text {i}"),
				ts_ms: base + i,
			})
			.unwrap();
		texts.push(meta);
	}
	for i in 0..2_u8 {
		core.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Image {
			bytes: vec![0x89, b'P', b'N', b'G', i],
			mime: "image/png".to_string(),
			ts_ms: base + 10 + i64::from(i),
		})
		.unwrap();
	}

	let text_filter = HistoryFilter {
		kind: Some(crate::model::ItemKind::Text),
		..HistoryFilter::default()
	};

	// 1. 过滤 + 连续翻页：倒序取 text，连续两页不重不漏。
	let page1 = core.list_history_page(None, None, 2, &text_filter).unwrap();
	assert_eq!(
		history_page_item_ids(&page1),
		vec![texts[3].item_id.clone(), texts[2].item_id.clone()],
		"kind=text 过滤：image 行不占页（{page1}）"
	);
	assert_eq!(page1["has_more"].as_bool(), Some(true), "还有更旧的 text");
	let prev = page1["prev_seq"].as_i64().expect("还有更旧行 → prev_seq");
	let page2 = core
		.list_history_page(None, Some(prev), 2, &text_filter)
		.unwrap();
	assert_eq!(
		history_page_item_ids(&page2),
		vec![texts[1].item_id.clone(), texts[0].item_id.clone()]
	);
	assert_eq!(
		page2["has_more"].as_bool(),
		Some(false),
		"匹配行取完 → has_more=false（先取页再筛会误报 true）"
	);
	assert!(page2["prev_seq"].is_null());

	// 2. 时间范围闭区间：from=texts[1]、to=texts[2] → 恰好命中这两条。
	let ranged = core
		.list_history_page(
			None,
			None,
			10,
			&HistoryFilter {
				from_ms: Some(texts[1].created_ts_ms),
				to_ms: Some(texts[2].created_ts_ms),
				..HistoryFilter::default()
			},
		)
		.unwrap();
	assert_eq!(
		history_page_item_ids(&ranged),
		vec![texts[2].item_id.clone(), texts[1].item_id.clone()],
		"from_ms..=to_ms 是闭区间（等于两端点都命中）；image 在范围外"
	);

	// 3. device_id 过滤：本机 ingest 的 owner 就是 cfg.device_id。
	let own_device = core
		.list_history_page(
			None,
			None,
			10,
			&HistoryFilter {
				device_id: Some("dev-1"),
				..HistoryFilter::default()
			},
		)
		.unwrap();
	assert_eq!(
		own_device["items"].as_array().expect("items 数组").len(),
		6,
		"本机条目全部属于 cfg.device_id"
	);
	let other_device = core
		.list_history_page(
			None,
			None,
			10,
			&HistoryFilter {
				device_id: Some("dev-unknown"),
				..HistoryFilter::default()
			},
		)
		.unwrap();
	assert!(
		history_page_item_ids(&other_device).is_empty(),
		"不存在的来源设备 → 空页（不是忽略该条件）"
	);

	// 4. 反向区间是参数错误（FFI 侧映射 INVALID_MESSAGE）。
	let error = core
		.list_history_page(
			None,
			None,
			10,
			&HistoryFilter {
				from_ms: Some(base + 10),
				to_ms: Some(base),
				..HistoryFilter::default()
			},
		)
		.expect_err("from_ms > to_ms 必须报错");
	assert!(
		format!("{error:#}").contains("from_ms"),
		"错误必须点名 from_ms（实际: {error:#}）"
	);

	// 5. 不过滤 = 与 F2 之前完全一致（6 条全部返回，倒序）。
	let unfiltered = core
		.list_history_page(None, None, 10, &HistoryFilter::default())
		.unwrap();
	assert_eq!(
		unfiltered["items"].as_array().expect("items 数组").len(),
		6,
		"不带过滤字段时返回全部条目（回归）"
	);
	assert_eq!(
		unfiltered["deleted"]
			.as_array()
			.expect("deleted 数组")
			.len(),
		0,
		"不过滤时没有删除行"
	);

	core.shutdown();
}
