// cb_core/src/transport/mod.rs
//
// 机械拆分：QUIC / rustls 适配层的模块声明与导出面。`Transport` 本体在
// `engine.rs`，QUIC 调参集中在 `tuning.rs`（常量收敛到 `proto/limits.rs` 由后续任务
// 处理）。

pub mod cert;
mod engine;
pub mod ports;
mod socket;
mod tls;
pub(crate) mod tuning;

pub use engine::{Transport, TransportMaterial};
pub use quinn::{Connection, RecvStream, SendStream};
