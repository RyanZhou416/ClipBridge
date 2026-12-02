//! T1：入站最终化的降级语义回归（写回失败 → 失败收口；MIME 失败 → 空串继续）。
//!
//! 历史缺陷（B3-T1）：`handle_receiver_done` 在 `mark_item_content_cached` 与 MIME
//! 查询上用 `?` 提前返回，而 `CONTENT_CACHED` 与唯一收口 `transfer_finish` 在函数
//! 末尾 —— 任意一步失败都会**跳过收口**：注册表槽位与 permit 永久泄漏、对端收不到
//! `TRANSFER_FAILED`，并且 `run_loop` 的 select 分支会把 Err 继续上抛拆掉整条会话。
//!
//! 这两条用例直接驱动纯函数 [`finalize_mark_decision`]（该语义的唯一出处），并用
//! 真实 [`TransferRegistry`] 断言失败收口的副作用确实发生。

use std::path::PathBuf;
use std::sync::Mutex;

use super::super::registry::TransferEffects;
use super::super::*;

use crate::api::events::CoreEvent;

/// 记录收口副作用（`finish_transfer` 只允许发传输类事件）。
#[derive(Default)]
struct RecordingEffects {
	events: Mutex<Vec<&'static str>>,
	removed: Mutex<Vec<PathBuf>>,
}

impl TransferEffects for RecordingEffects {
	fn emit(&self, event: CoreEvent) {
		let name = match &event {
			CoreEvent::TransferFailed { .. } => "TRANSFER_FAILED",
			CoreEvent::TransferCancelled { .. } => "TRANSFER_CANCELLED",
			other => panic!("finish_transfer 不得发非传输事件: {other:?}"),
		};
		self.events.lock().unwrap().push(name);
	}

	fn remove_tmp(&self, path: PathBuf) {
		self.removed.lock().unwrap().push(path);
	}

	fn set_cache_present(&self, _cache_sha256: String, _present: bool) {}
}

impl RecordingEffects {
	fn events(&self) -> Vec<&'static str> {
		self.events.lock().unwrap().clone()
	}

	fn removed(&self) -> Vec<PathBuf> {
		self.removed.lock().unwrap().clone()
	}
}

/// 写回成功、MIME 查询失败：只能降级为空串继续收口，绝不能把传输判死。
#[test]
fn mime_failure_degrades_to_empty_mime_instead_of_failing_the_transfer() {
	let decision = finalize_mark_decision(
		Ok(("a".repeat(64), 1)),
		Err("store reader closed".to_string()),
	);
	match decision {
		FinalizeMarkDecision::Proceed {
			marked_sha,
			marked_rows,
			mime,
			mime_warning,
		} => {
			assert_eq!(marked_sha, "a".repeat(64));
			assert_eq!(marked_rows, 1);
			assert_eq!(mime, "", "MIME 查询失败只能降级为空串");
			assert!(
				mime_warning.is_some(),
				"降级必须留下可诊断的 warning，不能静默吞掉错误"
			);
		}
		FinalizeMarkDecision::Failed { detail, .. } => {
			panic!("MIME 查询失败不得把传输判死（detail={detail}）")
		}
	}
}

/// MIME 命中时原样透传（降级逻辑不能把正常 MIME 也吃成空串）。
#[test]
fn successful_mime_lookup_is_passed_through() {
	match finalize_mark_decision(Ok(("b".repeat(64), 2)), Ok(Some("text/plain".into()))) {
		FinalizeMarkDecision::Proceed {
			mime,
			mime_warning,
			marked_rows,
			..
		} => {
			assert_eq!(mime, "text/plain");
			assert!(mime_warning.is_none());
			assert_eq!(marked_rows, 2);
		}
		other @ FinalizeMarkDecision::Failed { .. } => panic!("正常路径不该失败: {other:?}"),
	}
}

/// 写回彻底失败：必须走失败收口（终态 `Failed`、发 `TRANSFER_FAILED`、释放槽位），
/// 而不是 `?` 跳过收口。
#[test]
fn cache_mark_failure_must_finish_the_transfer_as_failed() {
	let decision = finalize_mark_decision(Err("disk I/O error".to_string()), Ok(None));
	let FinalizeMarkDecision::Failed { detail, outcome } = decision else {
		panic!("写回失败必须收口为 Failed，绝不能跳过收口");
	};
	assert!(detail.contains("disk I/O error"));
	assert_eq!(outcome.terminal_state(), TransferState::Failed);
	assert!(
		!outcome.is_success(),
		"失败收口绝不能报成功，否则壳会看到 CONTENT_CACHED"
	);

	// 用真实注册表断言唯一收口的副作用：发 TRANSFER_FAILED + 释放槽位 + 删 tmp。
	// 状态按生产路径推进到 `Finalizing`（最终化任务已 commit，只是写回失败）。
	let mut registry = TransferRegistry::new();
	assert!(registry.register(
		"t1-finalize",
		None,
		vec![PathBuf::from("/tmp/t1.part")],
		None
	));
	for next in [
		TransferState::Negotiating,
		TransferState::Streaming,
		TransferState::Finalizing,
	] {
		assert_eq!(registry.transition("t1-finalize", next), Ok(()));
	}
	let effects = RecordingEffects::default();
	assert!(registry.finish_transfer("t1-finalize", &outcome, &effects));
	assert_eq!(effects.events(), vec!["TRANSFER_FAILED"]);
	assert_eq!(effects.removed(), vec![PathBuf::from("/tmp/t1.part")]);
	assert!(
		!registry.contains("t1-finalize"),
		"收口后槽位必须回收（否则 permit/tmp 会泄漏）"
	);
}
