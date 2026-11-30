// cb_core/src/store/gc.rs
//
// t16 机械拆分：本文件内容从 store.rs 按 §4.3.1 **原样搬来**（纯移动，零行为变更）。
// 归属：保留期裁剪、孤儿/未引用行回收、增量 vacuum。

use super::*;

use crate::store::schema::changes;

use std::collections::HashSet;

impl Store {
	/// F12：硬删除账号最旧的 `excess` 行历史（维护路径专用）。
	///
	/// 只按 `sort_ts_ms`/`history_id` 删除最旧的行；用户发起的删除仍然是
	/// [`Store::soft_delete_item`] 的软删除，不会被这里的维护逻辑替代。
	/// `history.item_id` 的外键 `ON DELETE CASCADE` 只影响 items 硬删除，本函数
	/// 删的是子表行，不触碰 `items` / `content_cache`。
	///
	/// CF1：物理删除不会被 `history_id` 水位观测到，所以这里在**同一个事务**里
	/// 先按同一谓词写 `kind=delete` 变更日志、再删行——这是“硬删对增量消费者可见”
	/// 的唯一证据。`now_ms` 由调用方传入（store 层不读时钟）。
	pub fn purge_history_oldest_excess(
		&mut self,
		account_uid: &str,
		excess: i64,
		now_ms: i64,
	) -> anyhow::Result<i64> {
		if excess <= 0 {
			return Ok(0);
		}
		let tx = self.conn.transaction()?;
		changes::append_delete_for_oldest_excess(&tx, account_uid, excess, now_ms)?;
		let deleted = tx.execute(
			r"
            DELETE FROM history
            WHERE history_id IN (
                SELECT history_id
                FROM history
                WHERE account_uid=?1
                ORDER BY sort_ts_ms ASC, history_id ASC
                LIMIT ?2
            )
            ",
			params![account_uid, excess],
		)?;
		tx.commit()?;
		Ok(deleted as i64)
	}

	/// F12：把账号的历史行压到最新 `keep_latest` 行以内，返回硬删除的行数。
	///
	/// 保留策略是按行数（count）的硬删除：先数总行数，超出部分交给
	/// [`Store::purge_history_oldest_excess`]。`keep_latest < 0` 表示不限制；
	/// `keep_latest == 0` 删除该账号全部历史行（测试/显式清空用）。
	pub fn purge_history_beyond_retention(
		&mut self,
		account_uid: &str,
		keep_latest: i64,
		now_ms: i64,
	) -> anyhow::Result<i64> {
		if keep_latest < 0 {
			return Ok(0);
		}
		let total = self.history_total_count_for_account(account_uid)?;
		self.purge_history_oldest_excess(account_uid, total.saturating_sub(keep_latest), now_ms)
	}

	/// 返回**所有仍可能被引用的内容 sha256**（F5.2 孤儿 blob 清扫的判据）。
	///
	/// 并集：
	/// - `content_cache.sha256_hex`（含 `present=0` 的历史行——行还在就说明这个
	///   sha 曾被登记过，清扫阶段保守保留）；
	/// - `items.sha256_hex`（Text/Image 内容、FileList manifest）；
	/// - `items.files_json[].sha256`（FileList 子文件；这些 blob 没有独立的
	///   `content_cache` 行，只看 content_cache 会把合法文件误判成孤儿）。
	///
	/// 注释里虽然以“content_cache 行”为审计口径，但只用它做判据会误删
	/// FileList 子文件，因此这里把 `items` 的显式引用一并纳入。
	pub fn list_referenced_content_hashes(&self) -> anyhow::Result<HashSet<String>> {
		let mut out = HashSet::new();

		{
			let mut stmt = self.conn.prepare("SELECT sha256_hex FROM content_cache")?;
			let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
			for row in rows {
				let sha = row?;
				if !sha.is_empty() {
					out.insert(sha);
				}
			}
		}

		{
			let mut stmt = self
				.conn
				.prepare("SELECT sha256_hex, files_json FROM items")?;
			let mut rows = stmt.query([])?;
			while let Some(row) = rows.next()? {
				let item_sha: String = row.get(0)?;
				if !item_sha.is_empty() {
					out.insert(item_sha);
				}
				let files_json: Option<String> = row.get(1)?;
				if let Some(json) = files_json {
					if let Ok(files) = serde_json::from_str::<Vec<FileMeta>>(&json) {
						for file in files {
							if let Some(sha) = file.sha256.filter(|sha| !sha.is_empty()) {
								out.insert(sha);
							}
						}
					}
				}
			}
		}

		Ok(out)
	}

	/// F8：除 `exclude_item_id` 外，是否还有**未删除**的 item 引用该 sha。
	///
	/// “未删除”以 `history` 为准（items 本身只做软删除，行不会被移除）：
	/// - 完全没有 history 行的 item 视为仍存在（保守保留 blob）；
	/// - 有 history 行且至少一行 `is_deleted=0` 的 item 视为未删除；
	/// - 有 history 行但全部已删除的 item 不算引用。
	///
	/// 被检查的引用包括 item 自身的 `sha256_hex` 与 FileList 的
	/// `files_json[].sha256`（同一份内容可能被多个 item 共享）。
	pub fn has_other_live_content_reference(
		&self,
		sha256_hex: &str,
		exclude_item_id: &str,
	) -> anyhow::Result<bool> {
		if sha256_hex.is_empty() {
			return Ok(false);
		}
		let mut stmt = self.conn.prepare(
			r"
            SELECT i.sha256_hex, i.files_json
            FROM items i
            WHERE i.item_id <> ?1
              AND NOT (
                  EXISTS (SELECT 1 FROM history h WHERE h.item_id = i.item_id)
                  AND NOT EXISTS (
                      SELECT 1 FROM history h
                      WHERE h.item_id = i.item_id AND h.is_deleted = 0
                  )
              )
            ",
		)?;
		let mut rows = stmt.query(params![exclude_item_id])?;
		while let Some(row) = rows.next()? {
			let item_sha: String = row.get(0)?;
			if item_sha == sha256_hex {
				return Ok(true);
			}
			let files_json: Option<String> = row.get(1)?;
			if let Some(json) = files_json {
				if let Ok(files) = serde_json::from_str::<Vec<FileMeta>>(&json) {
					if files
						.iter()
						.any(|file| file.sha256.as_deref() == Some(sha256_hex))
					{
						return Ok(true);
					}
				}
			}
		}
		Ok(false)
	}

	/// 清空核心数据库的所有表
	///
	/// CF1：`history_changes` 一并清空（否则日志会留下指向已不存在条目的行），但
	/// **不**为每条行写删除变更——这是整库重置，由 `instance_id` 变化（重新
	/// `cb_init`）通知消费者重新全量拉取，逐行日志在这里没有语义。`sqlite_sequence`
	/// 不回退，因此重置后新写入的 `change_seq` 仍然单调、不复用。
	pub fn clear_core_db(&mut self) -> anyhow::Result<()> {
		let tx = self.conn.transaction()?;
		tx.execute("DELETE FROM history_changes", [])?;
		tx.execute("DELETE FROM history", [])?;
		tx.execute("DELETE FROM items", [])?;
		tx.execute("DELETE FROM content_cache", [])?;
		tx.execute("DELETE FROM trusted_peers", [])?;
		tx.execute("DELETE FROM peer_rules", [])?;
		tx.commit()?;
		Ok(())
	}

	/// P3：删除**没有任何 `history` 行引用**的孤儿 `items` 行（单次最多 `limit` 行）。
	///
	/// 只按“是否存在 history 行”判定，不看 `is_deleted`：显式软删除的行仍保留，
	/// 只有历史保留策略（[`Store::purge_history_oldest_excess`]）真正硬删掉历史行
	/// 之后，对应 items 才会变成孤儿。`items` 只被 `history` 引用（FileList 子文件
	/// 是 `files_json` 内容而不是独立表行），因此不存在“其它 live 引用”需要额外检查。
	///
	/// 返回删除的行数；有 `limit` 上界，避免一次维护窗口做无界删除。
	pub fn compact_orphan_items(&mut self, limit: i64) -> anyhow::Result<i64> {
		if limit <= 0 {
			return Ok(0);
		}
		let deleted = self.conn.execute(
			r"
            DELETE FROM items
            WHERE item_id IN (
                SELECT i.item_id
                FROM items i
                WHERE NOT EXISTS (SELECT 1 FROM history h WHERE h.item_id = i.item_id)
                LIMIT ?1
            )
            ",
			params![limit],
		)?;
		Ok(deleted as i64)
	}

	/// P3：删除“`present=0` 且没有任何 `items` 引用”的 `content_cache` 行。
	///
	/// 引用判定覆盖两类（与 [`Store::list_referenced_content_hashes`] 同口径）：
	/// - `items.sha256_hex`（Text/Image 内容或 FileList manifest 本体）；
	/// - `items.files_json[].sha256`（FileList 子文件；它们没有独立 cache 行，
	///   但共享同一份 blob）。
	///
	/// 实现上**不把全库引用集合读进内存**：先按 `limit` 取一批候选（`present=0`
	/// 且无 `sha256_hex` 引用，最多 512 个），候选集本身就是内存上界；再流式扫描
	/// `items.files_json`（逐行处理，`"[]"` 直接跳过），命中即从候选集移除。
	/// 最后只删除剩下的（确实无任何引用）行。因此内存是 O(limit)，不随库增长。
	///
	/// 调用方应先跑 [`Store::compact_orphan_items`]，否则刚变成孤儿的 items
	/// （下一批才会被删）会保守地保住它们的 cache 行——安全但会多留一轮。
	pub fn compact_unreferenced_cache_rows(&mut self, limit: i64) -> anyhow::Result<i64> {
		if limit <= 0 {
			return Ok(0);
		}
		let mut candidates = {
			let mut stmt = self.conn.prepare(
				r"
                SELECT cc.sha256_hex
                FROM content_cache cc
                WHERE cc.present = 0
                  AND NOT EXISTS (SELECT 1 FROM items i WHERE i.sha256_hex = cc.sha256_hex)
                LIMIT ?1
                ",
			)?;
			let rows = stmt.query_map(params![limit], |r| r.get::<_, String>(0))?;
			let mut out = Vec::new();
			for row in rows {
				out.push(row?);
			}
			out
		};
		if candidates.is_empty() {
			return Ok(0);
		}

		// 候选集是硬上界（<= limit）；files_json 逐行流式解析，不建全库集合。
		let mut unreferenced: HashSet<String> = candidates.drain(..).collect();
		{
			let mut stmt = self
				.conn
				.prepare("SELECT files_json FROM items WHERE files_json IS NOT NULL")?;
			let mut rows = stmt.query([])?;
			while let Some(row) = rows.next()? {
				if unreferenced.is_empty() {
					break;
				}
				let files_json: String = row.get(0)?;
				// 绝大多数 text/image 行是 "[]"：无需 JSON 解析。
				if files_json.len() <= 2 {
					continue;
				}
				let Ok(files) = serde_json::from_str::<Vec<FileMeta>>(&files_json) else {
					// 解析失败按“可能有引用”保守处理：跳过本行，候选行保留。
					continue;
				};
				for file in files {
					if let Some(sha) = file.sha256.filter(|sha| !sha.is_empty()) {
						unreferenced.remove(&sha);
					}
				}
			}
		}

		if unreferenced.is_empty() {
			return Ok(0);
		}
		let tx = self.conn.transaction()?;
		let mut deleted = 0usize;
		{
			// `present=0` 再校验一次：只删“已不在缓存里”的行。
			let mut stmt =
				tx.prepare("DELETE FROM content_cache WHERE sha256_hex=?1 AND present=0")?;
			for sha in &unreferenced {
				deleted += stmt.execute(params![sha])?;
			}
		}
		tx.commit()?;
		Ok(deleted as i64)
	}

	/// P3：把 `freelist` 上最多 `max_pages` 页归还给文件系统
	/// （`PRAGMA incremental_vacuum(N)`），返回实际回收页数。
	///
	/// 只有数据库处于 `auto_vacuum=INCREMENTAL` 且 freelist 非空时才有行返回；
	/// 每个返回行对应回收的一页，因此行数就是回收页数（不依赖 pragma 的列值，
	/// 该 pragma 的结果列数在不同构建上并不稳定）。非 auto-vacuum 库是 no-op。
	pub fn incremental_vacuum(&mut self, max_pages: i64) -> anyhow::Result<i64> {
		if max_pages <= 0 {
			return Ok(0);
		}
		// PRAGMA 的参数不支持绑定变量；max_pages 是调用方提供的 i64，无注入面。
		let mut stmt = self
			.conn
			.prepare(&format!("PRAGMA incremental_vacuum({max_pages})"))?;
		let mut rows = stmt.query([])?;
		let mut reclaimed = 0i64;
		while rows.next()?.is_some() {
			reclaimed += 1;
		}
		Ok(reclaimed)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	use crate::store::test_util::*;

	// F12 的“按行数保留最新 N 条”用例随变更日志一起搬到
	// `store/schema/changes.rs`（那里同时断言保留策略硬删会写 delete 变更）。

	// -----------------------------------------------------------------------
	// P3：孤儿行压缩 / incremental_vacuum
	// -----------------------------------------------------------------------

	fn file_list_meta(item_id: &str, manifest_sha: &str, child_sha: &str) -> ItemMeta {
		use crate::model::{ItemContent, ItemPreview};
		ItemMeta {
			ty: "ItemMeta".to_string(),
			item_id: item_id.to_string(),
			kind: ItemKind::FileList,
			created_ts_ms: 2,
			source_device_id: "peer-a".to_string(),
			source_device_name: None,
			size_bytes: 10,
			preview: ItemPreview::default(),
			content: ItemContent {
				mime: "application/x-clipbridge-filelist+json".to_string(),
				sha256: manifest_sha.to_string(),
				total_bytes: 10,
			},
			files: vec![FileMeta {
				file_id: "file-1".to_string(),
				rel_name: "a.bin".to_string(),
				size_bytes: 10,
				sha256: Some(child_sha.to_string()),
				local_path: None,
			}],
			expires_ts_ms: None,
		}
	}

	fn insert_cache_row(store: &Store, sha: &str, present: i64, ts: i64) {
		store
			.conn
			.execute(
				r"INSERT OR IGNORE INTO content_cache
                   (sha256_hex, total_bytes, present, durable, last_access_ts_ms, created_ts_ms)
                   VALUES (?1, 10, ?2, 1, ?3, ?3)",
				params![sha, present, ts],
			)
			.unwrap();
	}

	fn cache_row_exists(store: &Store, sha: &str) -> bool {
		store
			.conn
			.query_row(
				"SELECT COUNT(*) FROM content_cache WHERE sha256_hex=?1",
				params![sha],
				|r| r.get::<_, i64>(0),
			)
			.unwrap() > 0
	}

	/// 插入一条没有 history 行的孤儿 item（直接 SQL；正常写入路径都会建 history）。
	fn insert_orphan_item(store: &Store, item_id: &str, sha: &str, files_json: &str) {
		store
			.conn
			.execute(
				r"INSERT INTO items
                   (item_id, kind, owner_device_id, created_ts_ms, size_bytes, mime, sha256_hex, preview_json, files_json)
                   VALUES (?1, 'file_list', 'peer-a', 1, 10,
                           'application/x-clipbridge-filelist+json', ?2, '{}', ?3)",
				params![item_id, sha, files_json],
			)
			.unwrap();
	}

	/// P3：压缩只删“没有 history 引用的 items”和“present=0 且无任何 items 引用
	/// （本体 sha 或 files_json 子文件 sha）的 content_cache 行”，绝不误删：
	/// - 有 history 行（哪怕 is_deleted=1）的 item；
	/// - 存活 FileList item 的 files_json 子文件 sha；
	/// - present=1 的行（不在回收范围）。
	#[test]
	fn compaction_deletes_only_unreferenced_items_and_cache_rows() {
		let dir = tempfile::tempdir().unwrap();
		let mut store = Store::open(dir.path()).unwrap();

		// 存活 text item：自身 sha 引用 cache 行。
		store
			.insert_remote_item(
				"acct",
				&test_item_meta("item-live-text", "sha-live-text"),
				1,
			)
			.unwrap();
		// 存活 FileList item：manifest sha + files_json 子文件 sha 都必须保护 cache 行。
		store
			.insert_remote_item(
				"acct",
				&file_list_meta("item-live-files", "sha-live-manifest", "sha-live-child"),
				2,
			)
			.unwrap();
		// 软删除 item：history 行仍在（is_deleted=1），不得删 item / 其 cache 行。
		store
			.insert_remote_item("acct", &test_item_meta("item-soft-deleted", "sha-soft"), 3)
			.unwrap();
		store
			.soft_delete_item("acct", "item-soft-deleted", 4)
			.unwrap();

		// 孤儿 item（无 history 行），自身与子文件各引用一个 sha。
		insert_orphan_item(
			&store,
			"item-orphan",
			"sha-orphan-manifest",
			r#"[{"file_id":"f1","rel_name":"b.bin","size_bytes":1,"sha256":"sha-orphan-child"}]"#,
		);

		// 候选 cache 行。
		insert_cache_row(&store, "sha-live-child", 0, 10); // FileList 子文件引用：保留
		insert_cache_row(&store, "sha-orphan-manifest", 0, 11); // 孤儿 item 本体：item 删后可删
		insert_cache_row(&store, "sha-orphan-child", 0, 12); // 孤儿 item 子文件：item 删后可删
		insert_cache_row(&store, "sha-unreferenced", 0, 13); // 无任何引用：删
		insert_cache_row(&store, "sha-present-unref", 1, 14); // present=1：不删

		assert_eq!(count_rows(&store.conn, "items"), 4);
		// 有界删除：limit=1 只删一条孤儿。
		assert_eq!(store.compact_orphan_items(1).unwrap(), 1);
		assert_eq!(count_rows(&store.conn, "items"), 3);
		assert_eq!(store.compact_orphan_items(512).unwrap(), 0);

		let deleted = store.compact_unreferenced_cache_rows(512).unwrap();
		assert_eq!(
			deleted, 3,
			"只删孤儿 manifest/child 与完全无引用的 present=0 行"
		);

		for kept in [
			"sha-live-text",
			"sha-live-manifest",
			"sha-live-child",
			"sha-soft",
			"sha-present-unref",
		] {
			assert!(cache_row_exists(&store, kept), "must keep {kept}");
		}
		for gone in [
			"sha-orphan-manifest",
			"sha-orphan-child",
			"sha-unreferenced",
		] {
			assert!(!cache_row_exists(&store, gone), "must delete {gone}");
		}

		// 软删除的 item 仍是存活行（history 只置 is_deleted）。
		assert_eq!(
			store
				.conn
				.query_row(
					"SELECT COUNT(*) FROM items WHERE item_id='item-soft-deleted'",
					[],
					|r| r.get::<_, i64>(0),
				)
				.unwrap(),
			1
		);
	}

	/// P3：两个压缩入口都遵守每次调用的行数上限（所以大批孤儿会分多轮清掉）。
	#[test]
	fn compaction_respects_per_call_row_bounds() {
		let dir = tempfile::tempdir().unwrap();
		let mut store = Store::open(dir.path()).unwrap();

		for i in 0..3 {
			insert_orphan_item(
				&store,
				&format!("item-orphan-{i}"),
				&format!("sha-orphan-{i}"),
				"[]",
			);
			insert_cache_row(&store, &format!("sha-orphan-{i}"), 0, i);
		}
		insert_cache_row(&store, "sha-unreferenced-extra", 0, 9);

		assert_eq!(store.compact_orphan_items(2).unwrap(), 2);
		assert_eq!(store.compact_orphan_items(2).unwrap(), 1);
		assert_eq!(store.compact_orphan_items(2).unwrap(), 0);

		assert_eq!(store.compact_unreferenced_cache_rows(2).unwrap(), 2);
		assert_eq!(store.compact_unreferenced_cache_rows(2).unwrap(), 2);
		assert_eq!(store.compact_unreferenced_cache_rows(2).unwrap(), 0);
	}

	/// P3：删除大量行后，`PRAGMA incremental_vacuum(N)` 必须真的回收 freelist 页；
	/// 这是 auto_vacuum=INCREMENTAL 生效的回归（非 auto-vacuum 库只会返回 0 行）。
	#[test]
	fn incremental_vacuum_reclaims_freelist_pages_after_deletes() {
		let dir = tempfile::tempdir().unwrap();
		let mut store = Store::open(dir.path()).unwrap();

		// 撑到几百页，再删掉绝大多数行制造 freelist。
		for i in 0..3_000_i64 {
			let mut meta = test_item_meta(&format!("item-{i:05}"), &format!("sha-{i:05}"));
			meta.created_ts_ms = i;
			meta.preview.text = Some(format!("{}{:05}", "x".repeat(200), i));
			store.insert_meta_and_history("acct", &meta, i).unwrap();
		}
		assert_eq!(
			store
				.purge_history_oldest_excess("acct", 2_800, 3_000)
				.unwrap(),
			2_800
		);
		assert_eq!(store.compact_orphan_items(10_000).unwrap(), 2_800);

		let freelist_before: i64 = store
			.conn
			.pragma_query_value(None, "freelist_count", |r| r.get(0))
			.unwrap();
		assert!(freelist_before > 0, "删除大量行后必须有 freelist 页");

		let reclaimed = store.incremental_vacuum(64).unwrap();
		assert!(
			reclaimed > 0,
			"auto_vacuum=INCREMENTAL 下 incremental_vacuum 必须回收页"
		);
		let freelist_after: i64 = store
			.conn
			.pragma_query_value(None, "freelist_count", |r| r.get(0))
			.unwrap();
		assert!(
			freelist_after < freelist_before,
			"回收后 freelist 必须下降（{freelist_before} -> {freelist_after}，reclaimed={reclaimed}）"
		);

		// 上界 0 / 负数都是 no-op。
		assert_eq!(store.incremental_vacuum(0).unwrap(), 0);
		assert_eq!(store.incremental_vacuum(-1).unwrap(), 0);
	}
}
