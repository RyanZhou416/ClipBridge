// cb_core/src/logs/write.rs
//
// t18 机械拆分：从 `logs/mod.rs` 原样搬出的 `LogStore` 写入/清理族（纯移动，零行为变更）。
// 同步写入（单语言 + 多语言）与删除/清空；异步 writer 走 `planes/log/host/executor.rs`。

use super::*;

impl LogStore {
	/// 写入日志（单语言，向后兼容）
	#[allow(clippy::too_many_arguments)]
	pub fn write(
		&mut self,
		ts_utc: i64,
		level: i32,
		component: &str,
		category: &str,
		message: &str,
		exception: Option<&str>,
		props_json: Option<&str>,
	) -> anyhow::Result<i64> {
		let _id = self.conn.execute(
			r"
            INSERT INTO logs (ts_utc, level, component, category, message, exception, props_json)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            ",
			params![ts_utc, level, component, category, message, exception, props_json],
		)?;
		Ok(self.conn.last_insert_rowid())
	}

	/// 写入多语言日志
	#[allow(clippy::too_many_arguments)]
	pub fn write_multilang(
		&mut self,
		ts_utc: i64,
		level: i32,
		component: &str,
		category: &str,
		message_en: &str,
		message_zh_cn: Option<&str>,
		exception: Option<&str>,
		props_json: Option<&str>,
	) -> anyhow::Result<i64> {
		insert_multilang_row(
			&self.conn,
			ts_utc,
			level,
			component,
			category,
			message_en,
			message_zh_cn,
			exception,
			props_json,
		)?;
		Ok(self.conn.last_insert_rowid())
	}

	/// 记录 Info 级别的多语言日志
	pub fn log_info(
		&mut self,
		category: &str,
		message_en: &str,
		message_zh_cn: Option<&str>,
	) -> anyhow::Result<i64> {
		self.write_multilang(
			crate::util::now_ms(),
			2, // Info level
			"Core",
			category,
			message_en,
			message_zh_cn,
			None,
			None,
		)
	}

	/// 记录 Warn 级别的多语言日志
	pub fn log_warn(
		&mut self,
		category: &str,
		message_en: &str,
		message_zh_cn: Option<&str>,
	) -> anyhow::Result<i64> {
		self.write_multilang(
			crate::util::now_ms(),
			3, // Warn level
			"Core",
			category,
			message_en,
			message_zh_cn,
			None,
			None,
		)
	}

	/// 记录 Error 级别的多语言日志
	pub fn log_error(
		&mut self,
		category: &str,
		message_en: &str,
		message_zh_cn: Option<&str>,
		error: Option<&str>,
	) -> anyhow::Result<i64> {
		self.write_multilang(
			crate::util::now_ms(),
			4, // Error level
			"Core",
			category,
			message_en,
			message_zh_cn,
			error,
			None,
		)
	}

	/// 记录 Debug 级别的多语言日志
	pub fn log_debug(
		&mut self,
		category: &str,
		message_en: &str,
		message_zh_cn: Option<&str>,
	) -> anyhow::Result<i64> {
		self.write_multilang(
			crate::util::now_ms(),
			1, // Debug level
			"Core",
			category,
			message_en,
			message_zh_cn,
			None,
			None,
		)
	}

	/// 删除指定时间之前的日志
	pub fn delete_before(&mut self, cutoff_ms: i64) -> anyhow::Result<i64> {
		let deleted = self
			.conn
			.execute("DELETE FROM logs WHERE ts_utc < ?1", params![cutoff_ms])?;
		Ok(deleted as i64)
	}

	/// 按 ID 列表删除日志
	pub fn delete_by_ids(&mut self, ids: &[i64]) -> anyhow::Result<i64> {
		if ids.is_empty() {
			return Ok(0);
		}
		// 构建 IN 子句的占位符
		let placeholders: Vec<String> = (1..=ids.len()).map(|i| format!("?{i}")).collect();
		let query = format!("DELETE FROM logs WHERE id IN ({})", placeholders.join(","));

		// 使用 rusqlite::params! 宏需要编译时知道参数数量，所以使用 execute_batch
		// 但我们需要返回值，所以使用 prepare + execute
		let mut stmt = self.conn.prepare(&query)?;

		// 构建参数数组
		let param_values: Vec<rusqlite::types::Value> = ids
			.iter()
			.map(|&id| rusqlite::types::Value::Integer(id))
			.collect();
		let params: Vec<&dyn rusqlite::ToSql> = param_values
			.iter()
			.map(|v| v as &dyn rusqlite::ToSql)
			.collect();

		let deleted = stmt.execute(&params[..])?;
		Ok(deleted as i64)
	}

	/// 清空日志数据库
	pub fn clear_logs_db(&mut self) -> anyhow::Result<()> {
		self.conn.execute("DELETE FROM logs", [])?;
		Ok(())
	}
}
