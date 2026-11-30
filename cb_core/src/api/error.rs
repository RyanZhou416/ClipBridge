// cb_core/src/api/error.rs
//
// 兼容壳（t31）：`ErrorCode` 已下沉到 L0 的 `crate::model::error`，以消除
// `policy`(L1) → `api`(L3) 的反向依赖（§4.3.2 禁止项 1）。
//
// **路径不变**：`cb_core::api::error::ErrorCode` 仍然是外部（FFI / 外壳 / 平台桥）
// 唯一使用的错误码路径；定义、serde 名、`retryable` / `affects_session` 语义全部
// 原样保留在 `model/error.rs`（L0，零内部依赖）。
//
// H3：`InitError` 也住在本模块。它是 `Core::try_init` 的失败类型，**不新增错误码**：
// FFI 侧按 §4.7.1 把它投影成 `INTERNAL_ERROR`，`step` / `message` 只进
// `error.message`（见 `crates/cb_core_ffi/src/exports.rs::cb_init`）。

pub use crate::model::error::ErrorCode;

/// Core 初始化失败的**指名道姓**错误：哪一步失败 + 底层原因。
///
/// 只由 [`crate::api::Core::try_init`] 产生；[`crate::api::Core::init`] 是它的
/// panic 兼容壳。稳定契约（测试/FFI/外壳均可依赖）：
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
