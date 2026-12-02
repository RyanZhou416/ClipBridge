#![warn(clippy::pedantic)]
#![allow(
	clippy::tabs_in_doc_comments,
	clippy::missing_errors_doc,
	clippy::missing_panics_doc,
	clippy::must_use_candidate,
	clippy::doc_markdown,
	clippy::too_many_lines,
	clippy::similar_names,
	clippy::struct_field_names,
	clippy::if_not_else,
	clippy::used_underscore_binding,
	clippy::module_name_repetitions,
	clippy::cast_possible_wrap,
	clippy::cast_possible_truncation,
	clippy::cast_sign_loss,
	// 机械拆分后的子模块统一用 `use super::*;` 继承父模块私有项（Rust 惯用法）。
	// 逐个枚举会让拆分文件与父模块强耦合，反而更难维护。
	clippy::wildcard_imports
)]

// 顶层模块声明（§4.3.1）：模块树按依赖方向分层，依赖只向下。
//
//   L3  api/ runtime/
//   L2  planes/ session/ transport/
//   L1  store/ content/ logs/ policy/ clipboard/ discovery/
//   L0  util/ model/ proto/
//   test testsupport/
//
// 约定（新增/移动模块时保持）：
// - 顶层模块名是**冻结集合**：`store.rs` → `store/`、`logs.rs` → `logs/`、
//   `proto.rs` → `proto/`、`transport.rs` → `transport/`、`net.rs` → `net/` 都是
//   “文件 → 同名目录模块”，模块名不变；执行体宿主化（例如 `net` → `planes/net`）
//   后顶层模块只做 `pub use`，作为 `crate::net::*` 这类路径的稳定出口；
// - 唯一的改名是 `cas` → `content`（§4.3.1）：实现在 `content/`，`cas.rs` 只固定
//   `crate::cas::*` 这组路径；
// - 新代码写进对应层的子模块：一级模块已经为各层留好（`planes/*`、`session/*`、
//   `store/*`、`content/*`、`runtime/*`），不需要新增顶层模块；
// - 可见性按 §4.3.3：`planes` / `content` / `runtime` 是 `pub(crate)`；顶层 `pub`
//   模块对外公开，收缩公开面属于单独评估的接口变更。
pub mod api;
pub mod cas;
pub mod clipboard;
pub(crate) mod content;
// OPAQUE 密码学原语（ciphersuite / KSF / 注册缓存）的归属是 §4.3.1 的
// `session/auth/opaque.rs`；合并完成前它们住在 `crypto.rs`，本行随合并一起删除。
pub mod crypto;
pub mod discovery;
pub mod logs;
pub mod model;
pub mod net;
pub(crate) mod planes;
pub mod policy;
pub mod prelude;
pub mod proto;
pub(crate) mod runtime;
pub mod session;
pub mod store;
pub mod testsupport;
pub mod transport;
pub mod util;
