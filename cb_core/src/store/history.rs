// cb_core/src/store/history.rs
//
// 机械拆分：本文件内容从 store.rs 按 §4.3.1 **原样搬来**（纯移动，零行为变更）。
// 归属：历史查询与软删除。

use super::*;

use crate::store::schema::changes;

use rusqlite::types::Value;

impl Store {
	/// 向数据库插入元数据和历史信息。
	///
	/// 此函数在单个事务中执行以下操作：
	/// 1. 如果内容元数据在 `content_cache` 表中尚不存在，则插入该元数据。
	/// 2. 向 `items` 表插入项的元数据，包括项 ID、类型、所有者设备、时间戳、大小、
	///    MIME 类型，以及序列化后的预览和文件列表 JSON 数据。
	/// 3. 向 `history` 表追加一条历史记录，通过使用 `INSERT OR IGNORE` 确保操作幂等。
	/// 4. 若上一步真的插入了一行，向 `history_changes`（v6 变更日志）追加一条
	///    `kind=insert`，使增量消费者（跨设备/外部）能看到这条新条目。
	/// 5. 从 `content_cache` 表中获取所提供元数据的 `present`（是否存在）状态。
	///
	/// # 参数
	/// * `account_uid` - 一个字符串切片，表示拥有该项的账号用户 ID。
	/// * `meta` - 指向包含该项元数据的 `ItemMeta` 结构的引用。
	/// * `now_ms` - 当前时间戳（毫秒）。
	///
	/// # 返回值
	/// 返回一个包含 `CacheRow` 结构的 `Result`，该结构指示该项是否已存在于缓存中；
	/// 如果操作失败，则返回错误。
	///
	/// # 错误
	/// 如果发生以下任何操作失败，将返回 `anyhow::Error`：
	/// - 数据库事务创建失败。
	/// - 执行 SQL 插入语句失败。
	/// - `preview` 或 `files` 的 JSON 序列化失败。
	/// - 从 `content_cache` 获取 `present` 状态的 SQL 查询失败。
	///
	/// # SQL 细节
	/// - `content_cache` 表会更新内容信息，如 SHA-256 哈希、大小和时间戳。
	/// - `items` 表会更新每个项的详细元数据。
	/// - `history` 表记录特定账号的项历史，确保 `(account_uid, item_id)` 没有重复条目。
	///
	/// # 示例
	/// ```rust,ignore
	/// let mut database = Database::new(); // 假设 `Database` 是一个带有 `conn` 字段的结构体。
	/// let now_ms = 1684567890123; // 当前毫秒级时间戳。
	///
	/// let meta = ItemMeta {
	///     item_id: "item123".to_string(),
	///     kind: ItemKind::File,
	///     source_device_id: "device456".to_string(),
	///     created_ts_ms: 1684560000000,
	///     size_bytes: 1024,
	///     expires_ts_ms: 1687567890123,
	///     content: ContentMeta {
	///         sha256: "abcd1234".to_string(),
	///         total_bytes: 1024,
	///         mime: "application/pdf".to_string(),
	///     },
	///     preview: Some(Preview { thumbnail_url: "https://example.com/thumbnail.png".to_string() }),
	///     files: vec![File { name: "example.pdf".to_string(), size: 1024 }],
	/// };
	///
	/// let result = database.insert_meta_and_history("user789", &meta, now_ms);
	/// match result {
	///     Ok(cache_row) => println!("缓存中是否存在该项: {}", cache_row.present),
	///     Err(e) => eprintln!("插入元数据和历史记录失败: {}", e),
	/// }
	/// ```
	///
	/// # 备注
	/// - 此函数通过使用 `INSERT OR IGNORE` 确保 `content_cache` 和 `history` 条目的幂等性。
	/// - 历史记录中的 `sort_ts_ms` 被固定为创建时间戳 (`created_ts_ms`)。
	pub fn insert_meta_and_history(
		&mut self,
		account_uid: &str,
		meta: &ItemMeta,
		now_ms: i64,
	) -> anyhow::Result<CacheRow> {
		self.insert_meta_and_history_inner(account_uid, meta, now_ms, None)
	}

	/// 落库 + **同事务**结算 `content_cache` 行：`apply·db` 只付一次 store 往返。
	///
	/// 性能动机（分阶段探针）：本地 ingest 的 `apply·db` ≈ 950µs，正好等于两次
	/// `run_write` 往返（每次 ~470µs）；把「落库」与「cache 结算」并进同一个事务
	/// 就只付一次往返。
	///
	/// `blob_existed_before`：调用方**不持 store 连接**先做完 CAS 后，告诉库这次
	/// ingest 之前 blob 是否就已经在盘上（CAS 命中）。它只影响 cache 行的结算方式，
	/// 与落库内容无关；判定表只有两种形态（`present` 取调用方读到的 ingest 前值）：
	/// - 命中且该行 `present=1` → 只 touch LRU（等价 [`Store::touch_cache`]，
	///   **不动** `durable`，让接收路径遗留的“待后台 sync_data”标记继续生效）；
	/// - 其他情况 → `present=1, durable=1, last_access=now`（等价
	///   [`Store::mark_cache_present`]，本地 ingest 的既有语义）。
	///
	/// 与 [`Self::insert_meta_and_history`] 的唯一差别是最后那步结算在**同一个
	/// 事务**里：任一语句失败 → 整段回滚，不会留下 `present=0` 的半成品行
	/// （那种行只能靠启动对账修复）。
	///
	/// # Errors
	/// 事务创建 / JSON 序列化 / 任一 SQL 失败均返回错误（整段回滚，不留半成品）。
	pub fn insert_meta_and_history_with_cache(
		&mut self,
		account_uid: &str,
		meta: &ItemMeta,
		now_ms: i64,
		blob_existed_before: bool,
	) -> anyhow::Result<CacheRow> {
		self.insert_meta_and_history_inner(account_uid, meta, now_ms, Some(blob_existed_before))
	}

	/// [`Self::insert_meta_and_history`] 与 [`Self::insert_meta_and_history_with_cache`]
	/// 的共用实体：`settle_cache = Some(..)` 时在**同一事务**里结算 cache 行。
	fn insert_meta_and_history_inner(
		&mut self,
		account_uid: &str,
		meta: &ItemMeta,
		now_ms: i64,
		settle_cache: Option<bool>,
	) -> anyhow::Result<CacheRow> {
		let tx = self.conn.transaction()?;

		tx.execute(
			r"INSERT OR IGNORE INTO content_cache
               (sha256_hex, total_bytes, present, last_access_ts_ms, created_ts_ms)
               VALUES (?1, ?2, 0, ?3, ?4)",
			params![
				meta.content.sha256,
				meta.content.total_bytes,
				now_ms,
				meta.created_ts_ms
			],
		)?;

		let preview_json = serde_json::to_string(&meta.preview)?;
		let files_json = serde_json::to_string(&meta.files)?;

		tx.execute(
            r"INSERT INTO items
               (item_id, kind, owner_device_id, created_ts_ms, size_bytes, mime, sha256_hex, preview_json, files_json)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                meta.item_id,
                Self::kind_to_str(&meta.kind),
                meta.source_device_id,
                meta.created_ts_ms,
                meta.size_bytes,
                meta.content.mime,
                meta.content.sha256,
                preview_json,
                files_json
            ],
        )?;

		// history：sort_ts_ms 固定用 created_ts_ms
		// 如果同 (account_uid, item_id) 已经存在，unique index 会挡住；这里用 OR IGNORE 保证幂等
		let history_inserted = tx.execute(
			r"INSERT OR IGNORE INTO history(account_uid, item_id, sort_ts_ms, source_device_id)
               VALUES (?1, ?2, ?3, ?4)",
			params![
				account_uid,
				meta.item_id,
				meta.created_ts_ms,
				meta.source_device_id
			],
		)?;

		// CF1：只有**真的插入**了历史行才追加一条 `kind=insert` 变更日志
		// （幂等重放不产生新变更）；与上面的写入同事务，不会出现“行在、日志缺”。
		if history_inserted > 0 {
			changes::append(
				&tx,
				account_uid,
				&meta.item_id,
				changes::HISTORY_CHANGE_INSERT,
				now_ms,
			)?;
		}

		let present_i: i64 = tx
			.query_row(
				"SELECT present FROM content_cache WHERE sha256_hex=?1",
				params![meta.content.sha256],
				|r| r.get(0),
			)
			.optional()?
			.unwrap_or(0);

		// 合并进来的那次「第二次往返」——cache 结算与落库同事务。
		// 判定表见 [`Self::insert_meta_and_history_with_cache`] 的文档（与合并前一致）。
		if let Some(blob_existed_before) = settle_cache {
			if blob_existed_before && present_i != 0 {
				Self::exec_cache_touch(&tx, &meta.content.sha256, now_ms)?;
			} else {
				Self::exec_cache_mark_present(&tx, &meta.content.sha256, now_ms, true)?;
			}
		}

		tx.commit()?;
		Ok(CacheRow {
			present: present_i != 0,
		})
	}

	pub fn history_count_for_account(&self, account_uid: &str) -> anyhow::Result<i64> {
		let n: i64 = self.conn.query_row(
			"SELECT COUNT(*) FROM history WHERE account_uid=?1 AND is_deleted=0",
			params![account_uid],
			|r| r.get(0),
		)?;
		Ok(n)
	}

	/// 查询受指定的数量限制 (`limit`)。返回的项按历史排序时间戳 (`h.sort_ts_ms`) 倒序排列，
	/// 如果时间戳相同，则按 `history_id` 倒序排列。
	///
	/// # 参数
	///
	/// - `account_uid`: 指向表示用户账号唯一标识符的字符串切片的引用。
	/// - `limit`: 要从历史记录中检索的项元数据的最大数量。
	///
	/// # 返回值
	///
	/// 成功时返回一个包裹在 `anyhow::Result` 中的 `ItemMeta` 对象向量，
	/// 如果在数据库查询或数据解析过程中发生任何失败，则返回错误。
	///
	/// `ItemMeta` 对象包含关于项的元数据，包括：
	/// - `item_id`: 项的唯一标识符。
	/// - `kind`: 项的类型（例如：`Text`, `Image`, `FileList`）。
	/// - `source_device_id`: 创建该项的设备 ID。
	/// - `source_device_name`: (可选) 源设备的名称（当前实现中始终为 `None`）。
	/// - `created_ts_ms`: 自 Unix 纪元以来的创建时间戳（毫秒）。
	/// - `size_bytes`: 项的大小（字节）。
	/// - `preview`: 表示项内容预览的数据结构。
	/// - `content`: 关联的 `ItemContent` 对象，包含 MIME 类型、SHA-256 哈希和总字节数等额外元数据。
	/// - `files`: 关联文件元数据的向量 (`FileMeta`)。
	/// - `expires_ts_ms`: 保留字段；v2 已删除该列，恒为 `None`。
	///
	/// # 数据库模式
	///
	/// 该查询通过连接三张表来获取数据：
	/// - `history`: 追踪项的历史引用。
	/// - `items`: 包含单个项的详细信息。
	/// - `content_cache`: 存储缓存内容的聚合元数据。
	///
	/// 仅包含与指定账号关联且未删除 (`h.is_deleted=0`) 的历史记录。
	/// 检索以下列：
	/// - `item_id`, `kind`, `owner_device_id`, `created_ts_ms`, `size_bytes`, `mime`, `sha256_hex`,
	///   `preview_json`, `files_json` 和 `total_bytes`。
	///
	/// # 内部处理
	///
	/// - 项的类型（`text`, `image`, `file_list`）被映射到 `ItemKind` 枚举。
	/// - 项预览 (`preview_json`) 和文件列表 (`files_json`) 的 JSON 字符串被解析为
	///   相应的数据结构（分别是 `ItemPreview` 和 `Vec<FileMeta>`）。
	/// - 任何 JSON 解析失败都会优雅地回退到默认值。
	///
	/// # 错误
	///
	/// 在以下任何情况下，此函数都会返回错误：
	/// - 准备或执行 SQL 查询失败。
	/// - 数据库行中缺失或包含无效数据。
	/// - 解析 `preview_json` 或 `files_json` 时发生 JSON 错误。
	///
	/// # 示例
	///
	/// ```rust,ignore
	/// let account_uid = "user123";
	/// let limit = 10;
	/// match db.list_history_metas(account_uid, limit) {
	///     Ok(item_metas) => {
	///         for item_meta in item_metas {
	///             println!("{:?}", item_meta);
	///         }
	///     }
	///     Err(err) => eprintln!("获取历史元数据失败: {:?}", err),
	/// }
	/// ```
	///
	/// B5/D5：这里**没有** cursor 参数。旧的 `list_history_metas_paged` 用单列
	/// keyset（`sort_ts_ms < cursor`）去翻一个按 `(sort_ts_ms DESC, history_id DESC)`
	/// 复合键排序的结果：同一毫秒有多行时整批同行值的行会被漏掉（“翻页丢行”），
	/// 而且仓库内除它自己以外没有任何调用者。分页一律走
	/// [`StoreReader::list_history_page`]（双向 keyset：`history_id` 浏览 +
	/// `change_seq` 增量，见 `api/mod.rs::Core::list_history_page`）。
	pub fn list_history_metas(
		&self,
		account_uid: &str,
		limit: usize,
	) -> anyhow::Result<Vec<ItemMeta>> {
		query_list_history_metas(&self.conn, account_uid, limit)
	}

	/// History GC：只保留最新 keep_latest 条，其余软删除
	///
	/// `now_ms` 是本次软删的时间戳（变更日志的 `changed_at_ms`）：store 层不读时钟，
	/// 时间一律由调用方传入（见 `util/time.rs`），这样测试可以注入确定的时间。
	pub fn soft_delete_history_keep_latest(
		&mut self,
		account_uid: &str,
		keep_latest: i64,
		now_ms: i64,
	) -> anyhow::Result<i64> {
		if keep_latest < 0 {
			return Ok(0);
		}
		let tx = self.conn.transaction()?;
		// CF1：先按**同一条**子查询把将被软删的行写进变更日志，再执行 UPDATE，
		// 两者同事务提交（软删过去对 `history_id` 水位不可见，这是唯一证据）。
		changes::append_delete_for_keep_latest(&tx, account_uid, keep_latest, now_ms)?;
		// execute() 返回本条 UPDATE 实际影响的行数（changes() 只反映最近一条语句，
		// 用前后差值相减会下溢 panic）。
		let affected = tx.execute(
			r"
            UPDATE history
            SET is_deleted=1
            WHERE history_id IN (
                SELECT history_id
                FROM history
                WHERE account_uid=?1 AND is_deleted=0
                ORDER BY sort_ts_ms DESC, history_id DESC
                LIMIT -1 OFFSET ?2
            )
            ",
			params![account_uid, keep_latest],
		)?;
		tx.commit()?;
		Ok(affected as i64)
	}

	/// 软删除指定 item 的 history 记录
	///
	/// `now_ms` 见 [`Store::soft_delete_history_keep_latest`]。
	pub fn soft_delete_item(
		&mut self,
		account_uid: &str,
		item_id: &str,
		now_ms: i64,
	) -> anyhow::Result<bool> {
		let tx = self.conn.transaction()?;
		// CF1：只为“这次真正翻成 is_deleted=1”的行追加删除变更（重复删除幂等）。
		changes::append_delete_for_item(&tx, account_uid, item_id, now_ms)?;
		let n = tx.execute(
			"UPDATE history SET is_deleted=1 WHERE account_uid=?1 AND item_id=?2",
			params![account_uid, item_id],
		)?;
		tx.commit()?;
		Ok(n > 0)
	}

	/// F12：账号的历史总行数（含已软删除的行）。
	///
	/// 维护路径只做这一条 `COUNT(*)`（走 `(account_uid, sort_ts_ms)` 索引前缀），
	/// 不再额外叠加 SUM/COUNT，避免在每次 ingest 后的 GC 里多付一次扫描。
	pub fn history_total_count_for_account(&self, account_uid: &str) -> anyhow::Result<i64> {
		let total: i64 = self.conn.query_row(
			"SELECT COUNT(*) FROM history WHERE account_uid=?1",
			params![account_uid],
			|r| r.get(0),
		)?;
		Ok(total)
	}

	/// 活动统计：把 `history` 行按 `bucket_ms` 归桶，统计各 kind 的条目数。
	///
	/// 用 `history.sort_ts_ms`（入历史的时间）而不是 `items.created_ts_ms`：
	/// 远端条目可能由对端更早创建，但“本机何时看到它”才是本机活动。
	/// 已软删除的行也计入——活动确实发生过，图表反映的是历史流量而非当前列表。
	pub fn activity_buckets(
		&self,
		start_ts_ms: i64,
		end_ts_ms: i64,
		bucket_ms: i64,
	) -> anyhow::Result<Vec<ActivityBucket>> {
		query_activity_buckets(&self.conn, start_ts_ms, end_ts_ms, bucket_ms)
	}
}

// ---------------------------------------------------------------------------
// F2：`cb_list_history` 的过滤字段（kind / device_id / from_ms / to_ms）
// ---------------------------------------------------------------------------

/// `history` 分页的过滤条件，作用在 **`items` 侧**的三列上：
/// `i.kind` / `i.owner_device_id` / `i.created_ts_ms`。
///
/// 四个字段都可省略：`HistoryFilter::default()` 等于“不过滤”，行为与 F2 之前
/// 逐行一致。时间范围是**闭区间** `from_ms..=to_ms`：`created_ts_ms` 恰好等于
/// `from_ms` 或 `to_ms` 的行都算命中；`from_ms == to_ms` 是合法的单点区间，
/// `from_ms > to_ms` 不是（[`HistoryFilter::validate`] 拒绝，绝不当成“查不到”）。
///
/// 过滤谓词**必须**进 SQL，理由见 [`HistoryFilter::push_sql`]。
#[derive(Debug, Clone, Default)]
pub struct HistoryFilter<'a> {
	/// 只保留该 `kind`（`items.kind`）。
	pub kind: Option<ItemKind>,
	/// 只保留该来源设备（`items.owner_device_id`，入库时取 `meta.source_device_id`）。
	pub device_id: Option<&'a str>,
	/// `items.created_ts_ms >= from_ms`（闭区间下界）。
	pub from_ms: Option<i64>,
	/// `items.created_ts_ms <= to_ms`（闭区间上界）。
	pub to_ms: Option<i64>,
}

impl HistoryFilter<'_> {
	/// 过滤条件**自身**是否成立：目前只有 `from_ms <= to_ms`。
	///
	/// 空区间是**参数错误**而不是“查不到任何行”——静默返回空页会让调用方以为
	/// 这段时间本来就没有历史。
	pub fn validate(&self) -> anyhow::Result<()> {
		if let (Some(from), Some(to)) = (self.from_ms, self.to_ms) {
			anyhow::ensure!(
				from <= to,
				"from_ms 必须 <= to_ms（闭区间 from_ms..=to_ms）：from_ms={from}, to_ms={to}"
			);
		}
		Ok(())
	}

	/// 把过滤条件追加成 `AND ...` 谓词，并按出现顺序收集绑定值。
	///
	/// # 为什么必须进 SQL（不能先取页再筛）
	///
	/// 分页是 keyset（`history_id < ?` / `change_seq > ?` + `LIMIT limit+1`，无
	/// OFFSET）：“下一页”由本页**实际返回**的行决定。先取 `limit` 行再在内存里
	/// 筛，返回的会是短页甚至空页，而 `has_more` / `prev_seq` / `next_seq` 仍按
	/// 未筛的行数算——外壳据此翻页会跳过整段匹配行。
	///
	/// # 谓词落在 `items` 侧
	///
	/// `items` 已被保留策略/TTL 硬删的历史行（LEFT JOIN 落空 → 三列全 NULL）
	/// 不匹配任何过滤条件，因此**不会**出现在 `deleted` 里：它们的 kind / 来源
	/// 设备 / 创建时间已经无从判定，强行归类只会是伪造。不带过滤字段时这些行
	/// 照旧以 `deleted` 报出。
	pub(super) fn push_sql(&self, sql: &mut String, values: &mut Vec<Value>) {
		if let Some(kind) = self.kind.as_ref() {
			sql.push_str(" AND i.kind = ?");
			values.push(Value::Text(Store::kind_to_str(kind).to_owned()));
		}
		if let Some(device_id) = self.device_id {
			sql.push_str(" AND i.owner_device_id = ?");
			values.push(Value::Text(device_id.to_owned()));
		}
		if let Some(from) = self.from_ms {
			sql.push_str(" AND i.created_ts_ms >= ?");
			values.push(Value::Integer(from));
		}
		if let Some(to) = self.to_ms {
			sql.push_str(" AND i.created_ts_ms <= ?");
			values.push(Value::Integer(to));
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::store::test_util::test_item_meta;

	fn last_access_ts(store: &Store, sha: &str) -> i64 {
		store
			.conn
			.query_row(
				"SELECT last_access_ts_ms FROM content_cache WHERE sha256_hex=?1",
				params![sha],
				|r| r.get(0),
			)
			.expect("content_cache row must exist")
	}

	/// 合并版在**同一个事务**里结算 cache 行。新 blob（CAS 刚写成功）→
	/// `present=1` + `durable=1`（等价合并前的 `mark_cache_present`）。
	#[test]
	fn merged_insert_marks_cache_present_when_blob_is_new() {
		let dir = tempfile::tempdir().unwrap();
		let mut store = Store::open(dir.path()).unwrap();
		let meta = test_item_meta("item-new", "sha-new");

		let row = store
			.insert_meta_and_history_with_cache("acct", &meta, 7_000, false)
			.unwrap();

		assert!(!row.present, "返回值是结算前的旧值（与合并前语义一致）");
		assert!(
			store.get_cache_present("sha-new").unwrap(),
			"新 blob 必须 present=1"
		);
		assert!(
			store.get_cache_durable("sha-new").unwrap(),
			"本地 ingest 的既有语义是 durable=1"
		);
		assert_eq!(last_access_ts(&store, "sha-new"), 7_000, "LRU 必须刷新");
		assert_eq!(store.history_count_for_account("acct").unwrap(), 1);
	}

	/// 命中已有缓存（blob 早在盘上 + 该行原本 `present=1`）→ **只 touch**：
	/// `durable` 必须保留接收路径留下的 0，否则“待后台 sync_data”的标记会被一次
	/// 命中悄悄抹掉（合并前的 `touch_cache` 分支语义）。
	#[test]
	fn merged_insert_touches_only_when_row_was_already_present() {
		let dir = tempfile::tempdir().unwrap();
		let mut store = Store::open(dir.path()).unwrap();
		let first = test_item_meta("item-1", "sha-shared");

		store
			.insert_meta_and_history("acct", &first, 1_000)
			.unwrap();
		// 模拟接收路径：blob 已 rename，但 sync_data 还没做完 → present=1, durable=0。
		store
			.mark_cache_present_with_durability("sha-shared", 1_000, false)
			.unwrap();
		assert!(!store.get_cache_durable("sha-shared").unwrap());

		let second = test_item_meta("item-2", "sha-shared");
		store
			.insert_meta_and_history_with_cache("acct", &second, 9_000, true)
			.unwrap();

		assert!(store.get_cache_present("sha-shared").unwrap());
		assert!(
			!store.get_cache_durable("sha-shared").unwrap(),
			"命中路径只能 touch：durable=0（待同步）必须保留"
		);
		assert_eq!(
			last_access_ts(&store, "sha-shared"),
			9_000,
			"命中路径必须刷新 LRU"
		);
	}

	/// 账实漂移（行 `present=1` 但 blob 其实缺失、调用方刚补写）：仍按
	/// `mark_cache_present` 结算（`present=1` + `durable=1`），复刻合并前的判定表。
	#[test]
	fn merged_insert_marks_present_when_blob_was_rewritten_after_drift() {
		let dir = tempfile::tempdir().unwrap();
		let mut store = Store::open(dir.path()).unwrap();
		let first = test_item_meta("item-1", "sha-drift");
		store
			.insert_meta_and_history("acct", &first, 1_000)
			.unwrap();
		store
			.mark_cache_present_with_durability("sha-drift", 1_000, false)
			.unwrap();

		let second = test_item_meta("item-2", "sha-drift");
		// blob_existed_before=false：调用方刚把缺失的 blob 补写回去。
		store
			.insert_meta_and_history_with_cache("acct", &second, 9_000, false)
			.unwrap();

		assert!(store.get_cache_present("sha-drift").unwrap());
		assert!(
			store.get_cache_durable("sha-drift").unwrap(),
			"补写 blob 后按 mark_present 结算（durable=1）"
		);
	}

	/// 失败语义：事务内任一语句失败 → 整段回滚（item 主键冲突是现成的触发器，
	/// 也顺便证明幂等/唯一约束没有被删掉）。
	#[test]
	fn merged_insert_rolls_back_atomically_on_item_conflict() {
		let dir = tempfile::tempdir().unwrap();
		let mut store = Store::open(dir.path()).unwrap();
		let meta = test_item_meta("item-dup", "sha-dup");
		store.insert_meta_and_history("acct", &meta, 1_000).unwrap();
		assert_eq!(last_access_ts(&store, "sha-dup"), 1_000);

		// 同一 item_id 再插一次：`items` 的主键会挡住。
		let result = store.insert_meta_and_history_with_cache("acct", &meta, 2_000, false);
		assert!(result.is_err(), "重复 item_id 必须报错（幂等约束未被删除）");

		// 整段回滚：cache 行保持第一次的值，没有被这次失败的结算改成 present=1/2000。
		assert!(!store.get_cache_present("sha-dup").unwrap());
		assert_eq!(
			last_access_ts(&store, "sha-dup"),
			1_000,
			"失败的事务不得留下半成品（结算被回滚）"
		);
		assert_eq!(store.history_count_for_account("acct").unwrap(), 1);
	}
}
