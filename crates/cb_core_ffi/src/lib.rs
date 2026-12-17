//! ClipBridge 唯一跨端原生交付库（`cb_core_ffi`）。
//!
//! 单一 cdylib 同时承载：
//! - **`cb_core` UniFFI namespace**：`CoreClient`、顶层 Profile 工具、事件/日志/密钥库
//!   回调与强类型错误（本 crate 的 `uniffi::setup_scaffolding!("cb_core")`）；
//! - **`cb_log_store` UniFFI namespace**：由 `cb_log_store` crate 独立声明脚手架，
//!   通过本 crate 的 `cb_log_store::__force_link()` 链接进同一个原生库（两者零 Cargo
//!   业务耦合，`CoreClient` 上不得出现任何日志查询/统计/删除接口）；
//! - **`cb_data_*` 五个 C 数据面原语**：唯一头文件 `include/cb_data.h`（见 `data_plane`）。
//!
//! 控制面符号一律由 UniFFI 生成；除 `cb_data_*` 外手写 `#[no_mangle]` 导出为零。

// 让链接器保留 `cb_log_store` crate 及其 UniFFI scaffolding；运行时调用点见
// `api::CoreClient::new` 中的 `cb_log_store::__force_link()`。
pub use cb_log_store as _cb_log_store_link;

pub mod api;
pub mod callback_gate;
pub mod clipboard_types;
pub mod data_plane;
pub mod error;
pub mod maintenance_types;
pub mod peer_types;
pub mod policy_types;
pub mod transfer_types;
pub mod types;

pub use api::*;
pub use clipboard_types::*;
pub use error::*;
pub use maintenance_types::*;
pub use peer_types::*;
pub use policy_types::*;
pub use transfer_types::*;
pub use types::*;

uniffi::setup_scaffolding!("cb_core");
