// cb_core/src/logs/mod.rs
//
// 机械拆分：原 1764 行 `logs.rs` 按 §4.3.1 拆成 3 个文件（纯移动，零行为变更）。
//   - `sink.rs`  `cb-log-writer` 线程、有界队列、丢弃/写入计数（`LogSink`）
//   - `prune.rs` 保留策略（7 天 / 20 万行）与 VACUUM 门槛（1 万行）
// 本文件保留 `LogStore`（`logs.db` 连接、schema、同步写入与查询）、日志 DTO 与共享常量。
// `LogSink` / `PruneStats` / `LOG_SINK_CAPACITY` / `LOG_SINK_JOIN_TIMEOUT` 由下面的
// re-export 保持 `crate::logs::*` 路径与可见性不变。
// `cb-log-writer` 执行体的实现住在 `cb_core/src/planes/log/`；本模块保留
// `LogStore` 能力层（`logs.db` 连接、schema、同步写入与查询）、日志 DTO 与共享常量，
// `sink.rs` 只做句柄的路径转发（见该文件）。
//
// 机械拆分（纯移动，零行为变更）：`LogStore` 的方法族按读写分文件，
// `logs::LogStore` 的公开路径与方法签名一字未改：
//   - `write.rs`：同步写入族（`write` / `write_multilang` / `log_*`）与删除/清空；
//   - `query.rs`：查询族（`query_after_id` / `query_before_id` / `query_latest` /
//     `query_range` / `stats` / `get_source_stats`）；
//   - `tests.rs` / `test_util.rs`：`LogStore` 的单测与共用夹具。

mod prune;
mod query;
mod sink;
mod write;

pub use prune::PruneStats;
pub use sink::{LogHealth, LogSink, LOG_SINK_CAPACITY, LOG_SINK_JOIN_TIMEOUT};
// 执行体测试（planes/log/host.rs）用同一组策略值构造过期时间戳，避免复制魔法数字。
#[cfg(test)]
pub(crate) use prune::{LOG_RETENTION_DAYS, MS_PER_DAY};

use rusqlite::{params, Connection};
use std::fs;
use std::path::{Path, PathBuf};

/// `logs` 表 INSERT 语句（单语言与多语言共用的列）。
const INSERT_LOG_ROW_SQL: &str = r"
    INSERT INTO logs (ts_utc, level, component, category, message, exception, props_json)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
    ";

/// 多语言消息结构
/// 设计为可扩展：可以轻松添加新语言字段
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct MultilingualMessage {
	/// 英文消息（必需，作为回退语言）
	#[serde(rename = "en")]
	en: String,
	/// 简体中文消息（可选）
	#[serde(rename = "zh-CN")]
	zh_cn: Option<String>,
	// 未来可以添加更多语言：
	// #[serde(rename = "ja")]
	// ja: Option<String>,  // 日语
	// #[serde(rename = "fr")]
	// fr: Option<String>,  // 法语
	// 等等...
}

/// 日志条目
#[derive(Debug, Clone, serde::Serialize)]
pub struct LogEntry {
	pub id: i64,
	pub ts_utc: i64,
	pub level: i32,
	pub component: String,
	pub category: String,
	pub message: String,
	pub exception: Option<String>,
	pub props_json: Option<String>,
}

impl LogEntry {
	/// 从多语言 JSON 中提取指定语言的消息
	/// 回退逻辑：目标语言 → "en" → 原始 message 字段
	pub fn get_message_for_lang(&self, lang: Option<&str>) -> String {
		// 如果没有指定语言，直接返回原始 message（向后兼容）
		let Some(lang) = lang else {
			return self.message.clone();
		};

		// 尝试解析 JSON
		let msg_json: Result<serde_json::Value, _> = serde_json::from_str(&self.message);
		if let Ok(json) = msg_json {
			// 规范化语言代码
			let normalized_lang = normalize_lang_code(lang);

			// 尝试获取目标语言
			if let Some(msg) = json.get(&normalized_lang).and_then(|v| v.as_str()) {
				return msg.to_string();
			}

			// 回退到 "en"
			if normalized_lang != "en" {
				if let Some(msg) = json.get("en").and_then(|v| v.as_str()) {
					return msg.to_string();
				}
			}

			// 如果 JSON 格式正确但找不到对应语言，尝试使用第一个可用的值
			if let Some((_, v)) = json.as_object().and_then(|obj| obj.iter().next()) {
				if let Some(msg) = v.as_str() {
					return msg.to_string();
				}
			}
		}

		// 如果解析失败或找不到对应语言，返回原始 message（向后兼容）
		self.message.clone()
	}
}

/// 规范化语言代码
/// "en-US" -> "en", "zh-CN" -> "zh-CN", "zh" -> "zh-CN"
fn normalize_lang_code(lang: &str) -> String {
	let lang = lang.trim();
	if lang.eq_ignore_ascii_case("en") || lang.starts_with("en-") {
		"en".to_string()
	} else if lang.eq_ignore_ascii_case("zh")
		|| lang.eq_ignore_ascii_case("zh-Hans")
		|| lang.starts_with("zh-")
	{
		"zh-CN".to_string()
	} else {
		lang.to_string()
	}
}

/// 把用户输入的 `like` 子串转成 SQL `LIKE` 模式：转义 `\` / `%` / `_`，两端补 `%`。
///
/// 日志查询的 `like` 语义是**字面子串匹配**（UI 搜索框把用户输入原样透传下来），
/// 不是让调用方自己写 `LIKE` 模式。不转义时元字符会变成通配符：
/// - `device_id` 会命中 "device id"（`_` 通配任意单字符）；
/// - `95%` 会命中 "9500 ms"（`%` 通配任意串）；
/// - `_` 会命中所有行；
/// - `\` 会被当成转义前缀，含字面反斜杠的搜索反而查不到。
///
/// 四族查询（`query_after_id` / `query_range` / `query_before_id` / `query_latest`）
/// 必须共用本函数，且 SQL 侧每个 `LIKE` 都要带 `ESCAPE '\'`：两处任一缺失，
/// 元字符就会重新变成通配符。
pub(crate) fn like_contains_pattern(input: &str) -> String {
	let mut pattern = String::with_capacity(input.len() + 2);
	pattern.push('%');
	for ch in input.chars() {
		// 逐字符转义：`\` 本身也在转义集合内，因此不会留下悬空转义前缀。
		if matches!(ch, '\\' | '%' | '_') {
			pattern.push('\\');
		}
		pattern.push(ch);
	}
	pattern.push('%');
	pattern
}

/// 当前 `logs.db` 的 schema 版本。
///
/// 日志只是诊断数据，没有兼容负担：版本不匹配时整表删除重建即可。
/// 与 `core.db` 一样，未来任何 DDL 变化都必须递增本常量。
pub const LOG_SCHEMA_VERSION: i64 = 2;

/// 重建日志库时删除的表（名称固定为 `logs`，DDL 里不得出现其它拼写）。
const DROP_LOG_TABLES_DDL: &str = "DROP TABLE IF EXISTS logs;";

/// v2 的 `logs` 表 DDL。
const LOG_SCHEMA_DDL: &str = r"
    CREATE TABLE IF NOT EXISTS logs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        ts_utc INTEGER NOT NULL,
        level INTEGER NOT NULL,
        component TEXT NOT NULL,
        category TEXT NOT NULL,
        message TEXT NOT NULL,
        exception TEXT,
        props_json TEXT
    );
    CREATE INDEX IF NOT EXISTS idx_logs_ts ON logs(ts_utc);
    CREATE INDEX IF NOT EXISTS idx_logs_level ON logs(level);
    CREATE INDEX IF NOT EXISTS idx_logs_category ON logs(category);
";

pub struct LogStore {
	pub(crate) conn: Connection,
	/// 本次 `open` 是否因为 schema 版本变化而整库重建（日志被清空）。
	pub rebuilt: bool,
}

impl LogStore {
	/// 打开日志数据库
	pub fn open(data_dir: impl AsRef<Path>) -> anyhow::Result<Self> {
		let data_dir = data_dir.as_ref();
		fs::create_dir_all(data_dir)?;
		let db_path: PathBuf = data_dir.join("logs.db");

		let conn = Connection::open(db_path)?;
		Self::init_pragmas(&conn)?;
		let rebuilt = Self::ensure_schema(&conn)?;
		let mut store = Self { conn, rebuilt };
		// 启动时执行一次保留策略：日志维护失败不应让核心无法启动，只记录错误。
		if let Err(e) = store.prune(crate::util::now_ms()) {
			eprintln!("[logs] prune on open failed: {e}");
		}
		Ok(store)
	}

	fn init_pragmas(conn: &Connection) -> anyhow::Result<()> {
		conn.execute_batch(
			r"
            PRAGMA journal_mode=WAL;
            PRAGMA synchronous=NORMAL;
            PRAGMA foreign_keys=ON;
            PRAGMA busy_timeout=5000;

            -- P4 性能调优（core.db 与 logs.db 使用同一组参数）：
            -- cache_size 为负数时单位是 KiB：-16000 ≈ 16 MB 页缓存，减少读路径换页；
            -- mmap_size = 64 MiB：读多写少的查询走内存映射，省一次内核到用户态拷贝
            --   （个别 SQLite 构建/平台禁用 mmap，读回 0 属正常，见测试）；
            -- temp_store = MEMORY：ORDER BY / 临时索引不落临时文件；
            -- journal_size_limit = 8 MiB：checkpoint 后把 -wal 文件压回该上限，
            --   防止批量写入把 WAL 撑大后长期占用磁盘。
            -- 内存代价约 16 + 64 MB；相对 app 约 200 MB 的常驻占用很小，且 mmap 是
            -- 只读、由 OS 按需换页的地址空间（不计入堆），收益（少 syscall/少写盘）
            -- 明显大于这点成本。日志是最高频写入的表，收益尤其直接。
            PRAGMA cache_size = -16000;
            PRAGMA mmap_size = 67108864;
            PRAGMA temp_store = MEMORY;
            PRAGMA journal_size_limit = 8388608;
            ",
		)?;
		Ok(())
	}

	/// 按 [`LOG_SCHEMA_VERSION`] 校验并（必要时）重建日志库。
	///
	/// 日志是可丢弃的诊断数据：core.db 走逐版本迁移以保留用户数据，logs.db 在版本
	/// 变化时直接 `DROP TABLE` 重建——丢日志可接受，因此这里刻意不实现迁移。
	/// 注意：本函数仍须与 `Store::ensure_schema` 一样，先完成 PRAGMA 调优。
	///
	/// # 返回值
	/// `Ok(true)` 表示本次执行了 drop-and-rebuild（旧日志已全部丢弃）。
	fn ensure_schema(conn: &Connection) -> anyhow::Result<bool> {
		let old_version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
		if old_version == LOG_SCHEMA_VERSION {
			return Ok(false);
		}

		let tx = conn.unchecked_transaction()?;
		tx.execute_batch(DROP_LOG_TABLES_DDL)?;
		tx.execute_batch(LOG_SCHEMA_DDL)?;
		tx.pragma_update(None, "user_version", LOG_SCHEMA_VERSION)?;
		tx.commit()?;

		eprintln!(
			"[logs] logs.db schema changed ({old_version} -> {LOG_SCHEMA_VERSION}): \
             diagnostic logs dropped and recreated"
		);
		Ok(true)
	}
}

/// 把一条多语言日志编码成 `logs` 表行并插入。
///
/// [`LogStore::write_multilang`] 与异步 writer 线程共用这一段，保证两条写入
/// 路径生成的 `message` JSON 完全一致（日志 UI 依赖该格式）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_multilang_row(
	conn: &Connection,
	ts_utc: i64,
	level: i32,
	component: &str,
	category: &str,
	message_en: &str,
	message_zh_cn: Option<&str>,
	exception: Option<&str>,
	props_json: Option<&str>,
) -> anyhow::Result<()> {
	// 使用结构体构建多语言消息（类型安全，易于扩展）
	let msg = MultilingualMessage {
		en: message_en.to_string(),
		zh_cn: message_zh_cn.map(ToString::to_string),
	};
	let message_json = serde_json::to_string(&msg)?;
	conn.execute(
		INSERT_LOG_ROW_SQL,
		params![
			ts_utc,
			level,
			component,
			category,
			message_json,
			exception,
			props_json
		],
	)?;
	Ok(())
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct LogStats {
	pub count: i64,
	pub first_ms: Option<i64>,
	pub last_ms: Option<i64>,
	pub by_level: [i64; 7],
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SourceStats {
	pub components: std::collections::HashMap<String, i64>,
	pub categories: std::collections::HashMap<String, i64>,
}

#[cfg(test)]
mod test_util;

#[cfg(test)]
mod tests;
