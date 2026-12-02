// cb_core/src/net.rs
//
// 网络执行体的**稳定路径出口**：实现住在 `planes/net/`，本文件只把
// `crate::net::{NetCmd, NetHandle, NetHealth, NetManager}` 这几条路径固定下来
// （crate 内其余模块照旧按这些路径引用，实现搬家不影响它们的 `use`）。
//
// F1：新增 `NetHandle` —— 跨重建稳定的网络命令面。重建只替换“平面”
// （Transport/mDNS/会话），不换句柄，因此 `Inner::net` 在整个 Core 生命周期里
// 持有同一份；`get_status().health.net` 也由它的 `health()` 投影。
// 网络监督器（`planes/net/supervisor`）的启动入口与退避策略也在这里出口，
// `Core::try_init` 与测试都按 `crate::net::*` 引用。

pub(crate) use crate::planes::net::{
	spawn_net_supervisor, NetRestartPolicy, NetSupervisorStatus, PlaneDeps,
};
pub use crate::planes::net::{NetCmd, NetHandle, NetHealth, NetManager};
