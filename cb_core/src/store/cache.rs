// cb_core/src/store/cache.rs
//
// t16 机械拆分：本文件内容从 store.rs 按 §4.3.1 **原样搬来**（纯移动，零行为变更）。
// 归属：content_cache 状态机（present/durable/访问时间/LRU）。

use super::*;

impl Store {
	/// 单一出处：把 `content_cache` 行标成 `present=1` + `durable` + 最近访问。
	///
	/// 故意抽成「拿 `&Connection` 的关联函数」而不是 `&mut self` 方法：它有两个
	/// 调用者（[`Store::mark_cache_present_with_durability`] 与
	/// `Store::insert_meta_and_history_with_cache`），而两者**必须写同样的 SET**，
	/// 否则 present/durable 的语义会悄悄漂移。`&rusqlite::Transaction` 通过
	/// `Deref` 直接传进来即可。
	pub(crate) fn exec_cache_mark_present(
		conn: &Connection,
		sha256_hex: &str,
		now_ms: i64,
		durable: bool,
	) -> anyhow::Result<usize> {
		let n = conn.execute(
			r"UPDATE content_cache
           SET present=1, durable=?3, last_access_ts_ms=?2
           WHERE sha256_hex=?1",
			params![sha256_hex, now_ms, i32::from(durable)],
		)?;
		Ok(n)
	}

	/// 单一出处：只刷新 LRU（**不动** `present` / `durable`）。
	///
	/// 与 [`Store::exec_cache_mark_present`] 同样的理由：命中已有缓存时只该 touch，
	/// 不能顺手把接收路径遗留的 `durable=0`（待后台 `sync_data`）抹掉。
	pub(crate) fn exec_cache_touch(
		conn: &Connection,
		sha256_hex: &str,
		now_ms: i64,
	) -> anyhow::Result<usize> {
		let n = conn.execute(
			r"UPDATE content_cache
           SET last_access_ts_ms=?2
           WHERE sha256_hex=?1",
			params![sha256_hex, now_ms],
		)?;
		Ok(n)
	}

	/// 写回“内容已不在缓存里”：`present=0`，并清掉 `durable`。
	///
	/// B8：`durable` 一并归 0 —— 它表达“blob 已落盘、可能还没 fsync”，在
	/// `present=0` 的行上没有意义（`select_durability_pending` 只挑 `present=1`），
	/// 留着 `durable=1` 会让“这次内容从未落盘”和“已落盘”在库里长得一样。
	/// 同一 sha 之后被重新接收/摄入时，`mark_cache_present_with_durability` 会
	/// 在同一条 UPDATE 里重写这两列，不会有陈旧值泄漏。
	pub fn mark_cache_missing(&mut self, sha256_hex: &str, now_ms: i64) -> anyhow::Result<usize> {
		let n = self.conn.execute(
			r"UPDATE content_cache
           SET present=0, durable=0, last_access_ts_ms=?2
           WHERE sha256_hex=?1",
			params![sha256_hex, now_ms],
		)?;
		Ok(n)
	}

	/// 清空缓存实现：保留 `content_cache` 行，只把 `present` / `durable` 置 0。
	///
	/// 不能直接 `DELETE FROM content_cache`：`items`/`history` 的读取都 INNER JOIN
	/// `content_cache`，删行会让用户的历史记录从所有查询里消失。
	///
	/// B9：`durable` 一并归 0（与单条 [`Store::mark_cache_missing`] 一致）：清空
	/// 缓存之后没有 blob 需要 fsync，留着 `durable=1` 只会让“从未落盘”与“已落盘”
	/// 在库里看起来一样。下一次摄入/接收同一 sha 会重写这两列。
	pub fn mark_all_cache_missing(&mut self) -> anyhow::Result<usize> {
		let n = self
			.conn
			.execute("UPDATE content_cache SET present=0, durable=0", [])?;
		Ok(n)
	}

	/// Phase C：CAS 写完后把 present=1，并 touch LRU。
	///
	/// 默认按 `durable=1` 处理（本地 ingest 路径与旧行为一致）。接收路径必须用
	/// [`Store::mark_cache_present_with_durability`] 明确告诉库这次是否还要后台
	/// `sync_data`，否则“已上报完成但尚未落盘”的窗口就无法被 sweep 发现。
	pub fn mark_cache_present(&mut self, sha256_hex: &str, now_ms: i64) -> anyhow::Result<usize> {
		self.mark_cache_present_with_durability(sha256_hex, now_ms, true)
	}

	/// Phase C（接收路径）：CAS 写完、按 fsync 策略决定 durable 后，一并更新
	/// `present` / `durable` / LRU。
	///
	/// `durable=false` 表示：blob 已 rename 到最终路径（rename 成功后才调用），
	/// 但 `sync_data` 还没完成，行需要由后台任务或 30s sweep 补同步。
	pub fn mark_cache_present_with_durability(
		&mut self,
		sha256_hex: &str,
		now_ms: i64,
		durable: bool,
	) -> anyhow::Result<usize> {
		Self::exec_cache_mark_present(&self.conn, sha256_hex, now_ms, durable)
	}

	/// 后台同步成功后把 durable 翻回 1。返回受影响行数（0 表示行已被删除）。
	pub fn mark_cache_durable(&mut self, sha256_hex: &str) -> anyhow::Result<usize> {
		let n = self.conn.execute(
			"UPDATE content_cache SET durable=1 WHERE sha256_hex=?1",
			params![sha256_hex],
		)?;
		Ok(n)
	}

	/// 读取 durable 标记（诊断 / 测试用；本列不进入 FFI 返回值）。
	pub fn get_cache_durable(&self, sha256_hex: &str) -> anyhow::Result<bool> {
		let v: i64 = self.conn.query_row(
			"SELECT durable FROM content_cache WHERE sha256_hex=?1",
			params![sha256_hex],
			|r| r.get(0),
		)?;
		Ok(v != 0)
	}

	/// 后台同步队列满/进程重启后，sweep 用这个查询找回所有待同步行。
	///
	/// 只返回 `present=1 AND durable=0`：`present=0` 表示内容已被 GC/删除，
	/// 没有 blob 可同步；若仍按 durable=0 处理会让 sweep 每 30 s 对同一批
	/// 已删除内容重复记警告。`present` 与 `durable` 由接收完成路径在同一条
	/// UPDATE 里写入，正常 pending 行必然 present=1。
	pub fn select_durability_pending(&self, limit: i64) -> anyhow::Result<Vec<String>> {
		let mut stmt = self.conn.prepare(
			r"
            SELECT sha256_hex
            FROM content_cache
            WHERE present=1 AND durable=0
            ORDER BY last_access_ts_ms ASC, sha256_hex ASC
            LIMIT ?1
            ",
		)?;
		let rows = stmt.query_map(params![limit], |r| r.get(0))?;
		let mut out = Vec::new();
		for it in rows {
			out.push(it?);
		}
		Ok(out)
	}

	/// 为 sweep 解析一个 `content_cache` 键可能对应的磁盘 blob 列表。
	///
	/// `content_cache` 以 **item 的** `content.sha256` 为键，但 FileList 传输的
	/// `ContentBegin.sha256` 是**单个文件**的 hash（见 actor.rs 的
	/// `mark_item_content_cached`），两者并不相等。因此 sweep 不能假设 blob 名
	/// 就是行主键：先取 item 自身 content sha 作为候选，再从 `files_json` 里
	/// 补上每个文件的 sha，逐个尝试 `sync_data`。返回空列表表示库里没有对应
	/// item（例如元数据已删除），调用方只记警告、保持 durable=0。
	pub fn sync_candidates_for_cache_sha(&self, sha256_hex: &str) -> anyhow::Result<Vec<String>> {
		let mut out = vec![sha256_hex.to_string()];
		let mut stmt = self
			.conn
			.prepare("SELECT files_json FROM items WHERE sha256_hex=?1")?;
		let mut rows = stmt.query(params![sha256_hex])?;
		while let Some(row) = rows.next()? {
			let files_json: Option<String> = row.get(0)?;
			let Some(files_json) = files_json else {
				continue;
			};
			let Ok(files) = serde_json::from_str::<Vec<FileMeta>>(&files_json) else {
				continue;
			};
			for f in files {
				if let Some(sha) = f.sha256 {
					if !sha.is_empty() && !out.iter().any(|s| s == &sha) {
						out.push(sha);
					}
				}
			}
		}
		Ok(out)
	}

	pub fn touch_cache(&mut self, sha256_hex: &str, now_ms: i64) -> anyhow::Result<usize> {
		Self::exec_cache_touch(&self.conn, sha256_hex, now_ms)
	}

	pub fn get_cache_present(&self, sha256_hex: &str) -> anyhow::Result<bool> {
		let v: i64 = self.conn.query_row(
			"SELECT present FROM content_cache WHERE sha256_hex=?1",
			params![sha256_hex],
			|r| r.get(0),
		)?;
		Ok(v != 0)
	}

	pub fn cache_row_count_for_sha(&self, sha256_hex: &str) -> anyhow::Result<i64> {
		let n: i64 = self.conn.query_row(
			"SELECT COUNT(*) FROM content_cache WHERE sha256_hex=?1",
			params![sha256_hex],
			|r| r.get(0),
		)?;
		Ok(n)
	}

	/// Cache GC：挑 LRU（present=1）最旧的若干条
	pub fn select_lru_present(&self, limit: i64) -> anyhow::Result<Vec<(String, i64)>> {
		let mut stmt = self.conn.prepare(
			r"
            SELECT sha256_hex, total_bytes
            FROM content_cache
            WHERE present=1
            ORDER BY last_access_ts_ms ASC, sha256_hex ASC
            LIMIT ?1
            ",
		)?;
		let rows = stmt.query_map(params![limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
		let mut out = vec![];
		for it in rows {
			out.push(it?);
		}
		Ok(out)
	}

	pub fn sum_present_bytes(&self) -> anyhow::Result<i64> {
		query_sum_present_bytes(&self.conn)
	}

	/// 缓存统计：`present=1` 的 (created_ts_ms, total_bytes)，按时间升序。
	///
	/// 只返回“声称仍存在”的行；`present=0` 的内容已被 GC/删除，不算当前占用。
	pub fn list_present_cache_rows(&self) -> anyhow::Result<Vec<(i64, i64)>> {
		query_list_present_cache_rows(&self.conn)
	}

	/// 启动对账：列出所有声称 `present=1` 的 sha256。
	///
	/// 调用方再逐个检查 blob 是否存在，缺文件的用 [`Store::mark_cache_missing`] 改回 0；
	/// 只遍历“声称存在”的行，不扫描整个 CAS 目录。
	pub fn list_present_cache_hashes(&self) -> anyhow::Result<Vec<String>> {
		let mut stmt = self.conn.prepare(
			r"
            SELECT sha256_hex
            FROM content_cache
            WHERE present=1
            ORDER BY sha256_hex ASC
            ",
		)?;
		let rows = stmt.query_map([], |r| r.get(0))?;
		let mut out = Vec::new();
		for row in rows {
			out.push(row?);
		}
		Ok(out)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// v3 的 durable 列：默认 1（旧行/本地 ingest 视为已持久化），可以置 0/1，
	/// sweep 查询只返回 durable=0 的行。
	#[test]
	fn durable_defaults_to_one_and_sweep_lists_only_pending_rows() {
		let dir = tempfile::tempdir().unwrap();
		let mut store = Store::open(dir.path()).unwrap();

		// 不写 durable 列，模拟“本列出现之前插入的行”：DEFAULT 1 必须生效。
		for (sha, ts) in [("a".repeat(64), 1_i64), ("b".repeat(64), 2_i64)] {
			store
				.conn
				.execute(
					r"INSERT INTO content_cache
                       (sha256_hex, total_bytes, present, last_access_ts_ms, created_ts_ms)
                       VALUES (?1, 10, 0, ?2, ?2)",
					params![sha, ts],
				)
				.unwrap();
		}

		let a = "a".repeat(64);
		let b = "b".repeat(64);
		assert!(
			store.get_cache_durable(&a).unwrap(),
			"未显式写入 durable 的行必须默认 1"
		);
		assert_eq!(
			store.select_durability_pending(10).unwrap(),
			Vec::<String>::new()
		);

		// 接收路径：present=1 + durable=0 必须能在同一条 UPDATE 里落库。
		assert_eq!(
			store
				.mark_cache_present_with_durability(&a, 100, false)
				.unwrap(),
			1
		);
		assert!(store.get_cache_present(&a).unwrap());
		assert!(!store.get_cache_durable(&a).unwrap());
		assert_eq!(
			store.select_durability_pending(10).unwrap(),
			vec![a.clone()]
		);

		// sweep 只处理 pending：durable=1 的行不会出现。
		assert_eq!(
			store.select_durability_pending(10).unwrap(),
			vec![a.clone()]
		);

		// 后台同步成功：翻回 1 后不再出现在 sweep 结果里。
		assert_eq!(store.mark_cache_durable(&a).unwrap(), 1);
		assert!(store.get_cache_durable(&a).unwrap());
		assert_eq!(
			store.select_durability_pending(10).unwrap(),
			Vec::<String>::new(),
			"同步完成后必须离开 pending 列表"
		);

		// 再置 0 可以重复进入 pending（后台失败重试 / 再次接收）。
		assert_eq!(
			store
				.mark_cache_present_with_durability(&b, 200, false)
				.unwrap(),
			1
		);
		assert_eq!(store.select_durability_pending(10).unwrap(), vec![b]);
	}
}
