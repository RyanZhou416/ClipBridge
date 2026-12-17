//! Directed file transfer task scheduler (`0x20–0x23`), `cb/blob/1` puller
//! coordination and `HostSignal` supervision (ADR-011, §4.4.8–§4.4.9).

mod ctrl;
mod driver;
mod incoming;
mod signal;

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use super::session::CtrlSession;
use super::state::MeshShared;
use crate::api::error::CoreError;
use crate::api::events::CoreEvent;
use crate::api::transfers::types::{TaskErrorCode, TransferTask};
use crate::net::protocol::CAP_TASK_TRANSFER;
use crate::runtime::tasks;

pub(crate) use ctrl::handle_ctrl_message;
pub(crate) use driver::{control_transfer_task, create_transfer_task, on_peer_trusted};
pub(crate) use signal::on_host_signal;

pub(super) fn emit_task_updated(shared: &MeshShared, task: &TransferTask) {
	shared.emit_event(CoreEvent::TaskUpdated {
		task_id: task.task_id.clone(),
		endpoint_id: task.endpoint_id.clone(),
		direction: task.direction,
		state: task.state,
		reason: task.reason.clone(),
		files_total: task.files_total,
		files_done: task.files_done,
		files_failed: task.files_failed,
		bytes_total: task.bytes_total,
		bytes_done: task.bytes_done,
		retry_count: task.retry_count,
		error_code: task.last_error_code,
		current_transfer_id: task.current_transfer_id.clone(),
	});
}

pub(super) fn active_task_session(
	shared: &MeshShared,
	endpoint_id: &str,
) -> Option<Arc<CtrlSession>> {
	let session = shared.sessions.lock().get(endpoint_id).cloned()?;
	let ok = session.is_trusted()
		&& !session.closed.is_cancelled()
		&& (session.capabilities & CAP_TASK_TRANSFER != 0);
	ok.then_some(session)
}

pub(super) fn task_staging_path(
	shared: &MeshShared,
	task_id: &str,
	file_index: u32,
) -> Result<PathBuf, CoreError> {
	let probe = shared.blobs.staging_temp_path("task");
	let staging_dir = probe.parent().ok_or_else(|| CoreError::Internal {
		reason: "staging directory unavailable".to_owned(),
	})?;
	Ok(staging_dir
		.join("tasks")
		.join(format!("{task_id}-{file_index}.part")))
}

pub(super) fn cancel_incoming_task(shared: &MeshShared, task_id: &str) {
	if let Some(token) = shared.active_incoming_tasks.lock().get(task_id) {
		token.cancel();
	}
}

pub(super) fn cancel_all_incoming_tasks(shared: &MeshShared) {
	for token in shared.active_incoming_tasks.lock().values() {
		token.cancel();
	}
}

pub(super) fn spawn_cleanup_task_staging(shared: &Arc<MeshShared>, task_id: String) {
	let probe = shared.blobs.staging_temp_path("task");
	let Some(tasks_dir) = probe.parent().map(|dir| dir.join("tasks")) else {
		return;
	};
	let prefix = format!("{task_id}-");
	drop(shared.tasks.spawn(async move {
		let _ = tasks::run_blocking(move || {
			if let Ok(entries) = std::fs::read_dir(&tasks_dir) {
				for entry in entries.flatten() {
					let name = entry.file_name();
					if name.to_str().is_some_and(|text| text.starts_with(&prefix)) {
						let _ = std::fs::remove_file(entry.path());
					}
				}
			}
			Ok(())
		})
		.await;
	}));
}

pub(super) fn map_commit_error(error: &CoreError) -> TaskErrorCode {
	match error {
		CoreError::TaskConflict { .. } => TaskErrorCode::TaskConflict,
		CoreError::Io { .. } => TaskErrorCode::TaskNoSpace,
		_ => TaskErrorCode::TaskDenied,
	}
}

pub(super) fn is_sleeping(shared: &MeshShared) -> bool {
	shared.sleeping.load(Ordering::Acquire)
}
