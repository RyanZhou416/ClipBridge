// cb_core/src/api/error.rs
//
// `ErrorCode` 的定义住在 L0 的 `crate::model::error`（这样 `policy`(L1) 不必反向
// 依赖 `api`(L3)，见 §4.3.2 禁止项 1）；本模块只 `pub use` 它，作为
// `cb_core::api::error::ErrorCode` 这条公开路径。
//
// **路径不变**：FFI / 外壳 / 平台桥继续只认这条 `ErrorCode` 路径；serde 名、
// `retryable` / `affects_session` 语义全部由 `model/error.rs` 提供（L0，零内部依赖）。
//
// H3：`InitError` 也住在本模块。它是 `Core::try_init` 的失败类型，**不新增错误码**：
// FFI 侧按 §4.7.1 把它投影成 `INTERNAL_ERROR`，`step` / `message` 只进
// `error.message`（见 `crates/cb_core_ffi/src/exports.rs::cb_init`）。

pub use crate::model::error::ErrorCode;

/// Core 初始化失败的**指名道姓**错误：哪一步失败 + 底层原因。
///
/// 只由 [`crate::api::Core::try_init`] 产生。稳定契约（测试/FFI/外壳均可依赖）：
/// - [`Self::step`] 是**稳定步骤名**（`"logs.open"` / `"store.open"` /
///   `"cas.init"` / `"runtime.build"`），不含路径等易变内容；
/// - [`Self::rollback`] 是失败时**已执行**的回滚动作名（逆序），便于确认
///   「log executor / store host / CAS worker / core runtime」是否都被收敛；
/// - `Display` 把两者拼成一行，FFI 的 `INTERNAL_ERROR.message` 直接用它。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitError {
	step: &'static str,
	message: String,
	rollback: Vec<String>,
}

impl InitError {
	/// 某一步失败（尚未跑回滚；由 `InitRollback` 在收敛后补上回滚摘要）。
	pub(crate) fn new(step: &'static str, message: impl Into<String>) -> Self {
		Self {
			step,
			message: message.into(),
			rollback: Vec::new(),
		}
	}

	/// 失败发生在哪一步（稳定标识，可直接断言）。
	#[must_use]
	pub fn step(&self) -> &'static str {
		self.step
	}

	/// 底层原因（一条可读消息，可能含操作系统/SQLite 的原始错误）。
	#[must_use]
	pub fn message(&self) -> &str {
		&self.message
	}

	/// 失败时已执行的回滚动作（**逆序**：后建立的执行体在前）。
	///
	/// 每项形如 `"init-rollback.store-host"`；失败/超时的动作带
	/// `"=FAILED"` / `"=TIMEOUT"` 后缀（回滚本身不 panic）。
	#[must_use]
	pub fn rollback(&self) -> &[String] {
		&self.rollback
	}

	/// 记录已执行的回滚动作（由 `InitRollback` 在逆序执行后调用）。
	pub(crate) fn set_rollback(&mut self, rollback: Vec<String>) {
		self.rollback = rollback;
	}
}

impl std::fmt::Display for InitError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(
			f,
			"core init failed at step `{}`: {}",
			self.step, self.message
		)?;
		if !self.rollback.is_empty() {
			write!(f, "; rollback: {}", self.rollback.join(", "))?;
		}
		Ok(())
	}
}

impl std::error::Error for InitError {}

/// `restore_backup`（F3：pre-init 覆盖式灾难恢复）的**稳定拒绝原因**。
///
/// 为什么不是新增 `ErrorCode` 变体：§4.7.1 是 C ABI 的稳定码表，恢复的失败原因
/// 完全落在既有两类里，FFI 侧只需按 §4.8.6 A 投影：
/// - [`Self::Incomplete`] → `INVALID_MESSAGE`（备份缺文件 / `user_version` 不受支持 /
///   目标已有数据但没有显式 `overwrite`，这三件都是**调用方参数或输入**的问题）；
/// - [`Self::Busy`] → `CORE_BUSY`（目标 `data_dir` 正被运行的 Core 占用，§4.7.2 可重试）。
///
/// 语义约定：**这条错误的出现不改变目标目录的任何字节**（探测与校验都在动盘之前），
/// 除了 [`Self::Busy`] 探测本身可能留下一个会被 SQLite 立刻回收的 `-wal`/`-shm`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreReject {
	/// 备份不完整/版本不受支持，或目标目录已有数据但未显式声明 `overwrite`。
	Incomplete(String),
	/// 目标 `data_dir` 正被占用（Core 仍在运行）。
	Busy(String),
}

impl RestoreReject {
	/// 备份/参数层面拒绝（→ `INVALID_MESSAGE`）。
	pub(crate) fn incomplete(message: impl Into<String>) -> Self {
		Self::Incomplete(message.into())
	}

	/// 目标被占用（→ `CORE_BUSY`）。
	pub(crate) fn busy(message: impl Into<String>) -> Self {
		Self::Busy(message.into())
	}

	/// 拒绝原因（不含错误码名，直接进 `error.message`）。
	#[must_use]
	pub fn message(&self) -> &str {
		match self {
			Self::Incomplete(message) | Self::Busy(message) => message,
		}
	}
}

impl std::fmt::Display for RestoreReject {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(self.message())
	}
}

impl std::error::Error for RestoreReject {}
