// cb_core/src/logs/sink.rs
//
// 日志执行体句柄的**稳定路径出口**：实现住在 `cb_core/src/planes/log/`，本文件只把
// `crate::logs::{LogSink, LogHealth, LOG_SINK_CAPACITY, LOG_SINK_JOIN_TIMEOUT}` 这四条
// 路径固定下来（api/net/session 都按它们引用）。`LogExecutor` / `LogCmd` 只在
// `crate::planes::log` 下公开。
//
// 队列/批处理/join 上限/保留策略的参数由执行体实现持有（见 `planes/log/host.rs`），
// 本文件不复制一份。

pub use crate::planes::log::{LogHealth, LogSink, LOG_SINK_CAPACITY, LOG_SINK_JOIN_TIMEOUT};
