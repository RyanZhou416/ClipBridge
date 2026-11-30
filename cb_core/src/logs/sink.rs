// cb_core/src/logs/sink.rs
//
// G3b（t33，§4.4.2）：`cb-log-writer` 执行体已搬到 `cb_core/src/planes/log/`，
// 本文件只保留**兼容壳**——旧路径 `crate::logs::{LogSink, LogHealth,
// LOG_SINK_CAPACITY, LOG_SINK_JOIN_TIMEOUT}` 不变（api/net/session 零改动）。
//
// 依据：`lib.rs` 的迁移期约定明确允许“执行体宿主化后旧顶层模块保留
// `pub use` 兼容壳，路径不破坏”。新代码请直接使用
// `crate::planes::log::{LogExecutor, LogCmd, LogHealth}`。
//
// 参数零变更（t33 禁止改）：队列 4096 / 单批 256 / 空闲轮询 500 ms /
// 丢弃率汇报 5 s / join 上限 10 s / 保留策略触发（5 min 或 1 万条）。

pub use crate::planes::log::{LogHealth, LogSink, LOG_SINK_CAPACITY, LOG_SINK_JOIN_TIMEOUT};
