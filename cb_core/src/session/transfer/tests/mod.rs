//! 入站限额 / 会话终止守护的单元测试。
//!
//! 这些用例都不需要真实 socket：限额判定与终止守护都是纯函数 / RAII，
//! 可以独立于 QUIC 连接断言；需要真实连接的行为仍由 `session::tests` 里的
//! `#[ignore]` 网络用例覆盖。
//!
//! t52 阶段 2（纯移动，零语义变更）：原 `transfer_guard_tests` /
//! `sender_auth_hardening_tests` 按主题拆到本目录；用例与断言一字未改。

mod admission;
mod finalize;
mod gates;
mod ranges;
mod sender_auth;
// H4（t4）：`TransferState` 转移表的 model-based 回归。必须留在 crate 内 ——
// `TransferState` / `TransferRegistry` / `TransferEffects` 都是 `pub(crate)`，
// 集成层看不到"合法转移/非法转移"本身（公共面那半份在
// `cb_core/tests/transfer_state_model.rs`）。
mod state_model;
