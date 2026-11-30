// cb_core/src/planes/mod.rs
//
// L2 执行体宿主（§4.3.1 / §4.4.2）：一个目录 = 一个执行体 = 独占一种资源。
// 执行体之间只通过 `Cmd` + 结果通道通信，禁止横向 `use` 对方实现（§4.3.2 禁止项 1）。
// t14 只建骨架，宿主化由各里程碑任务落地。

pub mod event;
pub mod log;
pub mod net;
pub mod store;
