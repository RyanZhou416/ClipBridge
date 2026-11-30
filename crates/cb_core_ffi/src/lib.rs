//! ClipBridge 共享 C ABI 实现（shared C ABI implementation）。
//!
//! 这是 Windows、macOS、Android 三个 `platforms/*/core-ffi` cdylib 共同依赖的
//! **唯一实现**。三个平台包仍然各自是独立的 cdylib / ABI 边界包，只是用
//! `pub use cb_core_ffi::exports::*;` 把这里的 `cb_*` 导出到自己的 cdylib 中。
//!
//! # 为什么是 rlib
//!
//! 本 crate 只包含实现，不产生 cdylib；真正的 ABI 产物（DLL / dylib / .so）仍由
//! 三个平台 crate 各自生成，因此头文件、包名、路径和发布流程都不变。
//!
//! # 句柄并发契约（§4.8.2 / §4.8.4）
//!
//! - [`exports::cb_init`] 返回的 `cb_handle` 是**世代索引**（`(index << 32) | generation`），
//!   不是指针：外壳不得解引用、不得持久化、不得跨进程传递；
//! - `CB_HANDLE_INVALID = 0` 恒非法；槽位释放时 `generation += 1`，旧句柄自动失效，
//!   所有入口对空 / 失效句柄返回 `CORE_SHUTTING_DOWN` 的 envelope，**不 panic**；
//! - 同一句柄**允许**被多线程并发调用：句柄表内部 `RwLock` + `Arc` 保活，
//!   不再要求壳侧把所有调用串行化（旧版的 `busy` 重入标记已删除）；
//! - 回调仍在单一 `cb-event-pump` 线程上触发（§4.5.2），回调内禁止再调 `cb_*` 命令。
//!
//! # 模块
//!
//! - [`envelope`]：JSON envelope（§4.8.6 A）、`ret()` 与 `catch_unwind` 边界。
//! - [`handle`]：世代句柄表、`instance_id` / `event_seq`、幂等 shutdown 语义。
//! - [`marshal`]：C 字符串 / DTO 解析（历史 `bridge.rs` 内容）。
//! - [`errors`]：稳定错误码（历史 `error.rs` 内容，对齐 §4.7.1 `ErrorCode`）。
//! - [`exports`]：全部 `#[no_mangle] pub extern "C" fn cb_*`，只写一次（35 符号）。

// C ABI 入口必须接收裸指针，且不能声明成 `unsafe fn`（否则头文件语义与 C 侧调用约定都要改）。
// 空指针 / 世代 / 存活检查由每个入口的 `enter()` 统一完成，因此在本 crate 统一关闭该 lint。
// 说明：这条 lint 在 clippy 里是 deny-by-default，不关掉会让 `cargo clippy` 直接编译失败。
#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub mod envelope;
pub mod errors;
pub mod exports;
pub mod handle;
pub mod marshal;
