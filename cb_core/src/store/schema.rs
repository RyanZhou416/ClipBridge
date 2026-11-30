// cb_core/src/store/schema.rs
//
// t16 机械拆分：本文件内容从 store.rs 按 §4.3.1 **原样搬来**（纯移动，零行为变更）。
// 归属：schema 版本、DDL、迁移链与 PRAGMA 调优。

use super::*;

use rusqlite::Transaction;

impl Store {
	pub(super) fn init_pragmas(conn: &Connection) -> anyhow::Result<()> {
		use std::fmt::Write as _;
		let mut pragmas = String::from(
			r"
            -- P3：增量 auto-vacuum。**必须排在 journal_mode=WAL 与建表之前**：
            -- 全新数据库只有在首页写入前设置，才会以 auto-vacuum 结构创建；
            -- 已有库这里只记录连接级的 nextAutovac，真正的文件结构转换由
            -- v4 -> v5 迁移提交后的一次性 VACUUM 完成（见 ensure_schema）。
            PRAGMA auto_vacuum = INCREMENTAL;
            PRAGMA journal_mode=WAL;
            PRAGMA synchronous=NORMAL;
            PRAGMA foreign_keys=ON;
            PRAGMA busy_timeout=5000;

            -- P4 性能调优（core.db 与 logs.db 使用同一组参数）：
            -- cache_size 为负数时单位是 KiB：-16000 ≈ 16 MB 页缓存，减少读路径换页；
            -- mmap_size = 64 MiB：读多写少的查询走内存映射，省一次内核到用户态拷贝
            --   （个别 SQLite 构建/平台禁用 mmap，读回 0 属正常，见测试）；
            -- temp_store = MEMORY：ORDER BY / 临时索引（如 history 排序）不落临时文件；
            -- journal_size_limit = 8 MiB：checkpoint 后把 -wal 文件压回该上限，
            --   防止批量写入把 WAL 撑大后长期占用磁盘。
            -- 内存代价约 16 + 64 MB；相对 app 约 200 MB 的常驻占用很小，且 mmap 是
            -- 只读、由 OS 按需换页的地址空间（不计入堆），收益（少 syscall/少写盘）
            -- 明显大于这点成本。
            PRAGMA cache_size = -16000;
            PRAGMA mmap_size = 67108864;
            PRAGMA temp_store = MEMORY;
            PRAGMA journal_size_limit = 8388608;

            -- P5（checkpoint 尾延迟）：把自动 checkpoint 的触发阈值大幅抬高，
            -- 而不是完全关闭。旧行为是 1000 页触发，且 SQLite 会在写事务提交时
            -- 把 PASSIVE checkpoint 在**持有写锁的写连接上**同步做完；
            -- 一次 checkpoint 要复制 30–90 ms 的 WAL 帧，期间所有查询都排在写连接
            -- 互斥锁后面（db_contention_probe 实测读者 p99 ≈ 10.8–11.5 ms、max 最高
            -- 87 ms，而读者单独运行时 p99 仅 0.54 ms）。
            --
            -- 现在的主路径由维护线程用**独立连接**每 5 s 做一次 PASSIVE checkpoint
            -- （见 [`WalMaintainer`]），超阈值时追加 RESTART 复位；PASSIVE 不阻塞
            -- 写者，因此绝大多数提交不再承担 checkpoint 成本。
            --
            -- 为什么保留一个非 0 的自动阈值作为**安全网**：维护线程可能因为线程创建
            -- 失败、或调用方（测试/工具）直接构造 `Store` 而没有维护线程而不存在；
            -- 此时 `wal_autocheckpoint=0` 会让 `-wal` 无界增长，读快照必须扫描更多
            -- 帧、读延迟反而变差（实测 p50 326 µs → 1.1 ms）。4000 页 ≈ 16 MB 是一个
            -- 上界：维护线程正常时几乎不会触发，异常时 WAL 也不会失控。
            ",
		);
		// 用 writeln! 而不是 push_str(&format!(..))：避免一次临时 String 分配
		// （clippy::format_push_string / write_with_newline）。
		let _ = writeln!(
			pragmas,
			"PRAGMA wal_autocheckpoint = {WAL_AUTOCHECKPOINT_PAGES};"
		);
		conn.execute_batch(&pragmas)?;
		Ok(())
	}

	/// 按 [`SCHEMA_VERSION`] 迁移或校验数据库模式。
	///
	/// 决策顺序（从上到下，先命中先返回）：
	/// 1. `user_version > SCHEMA_VERSION`（旧 app 打开新库）→ 明确报错，不降级、
	///    不清库；
	/// 2. `user_version == SCHEMA_VERSION`：指纹一致直接使用；不一致才走旧的
	///    drop-and-rebuild（损坏兜底，日志写明原因）；
	/// 3. `user_version == 0`（全新文件）→ 直接创建目标结构；
	/// 4. `0 < user_version < SCHEMA_VERSION`：源结构指纹（表/列/外键）不成立
	///    （旧 v1/v2 形态或已损坏）时无迁移价值，沿用旧的 drop-and-rebuild 并显式
	///    记录；迁移表缺少 `old -> ... -> target` 完整链路时同样回退；否则逐级迁移
	///    （每级一个事务，**任一级失败直接返回 Err**，库停留在该级之前的版本，
	///    不 wipe、不半迁移，下次启动重试）。迁移完成后目标指纹仍不一致 →
	///    损坏兜底 drop-and-rebuild。
	///
	/// # 返回值
	/// `Ok(true)` 表示执行了 drop-and-rebuild（数据丢失）；`Ok(false)` 表示结构已
	/// 是最新，或已通过迁移升级（数据保留）。
	pub(super) fn ensure_schema(conn: &Connection) -> anyhow::Result<bool> {
		let old_version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;

		if old_version > SCHEMA_VERSION {
			anyhow::bail!(
				"core.db schema version {old_version} is newer than this build supports \
                 ({SCHEMA_VERSION}); refusing to open or modify it. Downgrading the app is \
                 not supported: restore the matching app version, or move the database \
                 aside to start fresh (this build will not delete existing data)"
			);
		}

		if old_version == SCHEMA_VERSION {
			if Self::schema_ready(conn)? {
				return Ok(false);
			}
			Self::rebuild_schema(conn)?;
			eprintln!(
				"[store] core.db structural fingerprint mismatch at v{SCHEMA_VERSION}: \
                 dropped and recreated all content/identity tables (corruption fallback; \
                 trusted_peers/peer_rules are lost by design)"
			);
			return Ok(true);
		}

		if old_version == 0 {
			Self::rebuild_schema(conn)?;
			eprintln!(
				"[store] core.db created at v{SCHEMA_VERSION} (fresh database; empty tables)"
			);
			return Ok(true);
		}

		// 0 < old_version < SCHEMA_VERSION：只有结构可信且迁移链完整才迁移。
		if !Self::schema_core_ready(conn)? {
			Self::rebuild_schema(conn)?;
			eprintln!(
				"[store] core.db v{old_version} does not match any supported source shape \
                 (missing tables/columns/foreign keys): dropped and recreated at \
                 v{SCHEMA_VERSION} (legacy/corruption fallback; trusted_peers/peer_rules lost)"
			);
			return Ok(true);
		}
		if !Self::migration_chain_available(old_version, SCHEMA_VERSION) {
			Self::rebuild_schema(conn)?;
			eprintln!(
				"[store] core.db v{old_version} has no migration path to v{SCHEMA_VERSION}: \
                 dropped and recreated (legacy fallback; trusted_peers/peer_rules lost)"
			);
			return Ok(true);
		}

		Self::apply_migrations(conn, old_version, SCHEMA_VERSION)?;

		// v4 -> v5（以及更早版本经迁移链）把 auto_vacuum 切到 INCREMENTAL。
		// 迁移事务里的 PRAGMA 只设置连接级的 nextAutovac；把已有文件转换成
		// auto-vacuum 结构需要一次 VACUUM，而 VACUUM 不能跑在事务里。因此这里在
		// 迁移提交之后、仍使用**同一条连接**执行一次。
		//
		// 守卫是「本次迁移链是否跨过 v5」而不是版本号本身：v6 起迁移链还在延伸，
		// 若无条件执行，v5 -> v6 升级会白白重写整库一次（VACUUM 与库大小成正比）。
		if old_version < 5 {
			Self::convert_auto_vacuum_after_migration(conn);
		}

		if !Self::schema_ready(conn)? {
			Self::rebuild_schema(conn)?;
			eprintln!(
				"[store] core.db structural fingerprint mismatch at v{SCHEMA_VERSION} after \
                 migration: dropped and recreated all content/identity tables \
                 (corruption fallback; trusted_peers/peer_rules are lost by design)"
			);
			return Ok(true);
		}
		Ok(false)
	}

	/// 损坏/旧版兜底：删除本模块拥有的全部表，按 [`SCHEMA_DDL`] 重建并打版本号。
	///
	/// DDL 与版本号在同一事务里：要么整套新结构 + 新版本号一起生效，要么保持旧库
	/// （下次启动重试），不会留下“表删了、版本没写”的中间态。
	///
	/// 注意：这是**唯一**会丢数据的路径，只在全新库或指纹损坏时调用。正常版本升级
	/// 走 [`Store::apply_migrations`]。
	pub(super) fn rebuild_schema(conn: &Connection) -> anyhow::Result<()> {
		let tx = conn.unchecked_transaction()?;
		tx.execute_batch(DROP_OWNED_TABLES_DDL)?;
		tx.execute_batch(SCHEMA_DDL)?;
		// v6：变更日志 DDL 与 v5 -> v6 迁移共用同一份文字（`schema/changes.rs`），
		// 新库/重建也必须执行它，否则目标结构会缺表。
		tx.execute_batch(changes::HISTORY_CHANGES_DDL)?;
		tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
		tx.commit()?;
		Ok(())
	}

	/// 查找 `version -> version + 1` 的迁移（迁移表按 `from` 升序）。
	pub(super) fn migration_from(version: i64) -> Option<&'static Migration> {
		MIGRATIONS.iter().find(|m| m.from == version)
	}

	/// 迁移表是否覆盖 `from` 到 `target` 的每一级（缺一级就不能迁移）。
	pub(super) fn migration_chain_available(mut version: i64, target: i64) -> bool {
		while version < target {
			let Some(step) = Self::migration_from(version) else {
				return false;
			};
			version = step.from + 1;
		}
		true
	}

	/// 逐级执行迁移：每级一个事务，DDL/DML 与 `user_version` 同事务提交。
	///
	/// 返回 `Err` 时当前这一级已回滚，库停留在上一级版本；不会清库、也不会留下
	/// 部分应用的结构。错误原样向上传递（[`Store::open`] 失败），下次启动重试。
	pub(super) fn apply_migrations(
		conn: &Connection,
		from: i64,
		target: i64,
	) -> anyhow::Result<()> {
		let mut version = from;
		while version < target {
			let step = Self::migration_from(version).ok_or_else(|| {
				anyhow::anyhow!(
					"no migration registered for core.db v{version} -> v{}",
					version + 1
				)
			})?;

			let tx = conn.unchecked_transaction()?;
			(step.apply)(&tx)?;
			tx.pragma_update(None, "user_version", step.from + 1)?;
			tx.commit()?;

			eprintln!(
				"[store] core.db migrated v{} -> v{}: {}",
				step.from,
				step.from + 1,
				step.description
			);
			version = step.from + 1;
		}
		Ok(())
	}

	/// 迁移链跨过 v5 时的 auto-vacuum 转换（一次性 `VACUUM`）。
	///
	/// 成本与库大小成正比：从 v4 及更早版本升级上来的**那一次启动**会多一次整库
	/// 重写（几百 MB 的库可能是秒级，见报告中的 residual risk）。之后由维护路径的
	/// `PRAGMA incremental_vacuum` 增量归还空间，不再做全量 VACUUM；v5 -> v6
	/// （本次迁移链不跨 v5）由 `ensure_schema` 直接跳过，不重写整库。
	///
	/// 失败策略：VACUUM 是空间回收优化而不是数据迁移；磁盘满/IO 错误时记录警告
	/// 并继续启动（库保持原来的 auto-vacuum 模式，功能不受影响）。版本号已经在
	/// 迁移事务里提交，因此本函数**不会**在下次启动重试。
	pub(super) fn convert_auto_vacuum_after_migration(conn: &Connection) {
		let started = std::time::Instant::now();
		match conn.execute_batch("VACUUM") {
			Ok(()) => match conn.pragma_query_value(None, "auto_vacuum", |r| r.get::<_, i64>(0)) {
				Ok(mode) => eprintln!(
					"[store] core.db v{} auto_vacuum={mode} (2 = INCREMENTAL) after one-time \
                     VACUUM in {:?}",
					SCHEMA_VERSION,
					started.elapsed()
				),
				Err(error) => eprintln!(
					"[store] core.db v{SCHEMA_VERSION} auto_vacuum read-back failed after VACUUM: \
                     {error}"
				),
			},
			Err(error) => eprintln!(
				"[store] core.db v{} auto_vacuum conversion VACUUM failed after {:?}: {error}; \
                 continuing with the previous auto-vacuum mode (space reclamation degraded)",
				SCHEMA_VERSION,
				started.elapsed()
			),
		}
	}

	/// 目标版本（v6）的完整结构指纹。
	///
	/// 在 [`Store::schema_core_ready`] 的表/列/外键检查之上，再要求 v4 新增索引
	/// `idx_items_kind_created` 存在：v3 库没有它（迁移会建），v4/v5 库缺它则说明
	/// 被外部改坏或迁移未生效，按损坏走 drop-and-rebuild。v5 只改 auto-vacuum
	/// 模式（不是 sqlite_master 结构），因此指纹与 v4 相同，版本号单独由
	/// `PRAGMA user_version` 守卫；v6 追加 `history_changes`（见 `schema/changes.rs`）。
	pub(super) fn schema_ready(conn: &Connection) -> anyhow::Result<bool> {
		if !Self::schema_core_ready(conn)? {
			return Ok(false);
		}
		// v6 指纹增量：变更日志表（见 `schema/changes.rs`）。
		if !changes::history_changes_ready(conn)? {
			return Ok(false);
		}
		let has_kind_created_idx: i64 = conn.query_row(
			"SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_items_kind_created'",
			[],
			|r| r.get(0),
		)?;
		Ok(has_kind_created_idx > 0)
	}

	/// v3 与 v4 共有的结构指纹：表、关键列与外键。
	///
	/// 迁移前的源结构检查与目标版本检查都复用它；v4 新增的索引由
	/// [`Store::schema_ready`] 单独追加。旧 migrate_v2 时代 `user_version=2` 但
	/// `items` 没有 `files_json`，v1 时代也没有 `trusted_peers` / `peer_rules`，
	/// 更早的 `content_cache` 没有 `durable`——只要关键表或关键列缺失就视为
	/// 无法迁移的旧库/损坏库。
	pub(super) fn schema_core_ready(conn: &Connection) -> anyhow::Result<bool> {
		for table in [
			"items",
			"history",
			"content_cache",
			"trusted_peers",
			"peer_rules",
		] {
			let exists: i64 = conn.query_row(
				"SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
				[table],
				|r| r.get(0),
			)?;
			if exists == 0 {
				return Ok(false);
			}
		}

		// 关键列指纹：旧 v2 没有 files_json；本代 v2 已删除 expires_ts_ms。
		// 这样即使某个中间版本也写过 user_version=2，最终代码仍会重建它。
		let mut stmt = conn.prepare("PRAGMA table_info(items)")?;
		let mut rows = stmt.query([])?;
		let mut has_files_json = false;
		let mut has_expires = false;
		while let Some(row) = rows.next()? {
			let name: String = row.get(1)?;
			match name.as_str() {
				"files_json" => has_files_json = true,
				"expires_ts_ms" => has_expires = true,
				_ => {}
			}
		}
		if !has_files_json || has_expires {
			return Ok(false);
		}

		// v3 列指纹：内容表的 durable 标记必须存在。
		let has_durable = conn
			.prepare("PRAGMA table_info(content_cache)")?
			.query_map([], |r| r.get::<_, String>(1))?
			.collect::<rusqlite::Result<Vec<_>>>()?
			.iter()
			.any(|c| c == "durable");
		if !has_durable {
			return Ok(false);
		}

		// 外键指纹：v2 起要求 history.item_id -> items.item_id ON DELETE CASCADE。
		let fk_count: i64 = conn.query_row(
			r#"SELECT COUNT(*) FROM pragma_foreign_key_list('history')
               WHERE "table"='items' AND "from"='item_id' AND on_delete='CASCADE'"#,
			[],
			|r| r.get(0),
		)?;
		Ok(fk_count > 0)
	}
}

/// 当前 `core.db` 的 schema **目标**版本。
///
/// **v4 起采用逐版本增量迁移，不再“版本不匹配即整库重建”（drop-and-rebuild）。**
/// 打开已有库时按 `MIGRATIONS` 表从当前 `PRAGMA user_version` 逐级升级到本常量：
/// 每一步都在**独立事务**里执行 DDL 与版本号更新，任一步失败则整体回滚，库停留在
/// 失败前的版本并在下次启动重试。`items` / `history` / `content_cache` /
/// `trusted_peers` / `peer_rules` 的数据全部保留，用户无需重新配对。
///
/// 版本高于本常量（旧 app 打开新库）直接返回错误，绝不降级、绝不清库。
/// 只有在**目标版本**的结构指纹（`schema_ready`）不一致时才回退到旧的
/// drop-and-rebuild——那是损坏兜底，不是正常升级路径，且会显式写日志。
///
/// 任何未来的 DDL 变更都必须同时：递增本常量、更新 [`SCHEMA_DDL`]（新建库的完整
/// 目标结构）、在 `MIGRATIONS` 追加一条 `旧版本 -> 旧版本 + 1` 的迁移。只改
/// `SCHEMA_DDL` 不改版本号会让已有库继续使用旧结构（v1 时代
/// `CREATE TABLE IF NOT EXISTS` 踩过的坑）。
///
/// 版本历史：
/// - v3（ADR-002 §3.7）：`content_cache.durable INTEGER NOT NULL DEFAULT 1`。
/// - v4：`idx_items_kind_created(kind, created_ts_ms)`（见 `MIGRATIONS`）。
/// - v5（P3 空间回收）：`PRAGMA auto_vacuum=INCREMENTAL`（升级后由一次性 `VACUUM`
///   生效）；维护路径据此用 `PRAGMA incremental_vacuum` 增量归还空闲页。表结构本身
///   不变，版本号是这次一次性转换的守卫（见 `migrate_v4_to_v5`）。
/// - v6（CF1 变更日志）：新增 append-only 的 `history_changes`（`change_seq`
///   AUTOINCREMENT、单调不复用），迁移时按 `history_id` 升序回填现有 `history`
///   行为 `kind=0`。表结构/迁移/写点都在 `schema/changes.rs`。
pub const SCHEMA_VERSION: i64 = 6;

/// 重建时先删除的表：本模块拥有的全部内容/身份表。
///
/// 顺序上 `history` 在 `items` 之前（子表先删，避免外键检查打扰 DROP）；
/// `DROP TABLE` 会一并删除该表上的索引。v1（含更早的 migrate_v1..v3 时代）
/// 用的就是这些表名，没有发现其它历史拼写/别名，因此列表不需要兼容旧名字。
const DROP_OWNED_TABLES_DDL: &str = r"
    -- v6：变更日志也归本模块所有（无外键，先删不影响级联顺序）。
    DROP TABLE IF EXISTS history_changes;
    DROP TABLE IF EXISTS history;
    DROP TABLE IF EXISTS items;
    DROP TABLE IF EXISTS content_cache;
    DROP TABLE IF EXISTS trusted_peers;
    DROP TABLE IF EXISTS peer_rules;
";

/// 目标版本（[`SCHEMA_VERSION`]）的完整 DDL：新建库与损坏兜底重建都执行它。
///
/// 已有库的升级由 `MIGRATIONS` 逐版本完成，不执行本 DDL。因此每次 schema 变更
/// 必须同时更新这里和迁移表，二者描述的是同一个目标结构。**例外**：v6 的
/// `history_changes` DDL 与它的迁移共用同一份文字（`schema/changes.rs` 的
/// `HISTORY_CHANGES_DDL`，由 `Store::rebuild_schema` 追加执行），避免两处漂移。
///
/// 表职责：
/// - `items`：每个剪贴板条目的元数据（内容本体在 CAS，`sha256_hex` 关联 `content_cache`）。
/// - `history`：按账号的历史视图；软删除只置 `is_deleted=1`，不删行。
/// - `history_changes`（v6）：append-only 变更日志；`change_seq` 是增量水位，删除
///   也会在这里留下一条记录（表/迁移/写点见 `schema/changes.rs`）。
/// - `content_cache`：SHA-256 内容的体积、`present` 状态（LRU/GC 依据）与
///   `durable` 持久化标记（1 = 已 fsync 或按策略无需 fsync；0 = 后台同步待完成）。
/// - `trusted_peers`：TOFU 设备指纹（配对信任）。
/// - `peer_rules`：每个设备的共享/接收策略。
///
/// 约束说明（v3 起）：
/// - `items.kind` 用 CHECK 限定为 `kind_to_str` 产出的三个值，防止脏数据。
/// - `history.item_id` 外键到 `items.item_id` 并 `ON DELETE CASCADE`。现有删除路径
///   都是软删除（只置 `is_deleted`），因此 cascade 只在未来做硬删除时兜底：
///   删 items 行时不会留下悬空 history。`clear_core_db` 先删 history 再删 items，
///   不依赖 cascade。
/// - `items.expires_ts_ms` 已删除：全仓库没有任何 TTL 清理逻辑读取它，模型里的
///   `ItemMeta.expires_ts_ms` 仍保留（对外 JSON 形状），读取时恒为 `None`。
/// - `content_cache.durable` 默认 1：本列之前的所有行（以及本地 ingest 写入）都按
///   “已持久化”处理；只有接收路径在 `large-only` 且 ≥ 8 MiB 时才显式写 0。
const SCHEMA_DDL: &str = r"
    -- items 表：存储项的元数据
    CREATE TABLE IF NOT EXISTS items (
      item_id TEXT PRIMARY KEY,
      kind TEXT NOT NULL CHECK (kind IN ('text','image','file_list')),
      owner_device_id TEXT NOT NULL,
      created_ts_ms INTEGER NOT NULL,
      size_bytes INTEGER NOT NULL,
      mime TEXT NOT NULL,
      sha256_hex TEXT NOT NULL,
      preview_json TEXT,
      files_json TEXT
    );
    CREATE INDEX IF NOT EXISTS idx_items_created ON items(created_ts_ms);
    CREATE INDEX IF NOT EXISTS idx_items_sha256 ON items(sha256_hex);
    CREATE INDEX IF NOT EXISTS idx_items_owner_created ON items(owner_device_id, created_ts_ms);
    -- v4：按 kind + 时间范围筛选/统计条目（活动统计、按类型的历史视图）；
    -- 有序前缀 kind 也服务单类型查询，写入成本远低于全表扫描。
    CREATE INDEX IF NOT EXISTS idx_items_kind_created ON items(kind, created_ts_ms);

    -- history 表：追踪项的历史数据；item 被硬删除时级联清掉历史
    CREATE TABLE IF NOT EXISTS history (
      history_id INTEGER PRIMARY KEY AUTOINCREMENT,
      account_uid TEXT NOT NULL,
      item_id TEXT NOT NULL REFERENCES items(item_id) ON DELETE CASCADE,
      sort_ts_ms INTEGER NOT NULL,
      source_device_id TEXT,
      is_deleted INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX IF NOT EXISTS idx_history_account_sort ON history(account_uid, sort_ts_ms DESC);
    CREATE INDEX IF NOT EXISTS idx_history_item ON history(item_id);
    CREATE UNIQUE INDEX IF NOT EXISTS idx_history_account_item ON history(account_uid, item_id);

    -- content_cache 表：存储内容缓存信息
    -- durable：1 = 内容已 fsync 或按策略无需 fsync；0 = 已上报完成但后台 sync_data 待完成
    CREATE TABLE IF NOT EXISTS content_cache (
      sha256_hex TEXT PRIMARY KEY,
      total_bytes INTEGER NOT NULL,
      present INTEGER NOT NULL,
      durable INTEGER NOT NULL DEFAULT 1,
      last_access_ts_ms INTEGER NOT NULL,
      created_ts_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_cache_lru ON content_cache(present, last_access_ts_ms);
    CREATE INDEX IF NOT EXISTS idx_cache_size ON content_cache(present, total_bytes);
    CREATE INDEX IF NOT EXISTS idx_cache_durable ON content_cache(durable);

    -- trusted_peers 表：记录已信任的设备指纹
    CREATE TABLE IF NOT EXISTS trusted_peers (
        account_uid TEXT NOT NULL,
        device_id TEXT NOT NULL,
        fingerprint_sha256 TEXT NOT NULL,
        updated_at_ms INTEGER NOT NULL,
        PRIMARY KEY (account_uid, device_id)
    );

    -- peer_rules 表：存储设备共享策略
    CREATE TABLE IF NOT EXISTS peer_rules (
        account_uid TEXT NOT NULL,
        device_id TEXT NOT NULL,
        share_to_peer INTEGER NOT NULL DEFAULT 1,
        accept_from_peer INTEGER NOT NULL DEFAULT 1,
        updated_at_ms INTEGER NOT NULL,
        PRIMARY KEY (account_uid, device_id)
    );
";

// ---------------------------------------------------------------------------
// P1：增量迁移框架
//
// 约定：迁移表按 `from` 升序排列，每条只负责 `from -> from + 1`。打开旧库时从
// `PRAGMA user_version` 起逐条执行，每条的 DDL/DML 与版本号更新在**同一个事务**
// 里提交；任何一步失败都会回滚该步，库停留在上一步的版本，数据不丢、也不半迁移。
//
// 迁移实现应使用 `IF NOT EXISTS` 等幂等写法：旧库可能已被手工修补过，或在
// 提交前崩溃后重试。迁移函数只拿到 `&Transaction`，无法自行提交或开新事务。
// ---------------------------------------------------------------------------

/// 单条迁移的实现：把库从 `from` 升到 `from + 1`，只允许操作传入的事务。
type MigrationStep = fn(&Transaction<'_>) -> anyhow::Result<()>;

/// 一条注册在 `MIGRATIONS` 表里的迁移。
///
/// 可见性为 `pub(super)`：`Store::migration_from` 是 `pub(super)` 且返回
/// `&'static Migration`，类型若更私有会触发 `private_interfaces` 告警
/// （CI 用 `-D warnings`，必须与函数同可见性）。
pub(super) struct Migration {
	/// 迁移的源版本；成功后 `user_version` 变为 `from + 1`。
	from: i64,
	/// 迁移实现（见 [`MigrationStep`]）。
	apply: MigrationStep,
	/// 单行说明，成功日志会带上。
	description: &'static str,
}

/// 迁移表：唯一的“版本 -> 操作”注册点。
///
/// 新增 schema 版本时：递增 [`SCHEMA_VERSION`]、更新 [`SCHEMA_DDL`]，并在本表
/// 末尾追加一条 `from = 旧目标版本` 的迁移。版本链必须连续，`ensure_schema`
/// 会检查 `from` 到 `SCHEMA_VERSION` 的每一级都有迁移，缺一级就走显式的
/// drop-and-rebuild 兜底。
const MIGRATIONS: &[Migration] = &[
	Migration {
		from: 3,
		apply: migrate_v3_to_v4,
		description: "create items(kind, created_ts_ms) index for kind/time queries",
	},
	Migration {
		from: 4,
		apply: migrate_v4_to_v5,
		description: "enable incremental auto-vacuum (one-time VACUUM after commit)",
	},
	Migration {
		from: 5,
		apply: changes::migrate_v5_to_v6,
		description: "create the append-only history_changes log and backfill existing rows",
	},
];

/// v3 -> v4：为 `items` 增加 `(kind, created_ts_ms)` 组合索引。
///
/// 用途：按类型 + 时间范围筛选或统计条目时避免全表扫描 `items`；索引的有序前缀
/// `kind` 对单类型查询同样有效。索引名/列不改变任何行数据，是纯增量变更。
/// `IF NOT EXISTS` 保证对手工补过索引的库可重复执行。
fn migrate_v3_to_v4(tx: &Transaction<'_>) -> anyhow::Result<()> {
	tx.execute_batch(
		r"
        CREATE INDEX IF NOT EXISTS idx_items_kind_created ON items(kind, created_ts_ms);
        ",
	)?;
	#[cfg(test)]
	if test_hooks::fail_v4_migration() {
		// 测试注入点：DDL 已执行但提交前失败，用来验证事务回滚 + 版本号不前进。
		anyhow::bail!("injected failure in v3 -> v4 migration (test-only)");
	}
	Ok(())
}

/// v4 -> v5：把数据库切到 `auto_vacuum=INCREMENTAL`。
///
/// `PRAGMA auto_vacuum` 的 set 形式在这里只设置连接级的“期望模式”
/// （`nextAutovac`）；已有数据库要把文件真正转换成 auto-vacuum 结构，必须在
/// 事务之外做一次 `VACUUM`。因此本步骤只负责设置期望值（事务内合法），真正的
/// `VACUUM` 由 [`Store::ensure_schema`] 在本事务提交后、用**同一条连接**执行；
/// `VACUUM` 读取的正是 `nextAutovac`。
fn migrate_v4_to_v5(tx: &Transaction<'_>) -> anyhow::Result<()> {
	tx.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
	Ok(())
}

/// v6（CF1）变更日志：DDL、迁移回填、目标指纹、追加/裁剪操作与写点测试。
///
/// 单独成文件是为了让 `schema.rs` 留在 §4.3.4 的文件预算内（G9 纯硬预算），
/// 同时让“这张表的全部事实”只有一个出处。
pub(super) mod changes;

/// 仅测试使用的迁移注入钩子（实现见 `schema/test_hooks.rs`）。
///
/// 用 thread-local 而不是全局 static：`cargo test` 默认并发跑测试，测试线程各自
/// 独立，钩子不会串到其它用例的 `Store::open`。
#[cfg(test)]
mod test_hooks;

#[cfg(test)]
mod test_fixtures;

#[cfg(test)]
mod tests;
