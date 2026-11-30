//! ClipBridge C ABI 桥接层（Windows / macOS / Android 三个平台共用同一份实现）。
//!
//! # 句柄契约（§4.8.4）
//!
//! - `cb_init` 返回的 `cb_handle` 是**世代索引**（`(index << 32) | generation`），
//!   不是指针：不得解引用、不得持久化、不得跨进程传递。
//! - `CB_HANDLE_INVALID = 0` 恒非法；槽位释放时 `generation += 1`，旧句柄自动失效。
//!   空 / 失效 / 已关闭句柄一律返回 `CORE_SHUTTING_DOWN` 的 envelope（不 panic、
//!   不解引用已释放内存）。
//! - 同一句柄**允许**被多线程并发调用（句柄表内部 `RwLock` + `Arc` 保活），
//!   壳侧不再需要把所有 FFI 调用串行化。
//!
//! # 实现位置
//!
//! 真正的 C ABI 实现只存在于 `cb_core_ffi`（`crates/cb_core_ffi`），只写一次。本 crate
//! 仍然是独立的 cdylib / ABI 边界包（路径、包名、`crate-type` 与头文件都不变），只是通过
//! `pub use cb_core_ffi::exports::*;` 把同一份完整导出表面（§4.8.7 的 35 个符号）挂到这里。
//!
//! `bridge.rs` / `error.rs` 保留为一行 re-export shim，以维持文档中的目录布局。

pub use cb_core_ffi::exports::*;

mod bridge;
mod error;

#[cfg(test)]
mod tests;
