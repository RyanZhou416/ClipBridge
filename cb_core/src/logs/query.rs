// cb_core/src/logs/query.rs
//
// t18 机械拆分：从 `logs/mod.rs` 原样搬出的 `LogStore` 查询族（纯移动，零行为变更）。
// 游标分页一律先按 ID 限页，避免时钟乱序时跳过行（语义未变）。

use super::*;

impl LogStore {
	/// 查询 after_id 之后的日志（用于 tail）
	/// ID 游标分页必须先按 ID 限页。按时间限页会在时钟回拨或暂存回放时
	/// 选中较大的 ID，并在游标推进后永久跳过仍未返回的较小 ID。
	pub fn query_after_id(
		&self,
		after_id: i64,
		level_min: i32,
		like: Option<&str>,
		limit: i32,
		lang: Option<&str>,
	) -> anyhow::Result<Vec<LogEntry>> {
		if let Some(like_str) = like {
			let like_pattern = like_contains_pattern(like_str);
			let mut stmt = self.conn.prepare(
				r"
                SELECT id, ts_utc, level, component, category, message, exception, props_json
                FROM logs
                WHERE id > ?1 AND level >= ?2
                    AND (message LIKE ?3 ESCAPE '\'
                        OR category LIKE ?3 ESCAPE '\'
                        OR exception LIKE ?3 ESCAPE '\')
                ORDER BY id ASC
                LIMIT ?4
                ",
			)?;
			let rows = stmt.query_map(params![after_id, level_min, like_pattern, limit], |r| {
				let mut entry = LogEntry {
					id: r.get(0)?,
					ts_utc: r.get(1)?,
					level: r.get(2)?,
					component: r.get(3)?,
					category: r.get(4)?,
					message: r.get(5)?,
					exception: r.get(6)?,
					props_json: r.get(7)?,
				};
				// 根据语言提取消息
				entry.message = entry.get_message_for_lang(lang);
				Ok(entry)
			})?;
			let mut out = Vec::new();
			for row in rows {
				out.push(row?);
			}
			Ok(out)
		} else {
			let mut stmt = self.conn.prepare(
				r"
                SELECT id, ts_utc, level, component, category, message, exception, props_json
                FROM logs
                WHERE id > ?1 AND level >= ?2
                ORDER BY id ASC
                LIMIT ?3
                ",
			)?;
			let rows = stmt.query_map(params![after_id, level_min, limit], |r| {
				let mut entry = LogEntry {
					id: r.get(0)?,
					ts_utc: r.get(1)?,
					level: r.get(2)?,
					component: r.get(3)?,
					category: r.get(4)?,
					message: r.get(5)?,
					exception: r.get(6)?,
					props_json: r.get(7)?,
				};
				// 根据语言提取消息
				entry.message = entry.get_message_for_lang(lang);
				Ok(entry)
			})?;
			let mut out = Vec::new();
			for row in rows {
				out.push(row?);
			}
			Ok(out)
		}
	}

	/// 查询时间范围内的日志
	#[allow(clippy::too_many_arguments)]
	pub fn query_range(
		&self,
		start_ms: i64,
		end_ms: i64,
		level_min: i32,
		like: Option<&str>,
		limit: i32,
		offset: i32,
		lang: Option<&str>,
	) -> anyhow::Result<Vec<LogEntry>> {
		if let Some(like_str) = like {
			let like_pattern = like_contains_pattern(like_str);
			let mut stmt = self.conn.prepare(
				r"
                SELECT id, ts_utc, level, component, category, message, exception, props_json
                FROM logs
                WHERE ts_utc >= ?1 AND ts_utc <= ?2 AND level >= ?3
                    AND (message LIKE ?4 ESCAPE '\'
                        OR category LIKE ?4 ESCAPE '\'
                        OR exception LIKE ?4 ESCAPE '\')
                ORDER BY ts_utc DESC, id DESC
                LIMIT ?5 OFFSET ?6
                ",
			)?;
			let rows = stmt.query_map(
				params![start_ms, end_ms, level_min, like_pattern, limit, offset],
				|r| {
					let mut entry = LogEntry {
						id: r.get(0)?,
						ts_utc: r.get(1)?,
						level: r.get(2)?,
						component: r.get(3)?,
						category: r.get(4)?,
						message: r.get(5)?,
						exception: r.get(6)?,
						props_json: r.get(7)?,
					};
					// 根据语言提取消息
					entry.message = entry.get_message_for_lang(lang);
					Ok(entry)
				},
			)?;
			let mut out = Vec::new();
			for row in rows {
				out.push(row?);
			}
			Ok(out)
		} else {
			let mut stmt = self.conn.prepare(
				r"
                SELECT id, ts_utc, level, component, category, message, exception, props_json
                FROM logs
                WHERE ts_utc >= ?1 AND ts_utc <= ?2 AND level >= ?3
                ORDER BY ts_utc DESC, id DESC
                LIMIT ?4 OFFSET ?5
                ",
			)?;
			let rows =
				stmt.query_map(params![start_ms, end_ms, level_min, limit, offset], |r| {
					let mut entry = LogEntry {
						id: r.get(0)?,
						ts_utc: r.get(1)?,
						level: r.get(2)?,
						component: r.get(3)?,
						category: r.get(4)?,
						message: r.get(5)?,
						exception: r.get(6)?,
						props_json: r.get(7)?,
					};
					// 根据语言提取消息
					entry.message = entry.get_message_for_lang(lang);
					Ok(entry)
				})?;
			let mut out = Vec::new();
			for row in rows {
				out.push(row?);
			}
			Ok(out)
		}
	}

	/// 获取日志统计
	pub fn stats(&self) -> anyhow::Result<LogStats> {
		let count: i64 = self
			.conn
			.query_row("SELECT COUNT(*) FROM logs", [], |r| r.get(0))?;

		// 空表时 MIN/MAX 返回 NULL：按可空 i64 读取，不能假设一定有一行非空值。
		let first_ms: Option<i64> =
			self.conn
				.query_row("SELECT MIN(ts_utc) FROM logs", [], |r| r.get(0))?;

		let last_ms: Option<i64> =
			self.conn
				.query_row("SELECT MAX(ts_utc) FROM logs", [], |r| r.get(0))?;

		let mut by_level = [0i64; 7];
		for level in 0..7 {
			let count: i64 = self
				.conn
				.query_row(
					"SELECT COUNT(*) FROM logs WHERE level = ?1",
					params![level],
					|r| r.get(0),
				)
				.unwrap_or(0);
			by_level[level as usize] = count;
		}

		Ok(LogStats {
			count,
			first_ms,
			last_ms,
			by_level,
		})
	}

	/// 查询 before_id 之前（更早写入）的日志，用于向上加载更早的日志。
	///
	/// 先按 ID 递减选 limit 条：返回的是紧邻 before_id 的 ID 连续块，
	/// 而不是“这些 ID 里时间最新的若干条”（后者会在时钟乱序时跳过 ID）。
	/// 选中后再反转为 ID 升序，调用方按时间戳显示。
	pub fn query_before_id(
		&self,
		before_id: i64,
		level_min: i32,
		like: Option<&str>,
		limit: i32,
		lang: Option<&str>,
	) -> anyhow::Result<Vec<LogEntry>> {
		if let Some(like_str) = like {
			let like_pattern = like_contains_pattern(like_str);
			let mut stmt = self.conn.prepare(
				r"
                SELECT id, ts_utc, level, component, category, message, exception, props_json
                FROM logs
                WHERE id < ?1 AND level >= ?2
                    AND (message LIKE ?3 ESCAPE '\'
                        OR category LIKE ?3 ESCAPE '\'
                        OR exception LIKE ?3 ESCAPE '\')
                ORDER BY id DESC
                LIMIT ?4
                ",
			)?;
			let rows = stmt.query_map(params![before_id, level_min, like_pattern, limit], |r| {
				let mut entry = LogEntry {
					id: r.get(0)?,
					ts_utc: r.get(1)?,
					level: r.get(2)?,
					component: r.get(3)?,
					category: r.get(4)?,
					message: r.get(5)?,
					exception: r.get(6)?,
					props_json: r.get(7)?,
				};
				// 根据语言提取消息
				entry.message = entry.get_message_for_lang(lang);
				Ok(entry)
			})?;
			let mut out = Vec::new();
			for row in rows {
				out.push(row?);
			}
			// 反转结果，使其按 ID 升序排列（从更早到更晚写入）；显示顺序由调用方按时间决定
			out.reverse();
			Ok(out)
		} else {
			let mut stmt = self.conn.prepare(
				r"
                SELECT id, ts_utc, level, component, category, message, exception, props_json
                FROM logs
                WHERE id < ?1 AND level >= ?2
                ORDER BY id DESC
                LIMIT ?3
                ",
			)?;
			let rows = stmt.query_map(params![before_id, level_min, limit], |r| {
				let mut entry = LogEntry {
					id: r.get(0)?,
					ts_utc: r.get(1)?,
					level: r.get(2)?,
					component: r.get(3)?,
					category: r.get(4)?,
					message: r.get(5)?,
					exception: r.get(6)?,
					props_json: r.get(7)?,
				};
				// 根据语言提取消息
				entry.message = entry.get_message_for_lang(lang);
				Ok(entry)
			})?;
			let mut out = Vec::new();
			for row in rows {
				out.push(row?);
			}
			// 反转结果，使其按 ID 升序排列（从更早到更晚写入）；显示顺序由调用方按时间决定
			out.reverse();
			Ok(out)
		}
	}

	/// 获取来源统计（component 和 category 的列表及计数）
	pub fn get_source_stats(&self) -> anyhow::Result<SourceStats> {
		// 获取所有 component 及其计数
		let mut component_map = std::collections::HashMap::new();
		let mut stmt = self
			.conn
			.prepare("SELECT component, COUNT(*) as cnt FROM logs GROUP BY component")?;
		let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
		for row in rows {
			let (component, count) = row?;
			component_map.insert(component, count);
		}

		// 获取所有 category 及其计数
		let mut category_map = std::collections::HashMap::new();
		let mut stmt = self
			.conn
			.prepare("SELECT category, COUNT(*) as cnt FROM logs GROUP BY category")?;
		let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
		for row in rows {
			let (category, count) = row?;
			category_map.insert(category, count);
		}

		Ok(SourceStats {
			components: component_map,
			categories: category_map,
		})
	}

	/// 查询最新写入的日志（初始加载）。
	///
	/// 必须按 ID 递减选页：ID 是写入顺序，也是增量游标；按时间戳选会影响
	/// “时钟前跳的旧行”把边界行挤出结果，从而让漏掉的行永远无法由
	/// after-id / before-id 两个方向补回。显示排序仍由调用方按 (时间, ID) 完成。
	pub fn query_latest(
		&self,
		level_min: i32,
		like: Option<&str>,
		limit: i32,
		lang: Option<&str>,
	) -> anyhow::Result<Vec<LogEntry>> {
		if let Some(like_str) = like {
			let like_pattern = like_contains_pattern(like_str);
			let mut stmt = self.conn.prepare(
				r"
                SELECT id, ts_utc, level, component, category, message, exception, props_json
                FROM logs
                WHERE level >= ?1
                    AND (message LIKE ?2 ESCAPE '\'
                        OR category LIKE ?2 ESCAPE '\'
                        OR exception LIKE ?2 ESCAPE '\')
                ORDER BY id DESC
                LIMIT ?3
                ",
			)?;
			let rows = stmt.query_map(params![level_min, like_pattern, limit], |r| {
				let mut entry = LogEntry {
					id: r.get(0)?,
					ts_utc: r.get(1)?,
					level: r.get(2)?,
					component: r.get(3)?,
					category: r.get(4)?,
					message: r.get(5)?,
					exception: r.get(6)?,
					props_json: r.get(7)?,
				};
				entry.message = entry.get_message_for_lang(lang);
				Ok(entry)
			})?;
			let mut out = Vec::new();
			for row in rows {
				out.push(row?);
			}
			Ok(out)
		} else {
			let mut stmt = self.conn.prepare(
				r"
                SELECT id, ts_utc, level, component, category, message, exception, props_json
                FROM logs
                WHERE level >= ?1
                ORDER BY id DESC
                LIMIT ?2
                ",
			)?;
			let rows = stmt.query_map(params![level_min, limit], |r| {
				let mut entry = LogEntry {
					id: r.get(0)?,
					ts_utc: r.get(1)?,
					level: r.get(2)?,
					component: r.get(3)?,
					category: r.get(4)?,
					message: r.get(5)?,
					exception: r.get(6)?,
					props_json: r.get(7)?,
				};
				entry.message = entry.get_message_for_lang(lang);
				Ok(entry)
			})?;
			let mut out = Vec::new();
			for row in rows {
				out.push(row?);
			}
			Ok(out)
		}
	}
}
