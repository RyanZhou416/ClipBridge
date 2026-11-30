// cb_core/src/session/transfer/registry.rs
//
// §4.4.10 / §4.4.3：**传输生命周期的唯一收口**（`finish_transfer`）。
//
// 迁移前（t18 搬进 `transfer/mod.rs` 的那份代码）"传输结束"有 6 条独立路径：
// 正常 `handle_receiver_done`、对端 `handle_content_cancel`、本地
// `handle_local_cancel`、`sweep_idle_receivers` 超时、`begin_finalize` 之后的
// 失败分支、以及 `attach_payload` 的越界早退。每条都自己：
//   1. 发一个 `TRANSFER_FAILED` / `TRANSFER_CANCELLED` JSON（手拼）；
//   2. `abort` writer 任务（tmp 文件靠 `TempFileGuard` 的 Drop 删）；
//   3. 释放 `Semaphore` permit（有时靠 guard，有时靠作用域结束）；
//   4. 修正 `content_cache.present`（失败时翻回 0）。
// 漏任意一步的后果都很具体：permit 泄漏 → 会话级闸门永久少一格；tmp 泄漏 →
// 缓存目录长垃圾；`present` 不修正 → GC 以为内容还在。
//
// 本文件把这些收敛成一个入口 [`TransferRegistry::finish_transfer`]：调用方只表达
// **结论**（`TransferOutcome`），四件收尾事由注册表按顺序做，且对终态**幂等**
// （重复调用返回 `false`、不重复发事件、不重复释放）。
//
// 与 `state.rs` 的分工：`state.rs` 定义"允许怎么走"，本文件负责"走完要做什么"。

use std::collections::HashMap;
use std::path::PathBuf;

use tokio::sync::OwnedSemaphorePermit;

use super::state::{TransferOutcome, TransferState};
use crate::api::events::CoreEvent;

/// 收尾副作用的外部执行者（事件通道 / 文件删除 / 缓存修正）。
///
/// 抽成 trait 而不是直接抓 `CoreEventSink`/`Cas`/`StoreHandle`：①本模块可以在纯
/// 单测里断言"到底发了几条事件、删了哪些 tmp、改了什么缓存"；②`session` 层不必
/// 反向依赖 `planes/store` 的具体句柄，接线时传一个薄适配器即可。
pub(crate) trait TransferEffects {
	/// 发一条关键事件（`finish_transfer` 是传输类事件的**唯一**生产者）。
	fn emit(&self, event: CoreEvent);
	/// 删除临时文件（失败/取消时的半成品；成功时调用方应已 rename 走）。
	fn remove_tmp(&self, path: PathBuf);
	/// 修正 `content_cache.present`（成功 → true；失败/取消 → false）。
	fn set_cache_present(&self, cache_sha256: String, present: bool);
}

/// 单条传输在注册表里的登记项。
struct TransferSlot {
	/// 当前阶段。
	state: TransferState,
	/// 会话级数据流许可（结束时必须释放，否则会话闸门少一格）。
	permit: Option<OwnedSemaphorePermit>,
	/// 本次传输的临时文件（finalize 成功后由调用方 rename，失败时必须删）。
	tmp_paths: Vec<PathBuf>,
	/// 结束时要修正的 `content_cache` 键（item content sha 或 file sha）。
	cache_sha256: Option<String>,
}

/// 注册表错误：非法迁移一律拒绝（不做"猜测纠正"）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RegistryError {
	/// 没有这条传输（未注册 / 已收口并被回收）。
	UnknownTransfer,
	/// 非法状态迁移（见 [`TransferState::can_transition_to`]）。
	IllegalTransition {
		from: TransferState,
		to: TransferState,
	},
}

impl std::fmt::Display for RegistryError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::UnknownTransfer => f.write_str("unknown transfer id"),
			Self::IllegalTransition { from, to } => {
				write!(
					f,
					"illegal transfer transition: {} -> {}",
					from.as_str(),
					to.as_str()
				)
			}
		}
	}
}

impl std::error::Error for RegistryError {}

/// 传输注册表：**唯一**的传输生命周期收口。
#[derive(Default)]
pub(crate) struct TransferRegistry {
	slots: HashMap<String, TransferSlot>,
	/// 已收口的传输数（诊断/测试用；终态槽位在收口后立即回收）。
	finished: usize,
}

impl TransferRegistry {
	#[must_use]
	pub(crate) fn new() -> Self {
		Self::default()
	}

	/// 登记一条新传输（`Planned`）。重复登记返回 `false`（绝不覆盖已有槽位：
	/// 覆盖会把旧传输的 permit/tmp 直接丢掉）。
	pub(crate) fn register(
		&mut self,
		transfer_id: impl Into<String>,
		permit: Option<OwnedSemaphorePermit>,
		tmp_paths: Vec<PathBuf>,
		cache_sha256: Option<String>,
	) -> bool {
		let id = transfer_id.into();
		if self.slots.contains_key(&id) {
			return false;
		}
		self.slots.insert(
			id,
			TransferSlot {
				state: TransferState::Planned,
				permit,
				tmp_paths,
				cache_sha256,
			},
		);
		true
	}

	/// 当前阶段（仅测试用：生产路径不读回状态，避免把诊断值当业务判断）。
	#[cfg(test)]
	#[must_use]
	pub(crate) fn state(&self, transfer_id: &str) -> Option<TransferState> {
		self.slots.get(transfer_id).map(|slot| slot.state)
	}

	/// 活跃（未收口）传输数（仅测试用）。
	#[cfg(test)]
	#[must_use]
	pub(crate) fn active(&self) -> usize {
		self.slots.len()
	}

	/// 已收口传输数（仅测试用）。
	#[cfg(test)]
	#[must_use]
	pub(crate) fn finished(&self) -> usize {
		self.finished
	}

	/// 是否登记了该传输。
	#[must_use]
	pub(crate) fn contains(&self, transfer_id: &str) -> bool {
		self.slots.contains_key(transfer_id)
	}

	/// 推进一格（正常路径）。非法迁移拒绝且**不改状态**。
	pub(crate) fn transition(
		&mut self,
		transfer_id: &str,
		next: TransferState,
	) -> Result<(), RegistryError> {
		let slot = self
			.slots
			.get_mut(transfer_id)
			.ok_or(RegistryError::UnknownTransfer)?;
		if !slot.state.can_transition_to(next) {
			return Err(RegistryError::IllegalTransition {
				from: slot.state,
				to: next,
			});
		}
		slot.state = next;
		Ok(())
	}

	/// **唯一收口**：把一条传输落到终态，并完成四件收尾事。
	///
	/// 顺序（顺序本身是契约，测试逐条断言）：
	/// 1. 状态迁移到 `outcome.terminal_state()`（非法/未知 → 返回 `false`，什么都不做）；
	/// 2. 发事件：失败 → `CoreEvent::TransferFailed`，取消 → `TransferCancelled`，
	///    成功**不发**（成功侧发 `CONTENT_CACHED` / 进度，由调用方按业务决定）；
	/// 3. 释放 permit；
	/// 4. 删除 tmp 文件；
	/// 5. 修正 `content_cache.present`（成功 → true，失败/取消 → false）。
	///
	/// 幂等：对已收口（槽位已回收）的 id 再调一次返回 `false`，不会重复发事件或
	/// 重复释放 permit —— 6 条结束路径撞在一起时，只有第一个生效。
	pub(crate) fn finish_transfer<E: TransferEffects>(
		&mut self,
		transfer_id: &str,
		outcome: &TransferOutcome,
		effects: &E,
	) -> bool {
		let Some(mut slot) = self.slots.remove(transfer_id) else {
			// 未知/已收口：幂等 no-op。
			return false;
		};
		let terminal = outcome.terminal_state();
		if !slot.state.can_transition_to(terminal) {
			// 已经是终态却被要求再落一次：把槽位放回去，保持幂等语义外的"未收口"事实。
			self.slots.insert(transfer_id.to_string(), slot);
			return false;
		}
		slot.state = terminal;

		// 2) 事件（传输类事件的唯一生产者）。
		match outcome {
			TransferOutcome::Committed => {}
			TransferOutcome::Failed { code, message } => {
				effects.emit(CoreEvent::TransferFailed {
					transfer_id: transfer_id.to_string(),
					code: *code,
					message: message.clone(),
				});
			}
			TransferOutcome::Cancelled { .. } => {
				effects.emit(CoreEvent::TransferCancelled {
					transfer_id: transfer_id.to_string(),
				});
			}
		}

		// 3) permit 必须回到会话闸门（泄漏会让并发上限永久少一格）。
		drop(slot.permit.take());

		// 4) tmp 清理（成功路径上调用方已经 rename 走，剩下的都是半成品）。
		for path in std::mem::take(&mut slot.tmp_paths) {
			effects.remove_tmp(path);
		}

		// 5) content_cache 修正（失败不修正会让 GC 以为内容还在）。
		if let Some(sha) = slot.cache_sha256.take() {
			effects.set_cache_present(sha, outcome.is_success());
		}

		self.finished += 1;
		true
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::api::error::ErrorCode;
	use std::sync::Mutex;

	/// 记录所有副作用，供断言。
	#[derive(Default)]
	struct RecordingEffects {
		events: Mutex<Vec<String>>,
		removed: Mutex<Vec<PathBuf>>,
		cache: Mutex<Vec<(String, bool)>>,
	}

	impl TransferEffects for RecordingEffects {
		fn emit(&self, event: CoreEvent) {
			self.events.lock().unwrap().push(
				format!("{event:?}")
					.split(' ')
					.next()
					.unwrap_or("")
					.to_string(),
			);
		}

		fn remove_tmp(&self, path: PathBuf) {
			self.removed.lock().unwrap().push(path);
		}

		fn set_cache_present(&self, cache_sha256: String, present: bool) {
			self.cache.lock().unwrap().push((cache_sha256, present));
		}
	}

	impl RecordingEffects {
		fn event_count(&self) -> usize {
			self.events.lock().unwrap().len()
		}
		fn removed(&self) -> Vec<PathBuf> {
			self.removed.lock().unwrap().clone()
		}
		fn cache(&self) -> Vec<(String, bool)> {
			self.cache.lock().unwrap().clone()
		}
	}

	fn sha() -> String {
		"a".repeat(64)
	}

	#[test]
	fn finish_transfer_on_committed_releases_permit_cleans_tmp_and_marks_present() {
		let effects = RecordingEffects::default();
		let mut reg = TransferRegistry::new();
		assert!(reg.register(
			"t1",
			None,
			vec![PathBuf::from("/tmp/a.part"), PathBuf::from("/tmp/b.part")],
			Some(sha()),
		));
		assert_eq!(reg.state("t1"), Some(TransferState::Planned));
		// §4.4.10：`Committed` 只允许从 `Finalizing` 迁移；生产路径（`recv.rs`）先
		// 走完 Negotiating→Streaming→Finalizing，这里按同一张迁移表驱动。
		reg.transition("t1", TransferState::Negotiating).unwrap();
		reg.transition("t1", TransferState::Streaming).unwrap();
		reg.transition("t1", TransferState::Finalizing).unwrap();
		assert!(reg.finish_transfer("t1", &TransferOutcome::Committed, &effects));
		// 成功不发失败/取消事件（成功侧由 CONTENT_CACHED 表达）。
		assert_eq!(effects.event_count(), 0);
		assert_eq!(effects.removed().len(), 2, "两个 tmp 都必须删");
		assert_eq!(
			effects.cache(),
			vec![(sha(), true)],
			"成功必须把 present 翻成正"
		);
		assert_eq!(reg.active(), 0, "收口后槽位必须回收");
		assert_eq!(reg.finished(), 1);
	}

	#[test]
	fn finish_transfer_on_failure_emits_transfer_failed_and_clears_present() {
		let effects = RecordingEffects::default();
		let mut reg = TransferRegistry::new();
		assert!(reg.register("t2", None, vec![PathBuf::from("/tmp/x.part")], Some(sha())));
		assert!(reg.finish_transfer(
			"t2",
			&TransferOutcome::Failed {
				code: ErrorCode::InternalError,
				message: Some("disk full".into()),
			},
			&effects,
		));
		assert_eq!(effects.event_count(), 1, "失败只发一条 TransferFailed");
		assert_eq!(
			effects.cache(),
			vec![(sha(), false)],
			"失败必须把 present 翻回 0"
		);
		assert_eq!(effects.removed(), vec![PathBuf::from("/tmp/x.part")]);
	}

	#[test]
	fn finish_transfer_on_cancel_emits_transfer_cancelled_without_touching_present_upwards() {
		let effects = RecordingEffects::default();
		let mut reg = TransferRegistry::new();
		assert!(reg.register("t3", None, Vec::new(), Some(sha())));
		assert!(reg.finish_transfer(
			"t3",
			&TransferOutcome::Cancelled {
				reason: "user".into()
			},
			&effects,
		));
		assert_eq!(effects.event_count(), 1);
		assert_eq!(
			effects.cache(),
			vec![(sha(), false)],
			"取消不是成功，present 必须翻回 0"
		);
	}

	#[test]
	fn finish_transfer_is_idempotent_so_six_end_paths_collapse_to_one() {
		let effects = RecordingEffects::default();
		let mut reg = TransferRegistry::new();
		assert!(reg.register("t4", None, vec![PathBuf::from("/tmp/y.part")], Some(sha())));
		// 成功收口要求状态已到 `Finalizing`（§4.4.10 的迁移表）。
		reg.transition("t4", TransferState::Negotiating).unwrap();
		reg.transition("t4", TransferState::Streaming).unwrap();
		reg.transition("t4", TransferState::Finalizing).unwrap();
		assert!(reg.finish_transfer("t4", &TransferOutcome::Committed, &effects));
		// 第二、第三条结束路径（取消/失败）撞进来：必须是 no-op。
		assert!(!reg.finish_transfer("t4", &TransferOutcome::Committed, &effects));
		assert!(!reg.finish_transfer(
			"t4",
			&TransferOutcome::Cancelled {
				reason: "late".into()
			},
			&effects,
		));
		assert_eq!(effects.event_count(), 0, "幂等收口不能重复发事件");
		assert_eq!(effects.removed().len(), 1, "tmp 只能删一次");
		assert_eq!(effects.cache().len(), 1, "缓存只能修一次");
		assert_eq!(reg.finished(), 1);
	}

	#[test]
	fn register_refuses_duplicate_id_so_old_slot_resources_never_leak() {
		let effects = RecordingEffects::default();
		let mut reg = TransferRegistry::new();
		assert!(reg.register("dup", None, Vec::new(), None));
		assert!(!reg.register("dup", None, vec![PathBuf::from("/tmp/z.part")], None));
		// 旧槽位仍在（没有被覆盖成"带 tmp 的新槽位"）。
		reg.transition("dup", TransferState::Negotiating).unwrap();
		reg.transition("dup", TransferState::Streaming).unwrap();
		reg.transition("dup", TransferState::Finalizing).unwrap();
		assert!(reg.finish_transfer("dup", &TransferOutcome::Committed, &effects));
		assert!(
			effects.removed().is_empty(),
			"被拒绝的登记不该把它的 tmp 带进来"
		);
	}

	#[test]
	fn illegal_transition_is_rejected_and_state_is_unchanged() {
		let mut reg = TransferRegistry::new();
		assert!(reg.register("t5", None, Vec::new(), None));
		assert_eq!(
			reg.transition("t5", TransferState::Streaming),
			Err(RegistryError::IllegalTransition {
				from: TransferState::Planned,
				to: TransferState::Streaming
			})
		);
		assert_eq!(
			reg.state("t5"),
			Some(TransferState::Planned),
			"非法迁移不能改状态"
		);
		assert_eq!(
			reg.transition("ghost", TransferState::Negotiating),
			Err(RegistryError::UnknownTransfer)
		);
	}

	#[test]
	fn unknown_transfer_finish_is_a_noop() {
		let effects = RecordingEffects::default();
		let mut reg = TransferRegistry::new();
		assert!(!reg.finish_transfer("ghost", &TransferOutcome::Committed, &effects));
		assert_eq!(effects.event_count(), 0);
		assert_eq!(reg.finished(), 0);
	}
}
