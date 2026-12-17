//! 定向文件传输任务持久化状态机与安全落点提交（ADR-011、核心文档 §4.4.8–§4.4.9）。

pub mod commit;
pub mod query;
pub mod store;

use crate::api::transfers::types::{TaskErrorCode, TransferTask};
use crate::net::protocol::error_code;
use crate::net::protocol::wire_task::TaskFileOffer;
use crate::policy::types::TransferPolicy;
use crate::runtime::budget::TRANSFER_MAX_FILES_HARD;
use crate::util::hash::hex_to_fixed;
use crate::util::path::validate_rel_name;

pub use self::commit::{
	commit_staged_file, hash_file_streaming, prepare_outgoing_sources, resolve_commit_destination,
};
pub use self::store::{
	tx_apply_system_sleep, tx_apply_system_wake, tx_apply_task_reply, tx_control_task,
	tx_create_outgoing_task, tx_fail_task, tx_get_authorized_outgoing_file, tx_get_task,
	tx_get_task_files, tx_list_active_tasks_for_peer, tx_list_tasks_page, tx_mark_file_committed,
	tx_receive_task_offer, tx_reconcile_on_startup, tx_record_file_hashed, tx_update_task_state,
};

/// `transfer_task_files` 单文件持久化记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFileRow {
	pub task_id: String,
	pub file_index: u32,
	pub rel_name: String,
	pub size_bytes: u64,
	pub blake3_hex: Option<String>,
	pub state: String,
	pub bytes_done: u64,
	pub attempts: u32,
	pub last_error_code: Option<TaskErrorCode>,
	pub local_path: Option<String>,
	pub source_mtime_ms: Option<i64>,
	pub committed_path: Option<String>,
	pub verified_groups: Option<Vec<u8>>,
}

/// 发送端本地源文件预处理结果（仅元数据，零拷贝）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedOutgoingFile {
	pub file_index: u32,
	pub rel_name: String,
	pub size_bytes: u64,
	pub local_path: String,
	pub source_mtime_ms: i64,
}

/// 接收端处理 `TaskOffer` 的准入结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IncomingOfferDecision {
	Accepted {
		task: TransferTask,
		auto_accepted: bool,
	},
	DuplicateActive {
		task: TransferTask,
	},
	Rejected {
		code: u32,
		message: String,
	},
}

pub(super) fn validate_incoming_offer(
	task_id: &str,
	files: &[TaskFileOffer],
	total_bytes: u64,
	policy: &TransferPolicy,
) -> Option<IncomingOfferDecision> {
	let rej = |code, msg: &str| {
		Some(IncomingOfferDecision::Rejected {
			code,
			message: msg.to_owned(),
		})
	};
	if task_id.len() != 36 || task_id.chars().any(char::is_control) {
		return rej(error_code::INVALID_ARGUMENT, "invalid task_id");
	}
	if files.is_empty() {
		return rej(error_code::INVALID_ARGUMENT, "offer files empty");
	}
	if files.len() > policy.max_task_files as usize || files.len() > TRANSFER_MAX_FILES_HARD {
		return rej(error_code::TASK_LIMIT_EXCEEDED, "too many files in task");
	}
	let mut sum = 0u64;
	for (idx, f) in files.iter().enumerate() {
		if f.index != idx as u32 || hex_to_fixed::<32>(&f.blake3_hex).is_err() {
			return rej(
				error_code::INVALID_ARGUMENT,
				"invalid file index or blake3_hex",
			);
		}
		if f.rel_name.len() > 255
			|| f.rel_name.contains(['/', '\\'])
			|| validate_rel_name(&f.rel_name).is_err()
		{
			return rej(error_code::INVALID_REL_NAME, "invalid rel_name");
		}
		if f.size_bytes > policy.max_task_file_bytes {
			return rej(
				error_code::TASK_TOO_LARGE,
				"file exceeds max_task_file_bytes",
			);
		}
		let Some(next) = sum.checked_add(f.size_bytes) else {
			return rej(error_code::TASK_TOO_LARGE, "total_bytes overflow");
		};
		sum = next;
	}
	if sum != total_bytes {
		return rej(error_code::INVALID_ARGUMENT, "total_bytes mismatch");
	}
	if total_bytes > policy.max_task_bytes {
		return rej(
			error_code::TASK_TOO_LARGE,
			"total_bytes exceeds max_task_bytes",
		);
	}
	None
}

pub(super) fn map_wire_code(code: Option<u32>) -> TaskErrorCode {
	code.and_then(TaskErrorCode::from_wire_code).unwrap_or(
		match code.unwrap_or(error_code::TASK_DENIED) {
			error_code::TASK_LIMIT_EXCEEDED
			| error_code::TOO_MANY_FILES
			| error_code::PAYLOAD_TOO_LARGE => TaskErrorCode::TaskTooLarge,
			error_code::TASK_NOT_FOUND => TaskErrorCode::TaskConflict,
			error_code::CAPABILITY_REQUIRED
			| error_code::UNSUPPORTED_MESSAGE
			| error_code::NOT_IMPLEMENTED => TaskErrorCode::TaskUnsupported,
			error_code::BLOB_VERIFY_FAILED => TaskErrorCode::TaskVerifyFailed,
			error_code::BLOB_SOURCE_CHANGED => TaskErrorCode::TaskSourceChanged,
			_ => TaskErrorCode::TaskDenied,
		},
	)
}
