// cb_core/src/store/reader/assemble.rs
//
// 机械拆分（§4.3.4 / G9 600 行硬预算）：本文件内容从 `store/reader.rs` **原样搬出**
// （纯移动，零行为变更）。归属：分页结果的行投影/折叠（不再逐行查库的 N+1 修复）。
//
// 留在 `reader.rs` 的是连接池与三条方向的分页 SQL；这里只把“一页行 → items/deleted”
// 的判定集中成一处，避免两条方向的可见性判据漂移。

use super::*;

use crate::store::schema::changes;

/// 浏览/首拉方向的行投影（`history.is_deleted=1` → `deleted`）。
///
/// 单趟遍历，不再逐行查库（N+1 已消除）。`is_deleted=0` 但 meta 已被硬删除的行
/// 同样归入 `deleted`：外壳据此移除幽灵条目，而不是留一条永远点不开的行。
pub(super) fn assemble_history_page(rows: Vec<BrowseRow>) -> (Vec<ItemMeta>, Vec<String>) {
	let mut items = Vec::new();
	let mut deleted = Vec::new();
	for (_history_id, item_id, is_deleted, meta) in rows {
		match (is_deleted, meta) {
			(false, Some(meta)) => items.push(meta),
			_ => deleted.push(item_id),
		}
	}
	(items, deleted)
}

/// 增量方向的变更折叠：按 `change_seq` 顺序得出每个 `item_id` 的**当前终态**。
///
/// 同一 `item_id` 在一页里可能出现多次（insert → delete → 再次 insert，例如保留
/// 策略硬删后同一 id 的元数据又被广播一次）。这里按变更顺序折叠、按首次出现保序：
/// 终态可见 → `items`，终态不可见 → `deleted`，因此外壳把 `items` 当 upsert、
/// `deleted` 当移除即可，不会同时出现在两个列表里。
///
/// `kind=insert` 只说明“当时插入过”，还要看 JOIN 带回来的当前可见性：
/// `history.is_deleted` 为 `None`（已被硬删）或 `Some(1)`（已软删）都算不可见；
/// 可见但 `meta` 为 `None`（`items`/`content_cache` 已被回收）也保守地报删除，
/// 避免外壳残留幽灵条目。
pub(super) fn assemble_change_page(rows: Vec<ChangeRow>) -> (Vec<ItemMeta>, Vec<String>) {
	// 一页最多 500 条：`order` 保序去重、`terminal` 记终态（两次 O(1) 查表）。
	let mut order: Vec<String> = Vec::new();
	let mut terminal: HashMap<String, (bool, Option<ItemMeta>)> = HashMap::new();
	for (_seq, item_id, kind, history_is_deleted, meta) in rows {
		if !terminal.contains_key(&item_id) {
			order.push(item_id.clone());
		}
		// 目前只有 insert(0)/delete(1)；未知 kind 按“插入”处理（再看当前可见性），
		// 这是更保守的一侧：宁可多给一条可见条目，也不要漏掉一条真实删除。
		let visible =
			kind != changes::HISTORY_CHANGE_DELETE && matches!(history_is_deleted, Some(0));
		terminal.insert(item_id, (visible, meta));
	}

	let mut items = Vec::new();
	let mut deleted = Vec::new();
	for item_id in order {
		match terminal.remove(&item_id) {
			// 终态可见且 meta 还在 → upsert；终态不可见/元数据已被回收 → 移除。
			Some((true, Some(meta))) => items.push(meta),
			_ => deleted.push(item_id),
		}
	}
	(items, deleted)
}
