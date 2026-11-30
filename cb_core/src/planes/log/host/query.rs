// cb_core/src/planes/log/host/query.rs
//
// t18 机械拆分：从 `planes/log/host.rs` 原样搬出的 `LogSink` 查询/清理命令面（纯移动，零行为变更）。
// 这些方法只把参数翻译成 [`LogCmd`] 走命令面，不直接碰 `logs.db`。

use super::*;
use crate::logs::{LogEntry, LogStats, PruneStats, SourceStats};

impl LogSink {
	/// 查询 `after_id` 之后的日志（增量 tail）。
	#[allow(dead_code)] // 调用方：t23 把 FFI 日志入口迁到命令面后使用
	pub fn query_after_id(
		&self,
		after_id: i64,
		level_min: i32,
		like: Option<&str>,
		limit: i32,
		lang: Option<&str>,
	) -> anyhow::Result<Vec<LogEntry>> {
		self.request(|reply| LogCmd::AfterId {
			after_id,
			level_min,
			like: like.map(str::to_string),
			limit,
			lang: lang.map(str::to_string),
			reply,
		})
	}

	/// 查询 `before_id` 之前（更早写入）的日志。
	#[allow(dead_code)] // 调用方：t23 把 FFI 日志入口迁到命令面后使用
	pub fn query_before_id(
		&self,
		before_id: i64,
		level_min: i32,
		like: Option<&str>,
		limit: i32,
		lang: Option<&str>,
	) -> anyhow::Result<Vec<LogEntry>> {
		self.request(|reply| LogCmd::BeforeId {
			before_id,
			level_min,
			like: like.map(str::to_string),
			limit,
			lang: lang.map(str::to_string),
			reply,
		})
	}

	/// 查询最新写入的日志（初始加载）。
	#[allow(dead_code)] // 调用方：t23 把 FFI 日志入口迁到命令面后使用
	pub fn query_latest(
		&self,
		level_min: i32,
		like: Option<&str>,
		limit: i32,
		lang: Option<&str>,
	) -> anyhow::Result<Vec<LogEntry>> {
		self.request(|reply| LogCmd::Latest {
			level_min,
			like: like.map(str::to_string),
			limit,
			lang: lang.map(str::to_string),
			reply,
		})
	}

	/// 查询时间范围日志（分页）。
	#[allow(clippy::too_many_arguments)]
	#[allow(dead_code)] // 调用方：t23 把 FFI 日志入口迁到命令面后使用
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
		self.request(|reply| LogCmd::Range {
			start_ms,
			end_ms,
			level_min,
			like: like.map(str::to_string),
			limit,
			offset,
			lang: lang.map(str::to_string),
			reply,
		})
	}

	/// 统计（行数/首末时间戳/按 level 计数）。
	#[allow(dead_code)] // 调用方：t23 把 FFI 日志入口迁到命令面后使用
	pub fn stats(&self) -> anyhow::Result<LogStats> {
		self.request(|reply| LogCmd::Stats { reply })
	}

	/// 来源统计（component / category 分布）。
	#[allow(dead_code)] // 调用方：t23 把 FFI 日志入口迁到命令面后使用
	pub fn source_stats(&self) -> anyhow::Result<SourceStats> {
		self.request(|reply| LogCmd::SourceStats { reply })
	}

	/// 立即执行一次保留策略（参数仍是 7 天 / 20 万行 / VACUUM 门槛 1 万行）。
	#[allow(dead_code)] // 调用方：t23 把 FFI 日志入口迁到命令面后使用
	pub fn prune_now(&self, now_ms: i64) -> anyhow::Result<PruneStats> {
		self.request(|reply| LogCmd::Prune { now_ms, reply })
	}

	/// 删除指定时间之前的日志。
	#[allow(dead_code)] // 调用方：t23 把 FFI 日志入口迁到命令面后使用
	pub fn delete_before(&self, cutoff_ms: i64) -> anyhow::Result<i64> {
		self.request(|reply| LogCmd::DeleteBefore { cutoff_ms, reply })
	}

	/// 按 ID 列表删除日志。
	#[allow(dead_code)] // 调用方：t23 把 FFI 日志入口迁到命令面后使用
	pub fn delete_by_ids(&self, ids: &[i64]) -> anyhow::Result<i64> {
		self.request(|reply| LogCmd::DeleteByIds {
			ids: ids.to_vec(),
			reply,
		})
	}

	/// 清空日志库。
	#[allow(dead_code)] // 调用方：t23 把 FFI 日志入口迁到命令面后使用
	pub fn clear_logs_db(&self) -> anyhow::Result<()> {
		self.request(|reply| LogCmd::Clear { reply })
	}
}
