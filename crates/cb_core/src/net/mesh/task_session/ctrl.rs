//! Control-plane handlers for directed transfer messages `0x20–0x23`
//! (`TaskOffer`, `TaskReply`, `TaskFileDone`, `TaskControl`).

use std::sync::atomic::Ordering;
use std::sync::Arc;

use super::incoming::spawn_incoming_driver;
use super::{cancel_incoming_task, emit_task_updated, spawn_cleanup_task_staging};
use crate::api::error::CoreError;
use crate::api::transfers::types::{
	TransferControlAction, TransferDirection, TransferTask, TransferTaskState,
};
use crate::domain::transfers::{
	tx_apply_task_reply, tx_control_task, tx_get_task, tx_get_task_files, tx_mark_file_committed,
	tx_receive_task_offer, IncomingOfferDecision, TaskFileRow,
};
use crate::net::mesh::session::CtrlSession;
use crate::net::mesh::state::MeshShared;
use crate::net::protocol::error_code;
use crate::net::protocol::wire::{CtrlMessage, TaskControlCode, TaskFileOffer};
use crate::runtime::tasks;
use crate::util::time::now_ms;

pub(super) async fn send_offer_on_session(
	session: &CtrlSession,
	task: &TransferTask,
	files: &[TaskFileRow],
) {
	if !session.share_to.load(Ordering::Acquire) || files.is_empty() {
		return;
	}
	let mut offers = Vec::with_capacity(files.len());
	for file in files {
		let Some(blake3_hex) = file.blake3_hex.clone() else {
			return;
		};
		offers.push(TaskFileOffer {
			index: file.file_index,
			rel_name: file.rel_name.clone(),
			size_bytes: file.size_bytes,
			blake3_hex,
		});
	}
	let _ = session
		.send_message(CtrlMessage::TaskOffer {
			task_id: task.task_id.clone(),
			files: offers,
			total_bytes: task.bytes_total,
			created_ts_ms: task.created_ts_ms,
		})
		.await;
}

pub(crate) async fn handle_ctrl_message(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	message_id: u64,
	msg: CtrlMessage,
) {
	match msg {
		CtrlMessage::TaskOffer {
			task_id,
			files,
			total_bytes,
			created_ts_ms,
		} => {
			handle_task_offer(
				shared,
				session,
				message_id,
				task_id,
				files,
				total_bytes,
				created_ts_ms,
			)
			.await;
		}
		CtrlMessage::TaskReply {
			task_id,
			accepted,
			code,
			message,
		} => handle_task_reply(shared, session, task_id, accepted, code, message).await,
		CtrlMessage::TaskFileDone {
			task_id,
			file_index,
			blake3_hex,
		} => {
			handle_task_file_done(shared, session, message_id, task_id, file_index, blake3_hex)
				.await;
		}
		CtrlMessage::TaskControl {
			task_id,
			action,
			reason,
		} => handle_task_control(shared, session, message_id, task_id, action, reason).await,
		_ => {}
	}
}

async fn handle_task_offer(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	message_id: u64,
	task_id: String,
	files: Vec<TaskFileOffer>,
	total_bytes: u64,
	created_ts_ms: i64,
) {
	if !session.accept_from.load(Ordering::Acquire) {
		send_reply(
			session,
			message_id,
			task_id,
			false,
			Some(error_code::TASK_DENIED),
			Some("accept_from disabled".to_owned()),
		)
		.await;
		return;
	}
	let policy = shared.callbacks.current_policy().transfer;
	let shared_c = Arc::clone(shared);
	let eid = session.endpoint_id.clone();
	let tid = task_id.clone();
	let decision = tasks::run_blocking(move || {
		shared_c.state_db.run_write_tx(move |tx| {
			tx_receive_task_offer(
				tx,
				&eid,
				&tid,
				&files,
				total_bytes,
				created_ts_ms,
				&policy,
				now_ms(),
			)
		})
	})
	.await;
	match decision {
		Ok(IncomingOfferDecision::Rejected { code, message }) => {
			send_reply(
				session,
				message_id,
				task_id,
				false,
				Some(code),
				Some(message),
			)
			.await;
		}
		Ok(IncomingOfferDecision::DuplicateActive { task }) => {
			if task.reason.as_deref() == Some("awaiting_accept") {
				emit_task_updated(shared, &task);
			} else if task.state == TransferTaskState::Paused {
				let _ = session
					.send_message(CtrlMessage::TaskControl {
						task_id: task.task_id,
						action: TaskControlCode::Pause,
						reason: task.reason,
					})
					.await;
			} else {
				send_reply(session, message_id, task.task_id.clone(), true, None, None).await;
				spawn_incoming_driver(shared, task.task_id);
			}
		}
		Ok(IncomingOfferDecision::Accepted {
			task,
			auto_accepted,
		}) => {
			emit_task_updated(shared, &task);
			if auto_accepted {
				send_reply(session, message_id, task.task_id.clone(), true, None, None).await;
				spawn_incoming_driver(shared, task.task_id);
			}
		}
		Err(_) => {
			send_reply(
				session,
				message_id,
				task_id,
				false,
				Some(error_code::INTERNAL),
				Some("failed to persist task offer".to_owned()),
			)
			.await;
		}
	}
}

async fn handle_task_reply(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	task_id: String,
	accepted: bool,
	code: Option<u32>,
	message: Option<String>,
) {
	let shared_c = Arc::clone(shared);
	let eid = session.endpoint_id.clone();
	let updated = tasks::run_blocking(move || {
		shared_c.state_db.run_write_tx(move |tx| {
			let Some(existing) = tx_get_task(tx, &task_id)? else {
				return Ok(None);
			};
			if existing.endpoint_id != eid || existing.direction != TransferDirection::Outgoing {
				return Ok(None);
			}
			tx_apply_task_reply(tx, &task_id, accepted, code, message.as_deref(), now_ms())
		})
	})
	.await;
	if let Ok(Some(task)) = updated {
		emit_task_updated(shared, &task);
	}
}

async fn handle_task_file_done(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	message_id: u64,
	task_id: String,
	file_index: u32,
	blake3_hex: String,
) {
	enum DoneOutcome {
		Updated(TransferTask),
		Noop,
		NotFound,
		HashMismatch,
	}
	let shared_c = Arc::clone(shared);
	let eid = session.endpoint_id.clone();
	let outcome = tasks::run_blocking(move || {
		shared_c.state_db.run_write_tx(move |tx| {
			let Some(task) = tx_get_task(tx, &task_id)? else {
				return Ok(DoneOutcome::NotFound);
			};
			if task.direction != TransferDirection::Outgoing || task.endpoint_id != eid {
				return Ok(DoneOutcome::NotFound);
			}
			let files = tx_get_task_files(tx, &task_id)?;
			let Some(file) = files.into_iter().find(|f| f.file_index == file_index) else {
				return Ok(DoneOutcome::NotFound);
			};
			if file.blake3_hex.as_deref() != Some(blake3_hex.as_str()) {
				return Ok(DoneOutcome::HashMismatch);
			}
			if task.state.is_terminal() || file.state == "committed" {
				return Ok(DoneOutcome::Noop);
			}
			match tx_mark_file_committed(tx, &task_id, file_index, None, now_ms())? {
				Some(updated) => Ok(DoneOutcome::Updated(updated)),
				None => Ok(DoneOutcome::NotFound),
			}
		})
	})
	.await;
	match outcome {
		Ok(DoneOutcome::Updated(task)) => emit_task_updated(shared, &task),
		Ok(DoneOutcome::NotFound) => {
			send_ctrl_error(session, message_id, error_code::TASK_NOT_FOUND, None).await;
		}
		Ok(DoneOutcome::HashMismatch) => {
			send_ctrl_error(
				session,
				message_id,
				error_code::TASK_VERIFY_FAILED,
				Some("blake3_hex mismatch"),
			)
			.await;
		}
		Ok(DoneOutcome::Noop) | Err(_) => {}
	}
}

async fn handle_task_control(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	message_id: u64,
	task_id: String,
	action: TaskControlCode,
	reason: Option<String>,
) {
	enum CtrlOutcome {
		Updated(TransferTask),
		NotFound,
		Noop,
	}
	let mapped = match action {
		TaskControlCode::Pause => TransferControlAction::Pause,
		TaskControlCode::Resume => TransferControlAction::Resume,
		TaskControlCode::Cancel => TransferControlAction::Cancel,
	};
	let shared_c = Arc::clone(shared);
	let eid = session.endpoint_id.clone();
	let outcome = tasks::run_blocking(move || {
		shared_c.state_db.run_write_tx(move |tx| {
			let Some(existing) = tx_get_task(tx, &task_id)? else {
				return Ok(CtrlOutcome::NotFound);
			};
			if existing.endpoint_id != eid {
				return Ok(CtrlOutcome::NotFound);
			}
			if existing.state.is_terminal() {
				return Ok(CtrlOutcome::Noop);
			}
			match tx_control_task(tx, &task_id, mapped, reason.as_deref(), now_ms()) {
				Ok(updated) => Ok(CtrlOutcome::Updated(updated)),
				Err(CoreError::TaskStateConflict { .. }) => Ok(CtrlOutcome::Noop),
				Err(err) => Err(err),
			}
		})
	})
	.await;
	match outcome {
		Ok(CtrlOutcome::NotFound) => {
			send_ctrl_error(session, message_id, error_code::TASK_NOT_FOUND, None).await;
		}
		Ok(CtrlOutcome::Updated(task)) => {
			if matches!(action, TaskControlCode::Pause | TaskControlCode::Cancel) {
				cancel_incoming_task(shared, &task.task_id);
			}
			if action == TaskControlCode::Cancel && task.direction == TransferDirection::Incoming {
				spawn_cleanup_task_staging(shared, task.task_id.clone());
			}
			emit_task_updated(shared, &task);
			if action == TaskControlCode::Resume && task.direction == TransferDirection::Incoming {
				spawn_incoming_driver(shared, task.task_id);
			}
		}
		Ok(CtrlOutcome::Noop) | Err(_) => {}
	}
}

async fn send_reply(
	session: &CtrlSession,
	re: u64,
	task_id: String,
	accepted: bool,
	code: Option<u32>,
	message: Option<String>,
) {
	let _ = session
		.send_message_with_re(
			Some(re),
			CtrlMessage::TaskReply {
				task_id,
				accepted,
				code,
				message,
			},
		)
		.await;
}

async fn send_ctrl_error(session: &CtrlSession, re: u64, code: u32, message: Option<&str>) {
	let _ = session
		.send_message_with_re(
			Some(re),
			CtrlMessage::Error {
				code,
				message: message.map(str::to_owned),
			},
		)
		.await;
}
