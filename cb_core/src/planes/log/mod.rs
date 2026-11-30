// cb_core/src/planes/log/mod.rs
//
// 日志执行体宿主（§4.4.2 的 `cb-log-writer`）：**唯一**拥有 `logs.db` 写者与日志队列，
// 对外只暴露命令面 [`LogCmd`] 与 [`LogHealth`]。
//
// 结构（§4.3.1）：
// - `cmd.rs`  ：命令面（写入/查询/清理/统计/health）与待写记录；
// - `host.rs` ：专用 `cb-log-writer` 线程 + 有界队列 + 批处理 + 保留策略 +
//   [`LogExecutor`]（执行体句柄）/ [`LogSink`]（可克隆命令面句柄）；
// - `host/executor.rs`：writer 线程主循环 + 控制命令串行执行 + 批量写事务；
// - `host/prune.rs`   ：运行期保留策略；`host/query.rs`：查询/清理命令面；
// - `host/tests.rs`   ：执行体测试
//   （t18 机械拆分，纯移动；`host.rs` 仍是句柄与常量唯一出处）。
//
// 兼容壳：`cb_core/src/logs/sink.rs` 保留 `pub use`，因此
// `crate::logs::{LogSink, LOG_SINK_CAPACITY, LOG_SINK_JOIN_TIMEOUT, LogHealth}`
// 旧路径不变（api/net/session 零改动；lib.rs 冻结说明允许该模式）。
// 新代码请直接用 `crate::planes::log::{LogExecutor, LogCmd, LogHealth}`。

mod cmd;
mod host;

pub use cmd::{LogCmd, LogHealth, LogRecord};
pub use host::{LogExecutor, LogSink, LOG_SINK_CAPACITY, LOG_SINK_JOIN_TIMEOUT};

use std::sync::{Arc, Mutex};

/// 过渡兼容垫片（t23）：FFI 侧仍直接 `core.inner.log_store().lock()` 访问 9 个日志入口。
///
/// t23 把这些入口改成命令面后，本别名与 `api::Inner.log_store` 一起删除
/// （届时 `logs.db` 连接就只由执行体线程持有）。这里用完整路径
/// `Mutex<crate::logs::LogStore>` 书写，便于 G 门禁按共享锁形式收敛。
pub(crate) type SharedStore = Arc<Mutex<crate::logs::LogStore>>;
