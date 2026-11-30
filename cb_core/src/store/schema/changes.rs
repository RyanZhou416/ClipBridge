// cb_core/src/store/schema/changes.rs
//
// CF1（v5 -> v6）：`history_changes` 变更日志——DDL、迁移回填、目标指纹、
// 追加/裁剪操作与这些写点的测试。
//
// # 解决什么问题
//
// `after_seq` 过去扫的是 `history.history_id`（**插入序**）：删除不给行分配新
// 序号，所以“删掉一条旧条目”对增量消费者**永久不可见**；软删（`is_deleted=1`）
// 同样看不见——行 id 还是旧的，落在 `history_id > after_seq` 之外。本表给每一次
// 可见性变化（插入 / 删除）分配单调、**不复用**的 `change_seq`，删除于是也能被
// 增量发现。
//
// # 它不是 Transactional Outbox（§4.11.3 否决的是那个）
//
// Outbox 解决“业务写与事件发布的原子性”，因此必须有 delivery cursor / ack /
// 重试次数 / 投递状态机，并由发布者主动 push。本表没有发布者，也没有
// “已投递 / 未投递 / 重试”任何列：它只是**查询侧**变更日志——消费者拿自己的
// `change_seq` 水位来 **pull**（`WHERE account_uid=? AND change_seq > ?`），
// 拿到哪里算哪里，不回写 ack，也没有需要重试的东西。所以这里不会长出第二套
// 状态机，也不引入任何投递语义。
//
// # 生命周期
//
// append-only：只由 TTL 裁剪（`Store::prune_history_changes`）收口，绝不由业务
// 删行——`change_seq` 的水位依赖“旧记录只会因 TTL 消失”，而不是被业务逻辑删掉。

use rusqlite::{params, Connection, Transaction};

use super::super::Store;

/// `history_changes.kind`：条目变为可见（`history` 行新建）。
pub(crate) const HISTORY_CHANGE_INSERT: i64 = 0;

/// `history_changes.kind`：条目不再可见（用户软删，或保留策略硬删）。
pub(crate) const HISTORY_CHANGE_DELETE: i64 = 1;

/// v6 新增的 DDL：变更日志表 + `(account_uid, change_seq)` 索引。
///
/// 与 `SCHEMA_DDL`（`store/schema.rs`）一起构成**目标结构**：新建库与损坏兜底
/// 重建时两段都执行；v5 -> v6 迁移也复用本常量，因此 DDL 文字只有一处，不会
/// 出现“新库结构”与“迁移结果”漂移。
///
/// 列语义：
/// - `change_seq`：水位。`AUTOINCREMENT` 保证单调递增且**不复用**已删行的序号
///   （普通 rowid 在删掉最大行后可能复用，那会让消费者的水位回溯并漏数据）；
/// - `account_uid`：变更所属账号（历史视图按账号隔离，日志同样按账号隔离）；
/// - `item_id`：变更对象（不设外键：条目本体可能已经被硬删掉，日志必须留下）；
/// - `kind`：`0 = insert`、`1 = delete`（见上面两个常量）；
/// - `changed_at_ms`：变更发生时间，TTL 裁剪的唯一判据。
pub(super) const HISTORY_CHANGES_DDL: &str = r"
    -- history_changes：查询侧变更日志（append-only；无发布状态，不是 outbox）
    CREATE TABLE IF NOT EXISTS history_changes (
      change_seq    INTEGER PRIMARY KEY AUTOINCREMENT,
      account_uid   TEXT    NOT NULL,
      item_id       TEXT    NOT NULL,
      kind          INTEGER NOT NULL,   -- 0 = insert, 1 = delete
      changed_at_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_history_changes_account_seq
      ON history_changes(account_uid, change_seq);
";

/// v5 -> v6：建变更日志表，并为现有 `history` 行按 `history_id` 升序各回填一条
/// `kind=0`（插入）。
///
/// 回填顺序 = 历史插入顺序，使 `change_seq` 与既有插入历史一致（消费者把水位
/// 从 `history_id` 换成 `change_seq` 时不会乱序）。`changed_at_ms` 取
/// `history.sort_ts_ms`（该行进入历史的时间）：TTL 口径因此与语义一致——早于
/// 窗口的回填行会在后续维护裁剪中消失，落后超过窗口的消费者必须重新全量拉取。
///
/// `INSERT ... SELECT ... ORDER BY` 依赖 SQLite 按 SELECT 的输出顺序分配
/// AUTOINCREMENT 值（`store::schema::changes::tests` 有断言覆盖）。SQL 里的 `0`
/// 就是 [`HISTORY_CHANGE_INSERT`]（SQL 文本无法插值常量，见 DDL 里的列注释）。
///
/// 迁移只能操作传入的事务：DDL、回填与 `user_version` 同事务提交，失败即整级
/// 回滚（库停在上一个版本，下次启动重试）。
pub(super) fn migrate_v5_to_v6(tx: &Transaction<'_>) -> anyhow::Result<()> {
	tx.execute_batch(HISTORY_CHANGES_DDL)?;
	tx.execute(
		r"
        INSERT INTO history_changes(account_uid, item_id, kind, changed_at_ms)
        SELECT account_uid, item_id, 0, sort_ts_ms
        FROM history
        ORDER BY history_id ASC
        ",
		[],
	)?;
	Ok(())
}

/// 目标版本（v6）的指纹增量：变更日志表与它的账号索引必须都存在。
///
/// 缺任一即视为结构被改坏（走 drop-and-rebuild 兜底）；版本号本身仍由
/// `PRAGMA user_version` 守卫。
pub(super) fn history_changes_ready(conn: &Connection) -> anyhow::Result<bool> {
	let present: i64 = conn.query_row(
		r"SELECT COUNT(*) FROM sqlite_master
           WHERE name IN ('history_changes', 'idx_history_changes_account_seq')",
		[],
		|r| r.get(0),
	)?;
	Ok(present == 2)
}

/// 在**调用方的事务**里追加一条变更日志（插入写点用）。
///
/// 不另开连接：所有写都在 `cb-store` 单写者线程内，且与行变更同事务——变更日志
/// 与行状态要么一起生效、要么一起回滚，不会留下“行变了但没有变更记录”的空洞。
///
/// 删除写点的谓词各不相同，因此各自有专用入口（见下面三个
/// `append_delete_*`）：它们把“哪些行会变”的子查询与对应的行变更语句写成同一
/// 份文字，调用方在同一个事务里先调这里、再执行行变更。
pub(crate) fn append(
	tx: &Transaction<'_>,
	account_uid: &str,
	item_id: &str,
	kind: i64,
	at_ms: i64,
) -> anyhow::Result<()> {
	tx.execute(
		r"INSERT INTO history_changes(account_uid, item_id, kind, changed_at_ms)
           VALUES (?1, ?2, ?3, ?4)",
		params![account_uid, item_id, kind, at_ms],
	)?;
	Ok(())
}

/// `Store::soft_delete_item` 的变更日志。
///
/// 只记**本次真正翻成 `is_deleted=1`** 的行：重复删除是幂等的（第二次 UPDATE
/// 仍影响 1 行），但状态没有变化，不该再追加一条变更。
pub(crate) fn append_delete_for_item(
	tx: &Transaction<'_>,
	account_uid: &str,
	item_id: &str,
	at_ms: i64,
) -> anyhow::Result<()> {
	tx.execute(
		r"INSERT INTO history_changes(account_uid, item_id, kind, changed_at_ms)
           SELECT account_uid, item_id, ?3, ?4
           FROM history
           WHERE account_uid=?1 AND item_id=?2 AND is_deleted=0",
		params![account_uid, item_id, HISTORY_CHANGE_DELETE, at_ms],
	)?;
	Ok(())
}

/// `Store::soft_delete_history_keep_latest` 的变更日志。
///
/// 子查询与那条 `UPDATE history SET is_deleted=1` 的 `WHERE history_id IN (...)`
/// **逐字一致**（只在事务内先跑一次）；谓词若改动必须同步这两处，否则日志会与
/// 实际软删的行错位。
pub(crate) fn append_delete_for_keep_latest(
	tx: &Transaction<'_>,
	account_uid: &str,
	keep_latest: i64,
	at_ms: i64,
) -> anyhow::Result<()> {
	tx.execute(
		r"
        INSERT INTO history_changes(account_uid, item_id, kind, changed_at_ms)
        SELECT account_uid, item_id, ?3, ?4
        FROM history
        WHERE history_id IN (
            SELECT history_id
            FROM history
            WHERE account_uid=?1 AND is_deleted=0
            ORDER BY sort_ts_ms DESC, history_id DESC
            LIMIT -1 OFFSET ?2
        )
        ",
		params![account_uid, keep_latest, HISTORY_CHANGE_DELETE, at_ms],
	)?;
	Ok(())
}

/// `Store::purge_history_oldest_excess` 的变更日志（保留策略硬删）。
///
/// 硬删是不可被 `history_id` 观测的物理删除，所以这是“删除对增量消费者可见”的
/// **唯一**证据。子查询与那条 `DELETE FROM history` 逐字一致，调用方必须在同一
/// 事务里先写日志、再删行（顺序保证“日志是行变化的原因”，中途失败两者一起回滚）。
pub(crate) fn append_delete_for_oldest_excess(
	tx: &Transaction<'_>,
	account_uid: &str,
	excess: i64,
	at_ms: i64,
) -> anyhow::Result<()> {
	tx.execute(
		r"
        INSERT INTO history_changes(account_uid, item_id, kind, changed_at_ms)
        SELECT account_uid, item_id, ?3, ?4
        FROM history
        WHERE history_id IN (
            SELECT history_id
            FROM history
            WHERE account_uid=?1
            ORDER BY sort_ts_ms ASC, history_id ASC
            LIMIT ?2
        )
        ",
		params![account_uid, excess, HISTORY_CHANGE_DELETE, at_ms],
	)?;
	Ok(())
}

impl Store {
	/// 按 TTL 裁剪变更日志：删除 `changed_at_ms < cutoff_ms` 的**最旧**记录。
	///
	/// - `limit` 是单次上限（与 `compact_orphan_items` / `compact_unreferenced_cache_rows`
	///   同风格）：维护线程每 60 s 推进一批，绝不在写连接上一次做无界 DELETE；
	/// - 只删旧行不会让水系倒退：`sqlite_sequence` 的计数器不回退，裁剪之后新写入
	///   的 `change_seq` 仍然大于任何已删除的序号（序号不复用）；
	/// - 返回本次实际删除的行数（`limit <= 0` 时什么都不做）。
	pub fn prune_history_changes(&mut self, cutoff_ms: i64, limit: i64) -> anyhow::Result<i64> {
		if limit <= 0 {
			return Ok(0);
		}
		let deleted = self.conn.execute(
			r"
            DELETE FROM history_changes
            WHERE change_seq IN (
                SELECT change_seq
                FROM history_changes
                WHERE changed_at_ms < ?1
                ORDER BY change_seq ASC
                LIMIT ?2
            )
            ",
			params![cutoff_ms, limit],
		)?;
		Ok(deleted as i64)
	}
}

/// CF1 变更日志的测试：写点、`change_seq` 单调性、TTL 裁剪、账号隔离与迁移回填。
///
/// 分文件是为了让本文件留在 §4.3.4 的 600 行预算内（G9 纯硬预算）。
#[cfg(test)]
mod tests;
