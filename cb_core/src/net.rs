// cb_core/src/net.rs
//
// 网络执行体的**稳定路径出口**：实现住在 `planes/net/`，本文件只把
// `crate::net::{NetCmd, NetManager}` 这两条路径固定下来（crate 内其余模块照旧按
// 这两条路径引用，实现搬家不影响它们的 `use`）。

pub use crate::planes::net::{NetCmd, NetManager};
