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

// lib.rs 由本任务收口，其他任务不得再改。
//
// 为什么一次性声明全部目标顶层模块（§4.3.1）：并行 owner 各写各的目录时，只要没人
// 需要再动本文件，就不会出现“并发改写 lib.rs 丢代码”。
//
//   L3  api/ runtime/
//   L2  planes/ session/ transport/
//   L1  store/ content/ logs/ policy/ clipboard/ discovery/
//   L0  util/ model/ proto/
//   test testsupport/
//
// 迁移期约定（不改本文件即可完成后续物理拆分）：
// - 顶层模块名是**冻结集合**：`store.rs` → `store/`、`logs.rs` → `logs/`、
//   `proto.rs` → `proto/`、`transport.rs` → `transport/`、`net.rs` → `net/` 都是
//   “文件 → 同名目录模块”，模块名不变；执行体宿主化（例如 `net` → `planes/net`）
//   时旧顶层模块保留为兼容壳（`pub use crate::planes::net::*;`），路径不破坏；
// - 唯一的改名是 `cas` → `content`（§4.3.1）：`content/` 已在下面声明，G2 把
//   `cas.rs` 搬进 `content/` 后，`cas.rs` 保留为 `pub use crate::content::*;` 的
//   兼容壳（`crate::cas::*` 路径继续可用），同样不需要改本文件；
// - 新增顶层模块也不允许改本文件：目标结构已经为各层留好一级模块（`planes/*`、
//   `session/*`、`store/*`、`content/*`、`runtime/*`），新代码写进对应子模块即可；
// - 可见性按 §4.3.3：`planes` / `content` / `runtime` 目标为 `pub(crate)`（本次先按
//   目标声明；已存在的 `pub` 模块留给可见性收敛任务，本任务不扩大也不收缩公开面）。
pub mod api;
pub mod cas;
pub mod clipboard;
pub(crate) mod content;
// 迁移期保留：OPAQUE 密码学原语（ciphersuite/KSF/注册缓存），最终并入
// session/auth/opaque.rs（§4.3.1），届时本行删除、`crypto.rs` 一并移除。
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
