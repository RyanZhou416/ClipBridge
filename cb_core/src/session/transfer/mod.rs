// cb_core/src/session/transfer/mod.rs
//
// t20 阶段 A（纯移动 + 标识符改名，零语义变更）：t18 整块搬来的 C1 传输执行体按
// §4.3.1 / §4.4.10 细分为：
//   - `plan.rs`  区间规划、流级自适应（`StreamAdapt`，与连接级 `ConnBackoff` 严格区分）、路由判定；
//   - `recv.rs`  入站：ContentBegin 准入、payload 接收/校验、finalize；
//   - `send.rs`  出站：ContentGet 准入、区间发送、取消；
//   - `state.rs` / `registry.rs` 传输状态机与 `finish_transfer` 唯一出口（t20 前已交付）；
//   - 本文件只留共享常量/守卫与两个测试模块，并 re-export 三个子模块的项。
//
// 子模块统一 `use super::*;`（拿到本文件再导出的项：常量、守卫、`pub(crate) use` 的跨文件项）；
// 需要共享 use 表时各自显式写 `use crate::session::imports::*;`。
// t43：子模块不再无条件复制那行 glob —— 没有实际使用时 clippy 会报 `unused_imports`
// （`-D warnings` 下即失败），所以按需引入。
//
// t52 阶段 2（纯移动，零语义变更）：两个测试模块搬到 `transfer/tests/` 子目录（`mod tests`），
// 本文件只留共享常量 / RAII 守卫与子模块再导出。

use super::imports::*;

pub(crate) use super::actor::SessionActor;

#[cfg(test)]
pub(crate) use super::actor::{TerminatedGuard, HEARTBEAT_TIMEOUT};

#[cfg(test)]
pub(crate) use super::handshake::{
	ensure_auth_ok_after_opaque, ensure_handshake_step, finish_client_auth_ok,
	pre_auth_deadline_decision, resolve_handshake_timeout, tofu_check_and_pin,
	validate_hello_ack_device, PeerIdentity, PreAuthDeadline, DEFAULT_HANDSHAKE_TIMEOUT,
};

pub(crate) use super::meta::hard_cap_bytes;

#[cfg(test)]
pub(crate) use super::meta::{item_delete_owner_allowed, kind_from_mime};

pub(crate) mod effects;
pub(crate) mod plan;
pub(crate) mod recv;
pub(crate) mod registry;
pub(crate) mod send;
pub(crate) mod state;

pub(crate) use plan::*;
pub(crate) use recv::*;
pub(crate) use registry::TransferRegistry;
pub(crate) use send::*;
pub(crate) use state::{TransferOutcome, TransferState};

/// 上传任务每次读文件 / 每帧写数据流的分块大小（256 KiB）。
///
/// 旧值是 64 KiB；纯 QUIC 基线显示 64 KiB → 1 MiB 只提升 4-12%，但应用层还有
/// 每帧的编码/拷贝与 `FramedWrite` 调度开销，256 KiB 在接收端预算
/// （见 [`MAX_INFLIGHT_BYTES_PER_RECEIVER`] / [`MAX_PENDING_BYTES_PER_RECEIVER`]）
/// 之内能减少一半以上的分块而无需改动协议。
pub(crate) const UPLOAD_CHUNK_BYTES: usize = 256 * 1024;

/// 临时文件守护者 (RAII)，任务结束/Panic时自动删除残留文件
pub(crate) struct TempFileGuard {
	pub(crate) path: PathBuf,
	pub(crate) committed: bool,
}

impl Drop for TempFileGuard {
	fn drop(&mut self) {
		if !self.committed {
			let p = self.path.clone();
			// Drop 是同步的，利用 std::fs 删除，或者 spawn 一个异步删除
			// 为了安全起见，这里仅打印日志或尝试删除
			let _ = std::fs::remove_file(p);
		}
	}
}

/// 任务 abort 守护 (RAII)：run_actor 从任何路径退出（含早期 `?` / panic）时，
/// 都必须终止数据流 accept loop，否则它持有的 `Connection` clone 会让连接
/// 一直存活到对端超时，形成僵尸会话。
pub(crate) struct TaskAbortGuard(tokio::task::AbortHandle);

impl TaskAbortGuard {
	/// 包住一条 payload accept loop 的 abort 句柄，`Drop` 时自动中止该任务。
	///
	/// 用构造函数而不是公开元组字段（t18 收口，§4.4.10）：`TaskAbortGuard` 只在
	/// `actor.rs` 的主循环里构造一次，字段没必要对兄弟模块可见 —— 拆分前它和
	/// `run_actor` 同处一文件，`TaskAbortGuard(..)` 的元组构造从来不是公开面。
	pub(crate) fn new(handle: tokio::task::AbortHandle) -> Self {
		Self(handle)
	}
}

impl Drop for TaskAbortGuard {
	fn drop(&mut self) {
		self.0.abort();
	}
}

#[cfg(test)]
mod tests;
