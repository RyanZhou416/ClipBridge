// cb_core/src/store/mod.rs
//
// t16 机械拆分：本模块由 `store.rs` 按 §4.3.1 **纯移动**而来（零行为变更）。
// 这里只放 Store 结构、共享 DTO/上限常量、共享只读查询自由函数与 re-export；
// schema/items/history/cache/peers/reader/wal/gc 各管一域，测试就近放在各自文件里。

use rusqlite::{params, Connection, OptionalExtension, Row};
use std::fs;
use std::path::{Path, PathBuf};

use crate::model::{FileMeta, ItemKind, ItemMeta, ItemPreview};

mod cache;
mod gc;
mod history;
mod items;
mod peers;
mod reader;
mod schema;
mod wal;

pub use reader::read_pool_size;

pub use reader::StoreReader;

pub use schema::SCHEMA_VERSION;

pub use wal::CheckpointOutcome;
pub(crate) use wal::{count_table_rows_on, vacuum_into_connection};

pub use wal::WAL_AUTOCHECKPOINT_PAGES;

pub use wal::WalMaintainer;

impl Store {
	pub fn open(data_dir: impl AsRef<Path>) -> anyhow::Result<Self> {
		let data_dir = data_dir.as_ref();
		fs::create_dir_all(data_dir)?;
		let db_path: PathBuf = data_dir.join("core.db");

		let conn = Connection::open(db_path)?;
		Self::init_pragmas(&conn)?;
		let rebuilt = Self::ensure_schema(&conn)?;
		Ok(Self { conn, rebuilt })
	}

	/// 从具有指定账号 UID 的用户历史记录中获取项元数据列表。
	///
	/// 此函数查询数据库，以检索由给定 `account_uid` 标识的用户历史中存在的项元数据。
	/// 将数据库行映射为 ItemMeta（SELECT 列顺序需与此函数一致）。
	///
	/// 期望的列顺序：
	/// 0: item_id, 1: kind, 2: owner_device_id, 3: created_ts_ms,
	/// 4: size_bytes, 5: mime, 6: sha256_hex,
	/// 7: preview_json, 8: files_json, 9: total_bytes
	fn row_to_item_meta(r: &Row) -> rusqlite::Result<ItemMeta> {
		let kind_s: String = r.get(1)?;
		let kind = match kind_s.as_str() {
			"image" => ItemKind::Image,
			"file_list" => ItemKind::FileList,
			_ => ItemKind::Text,
		};

		let preview_json: String = r.get(7)?;
		let preview: crate::model::ItemPreview =
			serde_json::from_str(&preview_json).unwrap_or_default();

		let files_json: Option<String> = r.get(8)?;
		let files: Vec<FileMeta> = files_json
			.as_deref()
			.and_then(|s| serde_json::from_str::<Vec<FileMeta>>(s).ok())
			.unwrap_or_default();

		let total_bytes: i64 = r.get(9)?;

		Ok(ItemMeta {
			ty: "ItemMeta".to_string(),
			item_id: r.get(0)?,
			kind,
			source_device_id: r.get(2)?,
			source_device_name: None,
			created_ts_ms: r.get(3)?,
			size_bytes: r.get(4)?,
			preview,
			content: crate::model::ItemContent {
				mime: r.get(5)?,
				sha256: r.get(6)?,
				total_bytes,
			},
			files,
			// 列已从 v2 DDL 删除；模型字段保留用于对外 JSON 形状，恒为 None。
			expires_ts_ms: None,
		})
	}
}

pub struct Store {
	pub(crate) conn: Connection,
	/// 本次 `open` 是否执行了 drop-and-rebuild（数据丢失路径）。
	///
	/// 全新数据库与损坏兜底重建为 `true`；**逐版本迁移成功后为 `false`**（数据保留，
	/// 调用方不应清空 CAS）。见 [`SCHEMA_VERSION`] 与 `ensure_schema`。
	pub rebuilt: bool,
}

// ---------------------------------------------------------------------------
// F12：入站 `ItemMeta` 的逻辑上限
//
// 对端可以在 10 MiB 控制帧内塞入任意长/任意多的元数据字段。这些字段会原样
// 进入 `items` / `history` / `files_json`，并在每个进程生命周期里被反复读取，
// 因此必须在**落库之前**用 O(1) 的字符串/计数检查挡掉，而不是依赖帧大小上限。
//
// 这里定义的是“逻辑上限”，全部是常数，不读取环境变量、不做正则、不分配与
// 字段总长度无关的内存；校验函数只遍历一遍文件列表。
// ---------------------------------------------------------------------------

/// `item_id` / `source_device_id` / `FileMeta.file_id` 允许的最大字节数。
pub const MAX_ITEM_META_ID_BYTES: usize = 128;

/// 单条 `ItemMeta` 允许携带的 `files[]` 数量。
pub const MAX_ITEM_META_FILES: usize = 256;

/// `FileMeta.rel_name` 允许的最大字节数。
pub const MAX_ITEM_META_REL_NAME_BYTES: usize = 512;

/// `ItemPreview` 序列化后的最大字节数（64 KiB）。
pub const MAX_ITEM_META_PREVIEW_BYTES: usize = 64 * 1024;

/// 单条 `ItemMeta` 所有字段长度求和后的逻辑上限（256 KiB）。
///
/// 10 MiB 帧上限只是传输层防线；这里把“一条元数据真正值得保存的大小”压到
/// 256 KiB，使单条恶意元数据无法长期占据数据库/内存的大头。
pub const MAX_ITEM_META_TOTAL_BYTES: usize = 256 * 1024;

/// F12 历史保留：每个账号默认保留的历史行数（维护路径按此硬删除最旧行）。
pub const DEFAULT_HISTORY_RETENTION_ROWS_PER_ACCOUNT: i64 = 10_000;

/// F12 历史保留：覆盖默认保留行数的环境变量（`0` = 关闭保留，非法值回退默认）。
pub const HISTORY_RETENTION_ENV: &str = "CB_HISTORY_RETENTION_ROWS";

/// 入站元数据被拒绝的具体原因（只用于计数日志，不包含任何对端字符串）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaLimitKind {
	ItemIdLength,
	ItemIdChars,
	DeviceIdLength,
	DeviceIdChars,
	FileIdLength,
	FileIdChars,
	TooManyFiles,
	RelNameLength,
	PreviewTooLarge,
	TotalTooLarge,
}

impl MetaLimitKind {
	/// 稳定的短原因串（用于诊断日志 / 事件 payload，绝不拼接对端字符串）。
	pub fn as_str(self) -> &'static str {
		match self {
			Self::ItemIdLength => "item_id_length",
			Self::ItemIdChars => "item_id_chars",
			Self::DeviceIdLength => "device_id_length",
			Self::DeviceIdChars => "device_id_chars",
			Self::FileIdLength => "file_id_length",
			Self::FileIdChars => "file_id_chars",
			Self::TooManyFiles => "too_many_files",
			Self::RelNameLength => "rel_name_length",
			Self::PreviewTooLarge => "preview_too_large",
			Self::TotalTooLarge => "total_too_large",
		}
	}
}

/// 一次元数据校验的计数快照 + 被触发的限制。
///
/// 所有字段都是长度/计数，**没有任何对端可控字符串**，因此可以安全地写入日志
/// 或事件（避免攻击者用超长/控制字符污染诊断输出）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetaLimitViolation {
	pub kind: MetaLimitKind,
	pub item_id_len: usize,
	pub device_id_len: usize,
	pub files: usize,
	pub max_rel_name_len: usize,
	pub preview_bytes: usize,
	pub total_meta_bytes: usize,
}

/// ID 类字段的白名单：可打印 ASCII（0x20-0x7E），且不含路径分隔符。
///
/// `:` 也一并拒绝：它是 Windows ADS/盘符分隔符，而 `file_id` 一旦被用于构造
/// 路径就必须先通过同样的白名单（见 F14 的 `cas::validate_component`）。
fn is_safe_meta_id(value: &str) -> bool {
	value
		.bytes()
		.all(|b| (0x20..=0x7E).contains(&b) && !matches!(b, b'/' | b'\\' | b':'))
}

/// `preview` 的序列化大小；`text` 长度超过上限时直接返回 `usize::MAX`，
/// 避免为一条注定被拒绝的元数据做最多 6 倍膨胀的 JSON 转义。
fn preview_serialized_len(preview: &ItemPreview) -> usize {
	if preview
		.text
		.as_ref()
		.is_some_and(|text| text.len() > MAX_ITEM_META_PREVIEW_BYTES)
	{
		return usize::MAX;
	}
	serde_json::to_vec(preview).map_or(usize::MAX, |bytes| bytes.len())
}

/// 元数据逻辑大小：所有字符串字段长度 + 序列化后的 `preview` 大小。
///
/// 这是“保存到数据库里的有效负载”的上界（数组/JSON 标点开销很小，不单独计量），
/// 用饱和加法避免恶意长度造成整数溢出。
fn meta_logical_size(meta: &ItemMeta, preview_bytes: usize) -> usize {
	let mut total = preview_bytes
		.saturating_add(meta.item_id.len())
		.saturating_add(meta.source_device_id.len())
		.saturating_add(meta.source_device_name.as_deref().map_or(0, str::len))
		.saturating_add(meta.content.mime.len())
		.saturating_add(meta.content.sha256.len());
	for file in &meta.files {
		total = total
			.saturating_add(file.file_id.len())
			.saturating_add(file.rel_name.len())
			.saturating_add(file.sha256.as_deref().map_or(0, str::len))
			.saturating_add(file.local_path.as_deref().map_or(0, str::len));
	}
	total
}

/// 校验一条**远端** `ItemMeta` 是否在 F12 的逻辑上限内。
///
/// 调用方：入站 `CtrlMsg::ItemMeta` 路径（先校验再落库/发事件）与
/// [`Store::insert_remote_item`]（纵深防御）。函数是纯函数、只遍历一次文件列表，
/// 不触碰 DB/磁盘，因此可以在解析完消息后立刻调用。
///
/// 返回 `Err(MetaLimitViolation)` 时调用方必须**非致命**地丢弃该元数据
/// （`ContentDenied`/`CORE_ERROR` 事件 + 计数 warn），不能终止会话。
pub fn validate_inbound_item_meta(meta: &ItemMeta) -> Result<(), MetaLimitViolation> {
	let item_id_len = meta.item_id.len();
	let device_id_len = meta.source_device_id.len();
	let files = meta.files.len();
	let max_rel_name_len = meta
		.files
		.iter()
		.map(|file| file.rel_name.len())
		.max()
		.unwrap_or(0);
	let preview_bytes = preview_serialized_len(&meta.preview);
	let total_meta_bytes = meta_logical_size(meta, preview_bytes);

	let stats = MetaLimitViolation {
		kind: MetaLimitKind::ItemIdLength,
		item_id_len,
		device_id_len,
		files,
		max_rel_name_len,
		preview_bytes,
		total_meta_bytes,
	};
	let fail = |kind: MetaLimitKind| Err(MetaLimitViolation { kind, ..stats });

	if item_id_len > MAX_ITEM_META_ID_BYTES {
		return fail(MetaLimitKind::ItemIdLength);
	}
	if !is_safe_meta_id(&meta.item_id) {
		return fail(MetaLimitKind::ItemIdChars);
	}
	if device_id_len > MAX_ITEM_META_ID_BYTES {
		return fail(MetaLimitKind::DeviceIdLength);
	}
	if !is_safe_meta_id(&meta.source_device_id) {
		return fail(MetaLimitKind::DeviceIdChars);
	}
	if files > MAX_ITEM_META_FILES {
		return fail(MetaLimitKind::TooManyFiles);
	}
	for file in &meta.files {
		if file.file_id.len() > MAX_ITEM_META_ID_BYTES {
			return fail(MetaLimitKind::FileIdLength);
		}
		if !is_safe_meta_id(&file.file_id) {
			return fail(MetaLimitKind::FileIdChars);
		}
	}
	if max_rel_name_len > MAX_ITEM_META_REL_NAME_BYTES {
		return fail(MetaLimitKind::RelNameLength);
	}
	if preview_bytes > MAX_ITEM_META_PREVIEW_BYTES {
		return fail(MetaLimitKind::PreviewTooLarge);
	}
	if total_meta_bytes > MAX_ITEM_META_TOTAL_BYTES {
		return fail(MetaLimitKind::TotalTooLarge);
	}
	Ok(())
}

pub struct CacheRow {
	pub present: bool,
}

/// 活动统计的一个时间桶（`history` 按 `sort_ts_ms` 归桶后的条目数）。
#[derive(Debug, Clone, Copy)]
pub struct ActivityBucket {
	/// 桶起点（毫秒时间戳，向下取整到 `bucket_ms` 的整数倍）。
	pub ts_ms: i64,
	pub text_count: i64,
	pub image_count: i64,
	pub file_list_count: i64,
}

/// PeerRule 结构体：设备共享策略规则
pub struct PeerRule {
	pub account_uid: String,
	pub device_id: String,
	pub share_to_peer: bool,
	pub accept_from_peer: bool,
	pub updated_at_ms: i64,
}

// ---------------------------------------------------------------------------
// 查询实现（连接无关）：写连接 Store 与只读池 StoreReader 共用同一份 SQL，
// 避免两条路径的列顺序/JSON 解析漂移。
// ---------------------------------------------------------------------------

/// `items.owner_device_id`：只用于路由/展示，**不是**授权判据。
fn query_item_owner(conn: &Connection, item_id: &str) -> anyhow::Result<Option<String>> {
	let mut stmt = conn.prepare("SELECT owner_device_id FROM items WHERE item_id = ?")?;
	let mut rows = stmt.query([item_id])?;
	if let Some(row) = rows.next()? {
		let owner: String = row.get(0)?;
		Ok(Some(owner))
	} else {
		Ok(None)
	}
}

/// `items.mime`：展示字段；影响硬上限分类的调用方必须走写连接。
fn query_item_mime(conn: &Connection, item_id: &str) -> anyhow::Result<Option<String>> {
	let mut stmt = conn.prepare("SELECT mime FROM items WHERE item_id = ?")?;
	let mut rows = stmt.query([item_id])?;
	if let Some(row) = rows.next()? {
		let mime: String = row.get(0)?;
		Ok(Some(mime))
	} else {
		Ok(None)
	}
}

/// `peer_rules` 单行：展示用；授权判定必须走写连接。
fn query_peer_rule(
	conn: &Connection,
	account_uid: &str,
	device_id: &str,
) -> anyhow::Result<Option<PeerRule>> {
	let res: Option<(bool, bool, i64)> = conn
		.query_row(
			"SELECT share_to_peer, accept_from_peer, updated_at_ms FROM peer_rules WHERE account_uid=?1 AND device_id=?2",
			params![account_uid, device_id],
			|r| {
				Ok((
					r.get::<_, i32>(0)? != 0,
					r.get::<_, i32>(1)? != 0,
					r.get(2)?,
				))
			},
		)
		.optional()?;

	Ok(res.map(|(share_to, accept_from, updated_at)| PeerRule {
		account_uid: account_uid.to_string(),
		device_id: device_id.to_string(),
		share_to_peer: share_to,
		accept_from_peer: accept_from,
		updated_at_ms: updated_at,
	}))
}

fn query_item_meta_by_id(conn: &Connection, item_id: &str) -> anyhow::Result<Option<ItemMeta>> {
	let mut stmt = conn.prepare(
		r"
        SELECT
            i.item_id, i.kind, i.owner_device_id, i.created_ts_ms,
            i.size_bytes, i.mime, i.sha256_hex,
            i.preview_json, i.files_json,
            cc.total_bytes
        FROM items i
        JOIN content_cache cc ON i.sha256_hex = cc.sha256_hex
        WHERE i.item_id = ?1
        ",
	)?;
	let result = stmt
		.query_row(params![item_id], Store::row_to_item_meta)
		.optional()?;
	Ok(result)
}

fn query_list_history_metas(
	conn: &Connection,
	account_uid: &str,
	limit: usize,
) -> anyhow::Result<Vec<ItemMeta>> {
	let mut stmt = conn.prepare(
		r"
        SELECT
            i.item_id, i.kind, i.owner_device_id, i.created_ts_ms,
            i.size_bytes, i.mime, i.sha256_hex,
            i.preview_json, i.files_json,
            cc.total_bytes
        FROM history h
        JOIN items i ON h.item_id = i.item_id
        JOIN content_cache cc ON i.sha256_hex = cc.sha256_hex
        WHERE h.account_uid=?1 AND h.is_deleted=0
        ORDER BY h.sort_ts_ms DESC, h.history_id DESC
        LIMIT ?2
        ",
	)?;

	let rows = stmt.query_map(params![account_uid, limit as i64], Store::row_to_item_meta)?;

	let mut out = Vec::new();
	for it in rows {
		out.push(it?);
	}
	Ok(out)
}

fn query_list_history_metas_paged(
	conn: &Connection,
	account_uid: &str,
	limit: usize,
	cursor: Option<i64>,
) -> anyhow::Result<Vec<ItemMeta>> {
	let (sql, has_cursor) = match cursor {
		Some(_) => (
			r"
            SELECT
                i.item_id, i.kind, i.owner_device_id, i.created_ts_ms,
                i.size_bytes, i.mime, i.sha256_hex,
                i.preview_json, i.files_json,
                cc.total_bytes
            FROM history h
            JOIN items i ON h.item_id = i.item_id
            JOIN content_cache cc ON i.sha256_hex = cc.sha256_hex
            WHERE h.account_uid=?1 AND h.is_deleted=0 AND h.sort_ts_ms < ?3
            ORDER BY h.sort_ts_ms DESC, h.history_id DESC
            LIMIT ?2
            ",
			true,
		),
		None => (
			r"
            SELECT
                i.item_id, i.kind, i.owner_device_id, i.created_ts_ms,
                i.size_bytes, i.mime, i.sha256_hex,
                i.preview_json, i.files_json,
                cc.total_bytes
            FROM history h
            JOIN items i ON h.item_id = i.item_id
            JOIN content_cache cc ON i.sha256_hex = cc.sha256_hex
            WHERE h.account_uid=?1 AND h.is_deleted=0
            ORDER BY h.sort_ts_ms DESC, h.history_id DESC
            LIMIT ?2
            ",
			false,
		),
	};

	let mut stmt = conn.prepare(sql)?;

	let rows = if has_cursor {
		stmt.query_map(
			params![account_uid, limit as i64, cursor.unwrap()],
			Store::row_to_item_meta,
		)?
	} else {
		stmt.query_map(params![account_uid, limit as i64], Store::row_to_item_meta)?
	};

	let mut out = Vec::new();
	for it in rows {
		out.push(it?);
	}
	Ok(out)
}

fn query_sum_present_bytes(conn: &Connection) -> anyhow::Result<i64> {
	let s: i64 = conn.query_row(
		"SELECT COALESCE(SUM(total_bytes),0) FROM content_cache WHERE present=1",
		[],
		|r| r.get(0),
	)?;
	Ok(s)
}

fn query_list_present_cache_rows(conn: &Connection) -> anyhow::Result<Vec<(i64, i64)>> {
	let mut stmt = conn.prepare(
		r"
        SELECT created_ts_ms, total_bytes
        FROM content_cache
        WHERE present=1
        ORDER BY created_ts_ms ASC, sha256_hex ASC
        ",
	)?;
	let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
	let mut out = Vec::new();
	for row in rows {
		out.push(row?);
	}
	Ok(out)
}

fn query_activity_buckets(
	conn: &Connection,
	start_ts_ms: i64,
	end_ts_ms: i64,
	bucket_ms: i64,
) -> anyhow::Result<Vec<ActivityBucket>> {
	let bucket_ms = bucket_ms.max(1);
	let mut stmt = conn.prepare(
		r"
        SELECT
            (h.sort_ts_ms / ?3) * ?3 AS bucket_ts,
            SUM(CASE WHEN i.kind='text' THEN 1 ELSE 0 END),
            SUM(CASE WHEN i.kind='image' THEN 1 ELSE 0 END),
            SUM(CASE WHEN i.kind='file_list' THEN 1 ELSE 0 END)
        FROM history h
        JOIN items i ON h.item_id = i.item_id
        WHERE h.sort_ts_ms >= ?1 AND h.sort_ts_ms <= ?2
        GROUP BY bucket_ts
        ORDER BY bucket_ts ASC
        ",
	)?;
	let rows = stmt.query_map(params![start_ts_ms, end_ts_ms, bucket_ms], |r| {
		Ok(ActivityBucket {
			ts_ms: r.get(0)?,
			text_count: r.get(1)?,
			image_count: r.get(2)?,
			file_list_count: r.get(3)?,
		})
	})?;
	let mut out = Vec::new();
	for row in rows {
		out.push(row?);
	}
	Ok(out)
}

#[cfg(test)]
pub(crate) mod test_util {
	use super::*;

	pub(super) fn count_rows(conn: &Connection, table: &str) -> i64 {
		conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
			.unwrap()
	}

	pub(super) fn test_item_meta(item_id: &str, sha: &str) -> ItemMeta {
		use crate::model::{ItemContent, ItemPreview};
		ItemMeta {
			ty: "ItemMeta".to_string(),
			item_id: item_id.to_string(),
			kind: ItemKind::Text,
			created_ts_ms: 1,
			source_device_id: "peer-a".to_string(),
			source_device_name: None,
			size_bytes: 10,
			preview: ItemPreview::default(),
			content: ItemContent {
				mime: "text/plain".to_string(),
				sha256: sha.to_string(),
				total_bytes: 10,
			},
			files: vec![],
			expires_ts_ms: None,
		}
	}
}
