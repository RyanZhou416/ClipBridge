// cb_core/src/store/reader.rs
//
// t16 机械拆分：本文件内容从 store.rs 按 §4.3.1 **原样搬来**（纯移动，零行为变更）。
// 归属：只读查询连接池与查询自由函数。
//
// CF2：`after_seq`（增量方向）改为扫 `history_changes.change_seq`；`before_seq` /
// 首拉仍是 `history` 的 `history_id` 展示排序（见 `query_history_page`）。

use super::*;

use crate::store::schema::changes;

use std::collections::HashMap;

use std::sync::atomic::{AtomicUsize, Ordering};

use std::sync::{Condvar, Mutex};

// ---------------------------------------------------------------------------
// Task B：只读连接池
//
// Task A 的实测（cb_core/tests/db_contention_probe.rs，release）：写线程按
// ~5 ms 节奏 insert_remote_item、读线程按 ~5 ms 节奏 list_history(100) 时，
// 共享 Mutex 的读线程 p99 ≈ 10.8–11.5 ms、max ≈ 16–87 ms（多次运行）—— 远高于
// “p99 < 5 ms 且 max < 20 ms”的无池阈值；同期 10k 行历史硬删除（单条 DELETE
// 约 43–87 ms）会让共享 Mutex 的读线程出现同样量级的停顿。尾延迟来源是写连接
// 在 WAL 自动 checkpoint/落盘期间长时间持有 `Mutex<Store>`：所有查询都排在
// 同一个互斥锁后面。修复后同一探针的读线程 p99 ≈ 1.0 ms、max 4.7–11.4 ms
// （单次系统抖动）；10k 行硬删除期间从 42.6–87.2 ms 降到 0.7–9.7 ms。
//
// WAL 本身允许读事务与写事务并发（且 PASSIVE checkpoint 不阻塞读快照），所以
// 把**查询**改到独立只读连接上即可消除这段排队；写路径继续使用 Store 的唯一
// 写连接，避免多写者/锁升级带来的复杂度。
// ---------------------------------------------------------------------------

/// 只读查询连接池的默认大小（§4.4.6：`min(4, max(2, avail/2))`）。
///
/// `available_parallelism` 取不到时按 2 核保守估计；结果恒在 [2, 4]。
pub fn read_pool_size() -> usize {
	let avail = std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get);
	(avail / 2).clamp(2, 4)
}

/// 查询专用的只读连接池。
///
/// 每个连接都带 `PRAGMA query_only=ON`，误用写语句只会得到 SQLite 错误而不
/// 会破坏数据。池内连接数固定（`size` 是硬上界），但连接是**惰性**打开的：
/// 构造池不付 SQLite open 的成本（避免拖慢 `Core::init`），首次查询时才打开，
/// 之后复用。借出用 `Condvar` 等待，不会无界增长；`ReadConnGuard` 保证正常返回
/// 与 panic 展开路径都把连接还回池里。
///
/// 内存：每条已打开连接沿用与写连接一致的读侧调优（16 MB 页缓存 + 64 MB
/// mmap 地址空间，后者由 OS 按需换页）。默认 2 条连接，实际按需打开。
pub struct StoreReader {
	db_path: PathBuf,
	size: usize,
	/// 已实际打开的连接数（<= `size`）；用于惰性创建与泄漏诊断。
	created: AtomicUsize,
	idle: Mutex<Vec<Connection>>,
	available: Condvar,
}

impl StoreReader {
	/// 构造默认大小（[`read_pool_size`]）的只读连接池（惰性打开连接）。
	pub fn open(data_dir: impl AsRef<Path>) -> Self {
		Self::with_size(data_dir, read_pool_size())
	}

	/// 构造指定大小的只读连接池（`size` 至少 1）。供测试/诊断使用。
	pub fn with_size(data_dir: impl AsRef<Path>, size: usize) -> Self {
		Self {
			db_path: data_dir.as_ref().join("core.db"),
			size: size.max(1),
			created: AtomicUsize::new(0),
			idle: Mutex::new(Vec::new()),
			available: Condvar::new(),
		}
	}

	/// 池内连接数硬上界。
	pub fn size(&self) -> usize {
		self.size
	}

	/// 已经实际打开的连接数（<= [`StoreReader::size`]）。
	pub fn created(&self) -> usize {
		self.created.load(Ordering::Acquire)
	}

	/// 借出一条只读连接：优先复用空闲连接，名额未满时惰性打开，否则等待归还。
	fn acquire(&self) -> anyhow::Result<ReadConnGuard<'_>> {
		let mut idle = self
			.idle
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		loop {
			if let Some(conn) = idle.pop() {
				return Ok(ReadConnGuard {
					reader: self,
					conn: Some(conn),
				});
			}

			let created = self.created.load(Ordering::Acquire);
			if created < self.size
				&& self
					.created
					.compare_exchange(created, created + 1, Ordering::AcqRel, Ordering::Acquire)
					.is_ok()
			{
				// 先释放池锁再打开 SQLite 连接：open 可能耗时数 ms，不能占着锁。
				drop(idle);
				return match open_read_only_connection(&self.db_path) {
					Ok(conn) => Ok(ReadConnGuard {
						reader: self,
						conn: Some(conn),
					}),
					Err(error) => {
						// 打开失败：退回名额并唤醒一个等待者重试/报错。
						self.created.fetch_sub(1, Ordering::AcqRel);
						self.available.notify_one();
						Err(error)
					}
				};
			}

			// 名额已满且没有空闲连接：等待借出方归还（或打开失败后让出名额）。
			idle = self
				.available
				.wait(idle)
				.unwrap_or_else(std::sync::PoisonError::into_inner);
		}
	}

	fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> anyhow::Result<T>) -> anyhow::Result<T> {
		let guard = self.acquire()?;
		f(guard.conn())
	}

	pub fn list_history_metas(
		&self,
		account_uid: &str,
		limit: usize,
	) -> anyhow::Result<Vec<ItemMeta>> {
		self.with_conn(|conn| query_list_history_metas(conn, account_uid, limit))
	}

	pub fn list_history_metas_paged(
		&self,
		account_uid: &str,
		limit: usize,
		cursor: Option<i64>,
	) -> anyhow::Result<Vec<ItemMeta>> {
		self.with_conn(|conn| query_list_history_metas_paged(conn, account_uid, limit, cursor))
	}

	pub fn get_item_meta_by_id(&self, item_id: &str) -> anyhow::Result<Option<ItemMeta>> {
		self.with_conn(|conn| query_item_meta_by_id(conn, item_id))
	}

	/// §4.5.4 / CF2：`history` 的**双向 keyset**分页，两个方向**不同源**。
	///
	/// 两个游标**互斥**（`after_seq` 归一化 `Some(0) => None` 后仍同时给 `Some` 直接
	/// `Err`）：
	/// - `after_seq = None` / `Some(0)`：首拉，返回**最新**一页（`history_id` 倒序）；
	/// - `before_seq = Some(n)`：历史浏览，返回 `history_id < n` 的倒序一页；
	/// - `after_seq = Some(n)`（`n != 0`）：增量，扫 **`history_changes`**（`change_seq`
	///   升序）。
	///
	/// # 为什么增量方向不能再用 `history_id`
	///
	/// `history_id` 是**插入序**：删除（软删或保留策略硬删）不给旧行分配新序号，所以
	/// “删掉一条 id 小于水位的旧条目”对消费者**永远不可见**。CF2 起增量方向扫
	/// `history_changes`（append-only，`change_seq` 单调不复用），插入与删除各占一个
	/// 序号；`deleted` 因此**可以包含已经不在 `history` 里的 item_id**（保留策略硬删
	/// 之后仍有删除变更）——这正是本改动要解决的问题。
	///
	/// # 游标语义
	///
	/// - `next_seq`：`change_seq` 水位（`after_seq` 的下一次取值）。增量方向取本页
	///   扫到的最大 `change_seq`（没有新变更时保持调用方水位）；首拉/浏览方向取账号
	///   `MAX(change_seq)`，不会被浏览页推低。
	/// - `prev_seq`：浏览方向的下一页游标（本页最小 `history_id`）；本页已到最旧
	///   （`has_more = false`）或增量方向时为 `None`。
	/// - `has_more`：**该方向**是否还有下一行（浏览 = 还有更旧，增量 = 还有更新）。
	///
	/// # 已知边界（TTL）
	///
	/// 变更日志按 `CHANGE_LOG_TTL_MS`（默认 7 天）裁剪（见 `runtime/budget.rs`）：
	/// 消费者落后超过窗口时，低于水位的历史删除记录已经不存在，只能重新全量拉取。
	/// 这是**有界窗口**而不是“永远看不见”。
	pub fn list_history_page(
		&self,
		account_uid: &str,
		after_seq: Option<i64>,
		before_seq: Option<i64>,
		limit: usize,
	) -> anyhow::Result<HistoryPage> {
		let limit = limit.clamp(1, 500);
		self.with_conn(|conn| query_history_page(conn, account_uid, after_seq, before_seq, limit))
	}

	pub fn list_present_cache_rows(&self) -> anyhow::Result<Vec<(i64, i64)>> {
		self.with_conn(query_list_present_cache_rows)
	}

	pub fn sum_present_bytes(&self) -> anyhow::Result<i64> {
		self.with_conn(query_sum_present_bytes)
	}

	pub fn activity_buckets(
		&self,
		start_ts_ms: i64,
		end_ts_ms: i64,
		bucket_ms: i64,
	) -> anyhow::Result<Vec<ActivityBucket>> {
		self.with_conn(|conn| query_activity_buckets(conn, start_ts_ms, end_ts_ms, bucket_ms))
	}

	/// 只读查询：item 的 owner（**仅用于路由/展示**，绝不能作为授权依据）。
	///
	/// 授权性的 owner 校验（删除、serve 内容、`ContentBegin` 准入）仍在写连接上
	/// 完成：见 `session/actor.rs` 中对应的注释。
	pub fn get_item_owner(&self, item_id: &str) -> anyhow::Result<Option<String>> {
		self.with_conn(|conn| query_item_owner(conn, item_id))
	}

	/// 只读查询：item 的 MIME。只用于展示字段（例如 `CONTENT_CACHED` 事件）；
	/// 影响硬上限分类的 MIME 查询在写连接上（见 `inbound_item_kind`）。
	pub fn get_item_mime(&self, item_id: &str) -> anyhow::Result<Option<String>> {
		self.with_conn(|conn| query_item_mime(conn, item_id))
	}

	/// 只读查询：PeerRule。只用于 `list_peers` 的状态展示；`share_to_peer` /
	/// `accept_from_peer` 的**授权判定**在 `SessionActor` 里仍然读写连接。
	pub fn get_peer_rule(
		&self,
		account_uid: &str,
		device_id: &str,
	) -> anyhow::Result<Option<PeerRule>> {
		self.with_conn(|conn| query_peer_rule(conn, account_uid, device_id))
	}
}

/// 借出的只读连接；`Drop` 时归还池并唤醒一个等待者。
struct ReadConnGuard<'a> {
	reader: &'a StoreReader,
	conn: Option<Connection>,
}

impl ReadConnGuard<'_> {
	fn conn(&self) -> &Connection {
		self.conn.as_ref().expect("leased read connection")
	}
}

impl Drop for ReadConnGuard<'_> {
	fn drop(&mut self) {
		let Some(conn) = self.conn.take() else {
			return;
		};
		{
			let mut idle = self
				.reader
				.idle
				.lock()
				.unwrap_or_else(std::sync::PoisonError::into_inner);
			idle.push(conn);
		}
		self.reader.available.notify_one();
	}
}

/// 打开一条查询专用连接：只读 + 与写连接一致的读侧调优。
fn open_read_only_connection(db_path: &Path) -> anyhow::Result<Connection> {
	let conn = Connection::open(db_path)?;
	conn.execute_batch(
		r"
        PRAGMA busy_timeout=5000;
        PRAGMA cache_size=-16000;
        PRAGMA mmap_size=67108864;
        PRAGMA temp_store=MEMORY;
        PRAGMA query_only=ON;
        ",
	)?;
	// 纵深防御：确认 query_only 真的生效，否则宁可打不开也不让查询连接可写。
	let query_only: i64 = conn.pragma_query_value(None, "query_only", |r| r.get(0))?;
	anyhow::ensure!(
		query_only == 1,
		"read-only connection did not accept PRAGMA query_only=ON"
	);
	Ok(conn)
}

/// `history` 双向 keyset 分页结果（§4.5.4 / CF2）。
#[derive(Debug, Clone)]
pub struct HistoryPage {
	/// 本页条目（浏览/首拉按 `history_id` 倒序；增量按该条目首次出现的
	/// `change_seq` 升序，且只含“当前仍可见”的条目）。
	pub items: Vec<ItemMeta>,
	/// 本页内变为不可见的 `item_id`。
	///
	/// 浏览/首拉方向来自 `history.is_deleted=1`，以及**历史行还在但 meta 已被硬删**
	/// （`items`/`content_cache` 行不见了）的半行；增量方向来自
	/// `history_changes.kind=delete`，**可以包含已被保留策略硬删、`history` 里也没有
	/// 的 item_id**。
	pub deleted: Vec<String>,
	/// `change_seq` 水位（`after_seq` 的下一次取值）；首拉/浏览方向恒为账号
	/// `MAX(change_seq)`。
	pub next_seq: i64,
	/// 浏览方向的下一页游标（本页最小 `history_id`，即下一次的 `before_seq`）。
	///
	/// 本页已到最旧（`has_more = false`）或增量方向时为 `None`。
	pub prev_seq: Option<i64>,
	/// **该方向**是否还有下一行：浏览 = 还有更旧，增量 = 还有更新。
	pub has_more: bool,
}

/// meta 的 10 列（顺序必须与 `Store::row_to_item_meta` 一致：0=item_id … 9=total_bytes）。
///
/// 三条方向共用这份列前缀：批量版一旦列序漂移，`row_to_item_meta` 会静默读错字段。
const META_COLUMNS: &str = "\
            i.item_id, i.kind, i.owner_device_id, i.created_ts_ms,
            i.size_bytes, i.mime, i.sha256_hex,
            i.preview_json, i.files_json,
            cc.total_bytes";

/// 浏览/首拉的 `FROM` 主体：`history` LEFT JOIN `items`/`content_cache`。
///
/// LEFT JOIN 是必须的：历史行还在、item 已被硬删除时 meta 列为 NULL（归入
/// `deleted`），INNER JOIN 会静默少一行。`content_cache` 也走 LEFT JOIN，于是
/// “items 行在、cache 行没了”的半行同样判为不可见（判据见 [`meta_from_row`]）。
///
/// `NOT INDEXED` 也是必需的（H1 实测）：不加它，SQLite 会选
/// `idx_history_account_sort(account_uid)` + `USE TEMP B-TREE FOR ORDER BY`，先把
/// **这个账号的全部历史行** JOIN 出来再排序、再 `LIMIT`——页成本随总行数线性上涨
/// （同一 SQL 的 release 微基准：100 行页 114µs / 1000 行页 531µs）。加提示后计划
/// 变成 `history_id` 主键倒序范围扫描（`rowid<?`），账号过滤在 JOIN 之前生效，只
/// 访问本页 101 行（外加少量其它账号的行）→ 91µs / 110µs。API 层交错 A/B 的浏览
/// 方向 p50：100 行页 890→279µs、1000 行页 864→201µs（见 `perf_probe` 的
/// `list_history_page *` 行）。
///
/// 代价：账号越不活跃，倒序扫描要跨过的“别人的行”越多；历史保留按账号封顶
/// （`DEFAULT_HISTORY_RETENTION_ROWS_PER_ACCOUNT`），所以最坏情况有界。6 个账号各
/// 1000 行交错写入的微基准里本页仍是 79µs。
const BROWSE_FROM: &str = "\
        FROM history h NOT INDEXED
        LEFT JOIN items i ON i.item_id = h.item_id
        LEFT JOIN content_cache cc ON i.sha256_hex = cc.sha256_hex";

/// 浏览/首拉方向的一行：`(history_id, item_id, is_deleted, meta)`。
///
/// `meta = None` 表示 `items`/`content_cache` 行已被硬删除（LEFT JOIN 落空）。
type BrowseRow = (i64, String, bool, Option<ItemMeta>);

/// LEFT JOIN 结果里的可选 `ItemMeta`：列 0（`i.item_id`）或列 9（`cc.total_bytes`）
/// 为 NULL 就返回 `None`。
///
/// 与单条 `query_item_meta_by_id` 的 INNER JOIN 判据一致（任一侧缺行 → 无 meta），
/// 其余 meta 列在 DDL 与写入路径上都是非空。
fn meta_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Option<ItemMeta>> {
	if r.get::<_, Option<String>>(0)?.is_none() || r.get::<_, Option<i64>>(9)?.is_none() {
		return Ok(None);
	}
	Store::row_to_item_meta(r).map(Some)
}

/// 浏览/首拉的一条分页 SQL → [`BrowseRow`]（一次 JOIN 带回整页 meta）。
///
/// `before_seq = None`（首拉）用 `i64::MAX` 当开区间上界，与浏览共用同一条 SQL：
/// 仍是 keyset（`history_id < ?`）+ `LIMIT limit+1`，没有 OFFSET，分页期间有新
/// 写入也不会跳行/重复。`history_id` 是 AUTOINCREMENT 主键（>= 1），故该上界
/// 等价于“没有上界”。
fn history_rows(
	conn: &Connection,
	account_uid: &str,
	before_seq: Option<i64>,
	fetch: i64,
) -> anyhow::Result<Vec<BrowseRow>> {
	let before = before_seq.unwrap_or(i64::MAX);
	let sql = format!(
		"SELECT {META_COLUMNS}, h.history_id, h.item_id, h.is_deleted\n{BROWSE_FROM}\n\
         WHERE h.account_uid=?1 AND h.history_id < ?2 ORDER BY h.history_id DESC LIMIT ?3"
	);
	let mut stmt = conn.prepare(&sql)?;
	let mapped = stmt.query_map(params![account_uid, before, fetch], |r| {
		Ok((
			r.get::<_, i64>(10)?,
			r.get::<_, String>(11)?,
			r.get::<_, i64>(12)? != 0,
			meta_from_row(r)?,
		))
	})?;
	let mut rows = Vec::new();
	for row in mapped {
		rows.push(row?);
	}
	Ok(rows)
}

/// 变更日志一行的投影：`(change_seq, item_id, kind, history_is_deleted, meta)`。
///
/// 两个 `Option` 都来自 LEFT JOIN：`history_is_deleted` 的 `None` = 该账号已经没有
/// 这条历史行（被保留策略硬删），`Some(1)` = 软删，`Some(0)` = 当前可见；`meta` 的
/// `None` = `items`/`content_cache` 已被硬删。
type ChangeRow = (i64, String, i64, Option<i64>, Option<ItemMeta>);

/// 一页变更日志 → 行投影（[`ChangeRow`]）：一次 JOIN 带回可见性与整页 meta。
///
/// 走 `idx_history_changes_account_seq(account_uid, change_seq)`；`history` 侧由唯一
/// 索引 `idx_history_account_item(account_uid, item_id)` 支撑，至多命中一行；
/// `items` / `content_cache` 都是主键点查。
fn change_rows(
	conn: &Connection,
	account_uid: &str,
	after_seq: i64,
	fetch: i64,
) -> anyhow::Result<Vec<ChangeRow>> {
	let sql = format!(
		"SELECT {META_COLUMNS}, c.change_seq, c.item_id, c.kind, h.is_deleted\n\
         FROM history_changes c\n\
         LEFT JOIN history h ON h.account_uid = c.account_uid AND h.item_id = c.item_id\n\
         LEFT JOIN items i ON i.item_id = c.item_id\n\
         LEFT JOIN content_cache cc ON i.sha256_hex = cc.sha256_hex\n\
         WHERE c.account_uid=?1 AND c.change_seq > ?2\n\
         ORDER BY c.change_seq ASC LIMIT ?3"
	);
	let mut stmt = conn.prepare(&sql)?;
	let mapped = stmt.query_map(params![account_uid, after_seq, fetch], |r| {
		Ok((
			r.get::<_, i64>(10)?,
			r.get::<_, String>(11)?,
			r.get::<_, i64>(12)?,
			r.get::<_, Option<i64>>(13)?,
			meta_from_row(r)?,
		))
	})?;
	let mut rows = Vec::new();
	for row in mapped {
		rows.push(row?);
	}
	Ok(rows)
}

fn query_history_page(
	conn: &Connection,
	account_uid: &str,
	after_seq: Option<i64>,
	before_seq: Option<i64>,
	limit: usize,
) -> anyhow::Result<HistoryPage> {
	// `after_seq = Some(0)` 是“首拉水位”（没有比 0 更新的行），与 `None` 同义；
	// 先归一化再判互斥，这样 FFI 传 `after_seq: 0` + `before_seq: n` 不会被误判。
	let after = after_seq.filter(|seq| *seq != 0);
	anyhow::ensure!(
		after.is_none() || before_seq.is_none(),
		"after_seq（增量）与 before_seq（历史浏览）互斥：一次只能指定一个方向"
	);
	let fetch = i64::try_from(limit + 1).unwrap_or(i64::MAX);

	if let Some(after) = after {
		// CF2：增量方向扫 append-only 变更日志（`change_seq`），删除也能被发现。
		let mut rows = change_rows(conn, account_uid, after, fetch)?;
		let has_more = rows.len() > limit;
		rows.truncate(limit);
		// `next_seq` 只前进到本页扫过的最大 `change_seq`；没有新变更时保持调用方水位。
		let next_seq = rows.last().map_or(after, |row| row.0);
		let (items, deleted) = assemble_change_page(rows);
		return Ok(HistoryPage {
			items,
			deleted,
			next_seq,
			prev_seq: None,
			has_more,
		});
	}

	// 增量水位（`change_seq` 空间）：首拉/浏览共用，浏览页不得把它推低。
	let change_watermark: i64 = conn.query_row(
		"SELECT COALESCE(MAX(change_seq),0) FROM history_changes WHERE account_uid=?1",
		params![account_uid],
		|r| r.get(0),
	)?;

	// 首拉/浏览：展示排序仍走 `history_id`（keyset：`<` + LIMIT limit+1，无 OFFSET）。
	let mut rows = history_rows(conn, account_uid, before_seq, fetch)?;
	let has_more = rows.len() > limit;
	rows.truncate(limit);
	// 倒序页的最后一行就是本页最小 id，正好是下一次的 `before_seq`；
	// 没有更旧行时不给游标（`None`），避免外壳以为还能继续翻。
	let prev_seq = if has_more {
		rows.last().map(|row| row.0)
	} else {
		None
	};
	let (items, deleted) = assemble_history_page(rows);
	Ok(HistoryPage {
		items,
		deleted,
		next_seq: change_watermark,
		prev_seq,
		has_more,
	})
}

/// 浏览/首拉方向的行投影（`history.is_deleted=1` → `deleted`）。
///
/// 单趟遍历，不再逐行查库（N+1 已消除）。`is_deleted=0` 但 meta 已被硬删除的行
/// 同样归入 `deleted`：外壳据此移除幽灵条目，而不是留一条永远点不开的行。
fn assemble_history_page(rows: Vec<BrowseRow>) -> (Vec<ItemMeta>, Vec<String>) {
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
fn assemble_change_page(rows: Vec<ChangeRow>) -> (Vec<ItemMeta>, Vec<String>) {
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

#[cfg(test)]
mod tests;

#[cfg(test)]
mod page_tests;
