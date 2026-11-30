// cb_core/src/planes/log/cmd.rs
//
// 日志执行体 `cb-log-writer` 的命令面（§4.4.2 / §4.3.2：执行体之间只通过
// `Cmd` + 结果通道通信）。`logs.db` 连接只属于执行体线程；任何调用方（api / net /
// session / FFI 迁移后）都只能把 [`LogCmd`] 投进它的有界队列并等待回复。
//
// 通道分级（与 §4.4.5 的“日志 sink”一致，参数零变更）：
// - 写入：`LogCmd::Write`，非阻塞 `try_send`；队列满/已关闭只计丢弃，绝不阻塞调用方。
// - 查询/清理/统计/health：同一队列（单写者串行执行），调用方阻塞等待有界回复。
// - 关闭：drop sender（`LogSink::flush_and_join`）→ 执行体排空后退出。

use std::sync::mpsc::SyncSender;

use crate::logs::{LogEntry, LogStats, PruneStats, SourceStats};

/// 命令回复通道（容量 1，执行体写一次；调用方有界等待）。
pub(crate) type LogReply<T> = SyncSender<anyhow::Result<T>>;

/// 队列中的一条待写日志。
///
/// 所有字段都是拥有所有权的 `String`：调用方（Tokio worker）只做字符串复制与
/// `try_send`，真正的 JSON 编码 / SQLite INSERT 全部发生在 `cb-log-writer` 线程。
#[derive(Debug)]
pub struct LogRecord {
	pub(crate) ts_utc: i64,
	pub(crate) level: i32,
	pub(crate) component: String,
	pub(crate) category: String,
	pub(crate) message_en: String,
	pub(crate) message_zh_cn: Option<String>,
	pub(crate) exception: Option<String>,
	pub(crate) props_json: Option<String>,
}

impl LogRecord {
	/// 构造一条待写记录（时间戳在这里取，保证与调用顺序一致）。
	pub(crate) fn new(
		level: i32,
		component: &str,
		category: &str,
		message_en: &str,
		message_zh_cn: Option<&str>,
		exception: Option<&str>,
	) -> Self {
		Self {
			ts_utc: crate::util::now_ms(),
			level,
			component: component.to_string(),
			category: category.to_string(),
			message_en: message_en.to_string(),
			message_zh_cn: message_zh_cn.map(ToString::to_string),
			exception: exception.map(ToString::to_string),
			props_json: None,
		}
	}
}

/// 执行体健康快照（§4.4.8：`get_status().health` 里的日志执行体一项）。
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct LogHealth {
	/// 执行体线程仍能应答命令（`false` = 已关闭或卡死）。
	pub alive: bool,
	/// 已入队但尚未提交的写命令数（估算值，仅用于观察背压）。
	pub queued: u64,
	/// 已成功提交的记录数。
	pub written: u64,
	/// 因队列满/已关闭而丢弃的记录数（非零即背压，需调大容量或检查写盘）。
	pub dropped: u64,
}

/// 日志执行体的唯一命令集：写入 / 查询 / 清理 / 统计 / health / 关闭。
///
/// 变体由执行体线程消费；查询/清理变体的调用方在 t23（把 FFI 9 个日志入口迁到命令面）
/// 之前只有执行体测试，故整体 `allow(dead_code)`。
#[derive(Debug)]
#[allow(dead_code)]
pub enum LogCmd {
	/// 写入一条日志（非阻塞路径；队列满时调用方计丢弃）。
	Write(LogRecord),
	/// 查询 `after_id` 之后的日志（增量 tail，按 ID 选页）。
	AfterId {
		after_id: i64,
		level_min: i32,
		like: Option<String>,
		limit: i32,
		lang: Option<String>,
		reply: LogReply<Vec<LogEntry>>,
	},
	/// 查询 `before_id` 之前（更早写入）的日志（向上滚动加载）。
	BeforeId {
		before_id: i64,
		level_min: i32,
		like: Option<String>,
		limit: i32,
		lang: Option<String>,
		reply: LogReply<Vec<LogEntry>>,
	},
	/// 查询最新写入的日志（初始加载）。
	Latest {
		level_min: i32,
		like: Option<String>,
		limit: i32,
		lang: Option<String>,
		reply: LogReply<Vec<LogEntry>>,
	},
	/// 查询时间范围日志（分页）。
	Range {
		start_ms: i64,
		end_ms: i64,
		level_min: i32,
		like: Option<String>,
		limit: i32,
		offset: i32,
		lang: Option<String>,
		reply: LogReply<Vec<LogEntry>>,
	},
	/// 统计（行数/首末时间戳/按 level 计数）。
	Stats { reply: LogReply<LogStats> },
	/// 来源统计（component / category 分布）。
	SourceStats { reply: LogReply<SourceStats> },
	/// 立即执行一次保留策略（参数仍是 7 天 / 20 万行 / VACUUM 门槛 1 万行）。
	Prune {
		now_ms: i64,
		reply: LogReply<PruneStats>,
	},
	/// 删除指定时间之前的日志。
	DeleteBefore {
		cutoff_ms: i64,
		reply: LogReply<i64>,
	},
	/// 按 ID 列表删除日志。
	DeleteByIds { ids: Vec<i64>, reply: LogReply<i64> },
	/// 清空日志库。
	Clear { reply: LogReply<()> },
	/// 健康快照。
	Health { reply: SyncSender<LogHealth> },
	/// 显式停机（幂等；正常关闭走 drop sender + 排空）。
	#[allow(dead_code)]
	Shutdown,
}
