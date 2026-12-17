//! Transfer task driver: outgoing creation & hashing, local task control and
//! `on_peer_trusted` scheduling.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use super::ctrl::send_offer_on_session;
use super::incoming::spawn_incoming_driver;
use super::{
	active_task_session, cancel_incoming_task, emit_task_updated, is_sleeping,
	spawn_cleanup_task_staging,
};
use crate::api::error::CoreError;
use crate::api::transfers::types::{
	CreateTransferTaskRequest, TaskErrorCode, TransferControlAction, TransferDirection,
	TransferTask, TransferTaskState,
};
use crate::api::types::TrustState;
use crate::domain::peers::tx_get_peer;
use crate::domain::transfers::{
	hash_file_streaming, prepare_outgoing_sources, tx_control_task, tx_create_outgoing_task,
	tx_fail_task, tx_get_task, tx_get_task_files, tx_list_active_tasks_for_peer,
	tx_record_file_hashed, TaskFileRow,
};
use crate::net::mesh::session::CtrlSession;
use crate::net::mesh::state::MeshShared;
use crate::net::protocol::wire::{CtrlMessage, TaskControlCode};
use crate::net::protocol::{error_code, CAP_TASK_TRANSFER};
use crate::runtime::tasks;
use crate::util::hash::hex_to_fixed;
use crate::util::id::new_uuid_v7;
use crate::util::time::now_ms;

pub(crate) async fn create_transfer_task(
	shared: &Arc<MeshShared>,
	req: CreateTransferTaskRequest,
) -> Result<String, CoreError> {
	if shared.is_shutdown() {
		return Err(CoreError::ShuttingDown);
	}
	if req.endpoint_id.len() != 64 || hex_to_fixed::<32>(&req.endpoint_id).is_err() {
		return Err(CoreError::InvalidArgument {
			reason: "endpoint_id must be 64 lowercase hex characters".to_owned(),
		});
	}
	let endpoint_id = req.endpoint_id.clone();
	let peer = {
		let shared_c = Arc::clone(shared);
		let id = endpoint_id.clone();
		tasks::run_blocking(move || shared_c.state_db.run_read_tx(|tx| tx_get_peer(tx, &id)))
			.await?
	};
	match peer {
		None => return Err(CoreError::PeerNotTrusted { endpoint_id }),
		Some(row) if row.trust_state == TrustState::Revoked => {
			return Err(CoreError::PeerRevoked { endpoint_id });
		}
		Some(row) if row.trust_state != TrustState::Trusted => {
			return Err(CoreError::PeerNotTrusted { endpoint_id });
		}
		Some(row) if !row.share_to => {
			return Err(CoreError::PolicyDenied {
				reason: format!("share_to disabled for peer {endpoint_id}"),
			});
		}
		Some(_) => {}
	}
	let policy = shared.callbacks.current_policy().transfer;
	let sources = req.sources;
	let prepared = tasks::run_blocking(move || prepare_outgoing_sources(&sources, &policy)).await?;
	let task_id = new_uuid_v7();
	let task = {
		let shared_c = Arc::clone(shared);
		let tid = task_id.clone();
		let eid = endpoint_id;
		tasks::run_blocking(move || {
			shared_c.state_db.run_write_tx(move |tx| {
				tx_create_outgoing_task(tx, &tid, &eid, &prepared, now_ms())
			})
		})
		.await?
	};
	emit_task_updated(shared, &task);
	spawn_outgoing_hasher(shared, task_id.clone());
	Ok(task_id)
}

fn spawn_outgoing_hasher(shared: &Arc<MeshShared>, task_id: String) {
	let shared_c = Arc::clone(shared);
	drop(shared.tasks.spawn(async move {
		hash_and_offer_outgoing_task(shared_c, task_id).await;
	}));
}

async fn hash_and_offer_outgoing_task(shared: Arc<MeshShared>, task_id: String) {
	let Ok(Some((task, files))) = load_task_and_files(&shared, &task_id).await else {
		return;
	};
	if task.direction != TransferDirection::Outgoing
		|| task.state.is_terminal()
		|| task.state == TransferTaskState::Paused
	{
		return;
	}
	let mut hashed_any = false;
	for file in files {
		if file.blake3_hex.is_some() && file.state != "hashing" {
			continue;
		}
		if shared.is_shutdown() {
			return;
		}
		let Ok(Some((cur, _))) = load_task_and_files(&shared, &task_id).await else {
			return;
		};
		if cur.state.is_terminal() || cur.state == TransferTaskState::Paused {
			return;
		}
		let Some(local_path) = file.local_path else {
			fail_if_active_and_emit(
				&shared,
				&task_id,
				TaskErrorCode::TaskSourceChanged,
				"missing source path",
			)
			.await;
			return;
		};
		let expected_size = file.size_bytes;
		let hashed = tasks::run_blocking(move || {
			let (hash, actual_size) = hash_file_streaming(Path::new(&local_path))?;
			if actual_size != expected_size {
				return Err(CoreError::Io {
					reason: "source file size changed while hashing".to_owned(),
				});
			}
			Ok(hash.to_hex())
		})
		.await;
		let hex = match hashed {
			Ok(hex) => hex,
			Err(err) => {
				fail_if_active_and_emit(
					&shared,
					&task_id,
					TaskErrorCode::TaskSourceChanged,
					&err.to_string(),
				)
				.await;
				return;
			}
		};
		let shared_c = Arc::clone(&shared);
		let tid = task_id.clone();
		let idx = file.file_index;
		if tasks::run_blocking(move || {
			shared_c
				.state_db
				.run_write_tx(move |tx| tx_record_file_hashed(tx, &tid, idx, &hex, now_ms()))
		})
		.await
		.is_err()
		{
			return;
		}
		hashed_any = true;
	}
	let Ok(Some((task, files))) = load_task_and_files(&shared, &task_id).await else {
		return;
	};
	if task.state.is_terminal()
		|| task.state == TransferTaskState::Paused
		|| files.iter().any(|f| f.blake3_hex.is_none())
	{
		return;
	}
	if hashed_any {
		emit_task_updated(&shared, &task);
	}
	if !is_sleeping(&shared) {
		if let Some(session) = active_task_session(&shared, &task.endpoint_id) {
			send_offer_on_session(&session, &task, &files).await;
		}
	}
}

pub(crate) async fn control_transfer_task(
	shared: &Arc<MeshShared>,
	task_id: String,
	action: TransferControlAction,
) -> Result<TransferTask, CoreError> {
	if shared.is_shutdown() {
		return Err(CoreError::ShuttingDown);
	}
	let shared_c = Arc::clone(shared);
	let tid = task_id.clone();
	let updated = tasks::run_blocking(move || {
		shared_c
			.state_db
			.run_write_tx(move |tx| tx_control_task(tx, &tid, action, None, now_ms()))
	})
	.await?;
	if matches!(
		action,
		TransferControlAction::Pause
			| TransferControlAction::Cancel
			| TransferControlAction::Reject
	) {
		cancel_incoming_task(shared, &updated.task_id);
	}
	if matches!(
		action,
		TransferControlAction::Cancel | TransferControlAction::Reject
	) && updated.direction == TransferDirection::Incoming
	{
		spawn_cleanup_task_staging(shared, updated.task_id.clone());
	}
	emit_task_updated(shared, &updated);
	let peer = active_task_session(shared, &updated.endpoint_id);
	match action {
		TransferControlAction::Accept => {
			send_reply_opt(peer.as_deref(), &updated.task_id, true, None, None).await;
			spawn_incoming_driver(shared, updated.task_id.clone());
		}
		TransferControlAction::Reject => {
			send_reply_opt(
				peer.as_deref(),
				&updated.task_id,
				false,
				Some(error_code::TASK_DENIED),
				Some("rejected by user"),
			)
			.await;
		}
		TransferControlAction::Pause => {
			send_ctrl_opt(peer.as_deref(), &updated.task_id, TaskControlCode::Pause).await;
		}
		TransferControlAction::Resume => {
			send_ctrl_opt(peer.as_deref(), &updated.task_id, TaskControlCode::Resume).await;
			match updated.direction {
				TransferDirection::Incoming => {
					spawn_incoming_driver(shared, updated.task_id.clone());
				}
				TransferDirection::Outgoing if !is_sleeping(shared) => {
					spawn_outgoing_hasher(shared, updated.task_id.clone());
				}
				TransferDirection::Outgoing => {}
			}
		}
		TransferControlAction::Cancel => {
			send_ctrl_opt(peer.as_deref(), &updated.task_id, TaskControlCode::Cancel).await;
		}
		TransferControlAction::Retry => match updated.direction {
			TransferDirection::Incoming => spawn_incoming_driver(shared, updated.task_id.clone()),
			TransferDirection::Outgoing if !is_sleeping(shared) => {
				spawn_outgoing_hasher(shared, updated.task_id.clone());
			}
			TransferDirection::Outgoing => {}
		},
	}
	Ok(updated)
}

async fn send_reply_opt(
	peer: Option<&CtrlSession>,
	task_id: &str,
	accepted: bool,
	code: Option<u32>,
	message: Option<&str>,
) {
	if let Some(session) = peer {
		let _ = session
			.send_message(CtrlMessage::TaskReply {
				task_id: task_id.to_owned(),
				accepted,
				code,
				message: message.map(str::to_owned),
			})
			.await;
	}
}

async fn send_ctrl_opt(peer: Option<&CtrlSession>, task_id: &str, action: TaskControlCode) {
	if let Some(session) = peer {
		let _ = session
			.send_message(CtrlMessage::TaskControl {
				task_id: task_id.to_owned(),
				action,
				reason: None,
			})
			.await;
	}
}

pub(crate) async fn on_peer_trusted(shared: &Arc<MeshShared>, session: &Arc<CtrlSession>) {
	if shared.is_shutdown()
		|| is_sleeping(shared)
		|| !session.is_trusted()
		|| (session.capabilities & CAP_TASK_TRANSFER == 0)
	{
		return;
	}
	let shared_c = Arc::clone(shared);
	let eid = session.endpoint_id.clone();
	let Ok(tasks_list) = tasks::run_blocking(move || {
		shared_c
			.state_db
			.run_read_tx(|tx| tx_list_active_tasks_for_peer(tx, &eid))
	})
	.await
	else {
		return;
	};
	for task in tasks_list {
		match task.direction {
			TransferDirection::Outgoing => {
				if !session.share_to.load(Ordering::Acquire) {
					continue;
				}
				if let Ok(Some((fresh, files))) = load_task_and_files(shared, &task.task_id).await {
					if files.iter().any(|f| f.blake3_hex.is_none()) {
						spawn_outgoing_hasher(shared, fresh.task_id);
					} else {
						send_offer_on_session(session, &fresh, &files).await;
					}
				}
			}
			TransferDirection::Incoming => {
				if task.reason.as_deref() != Some("awaiting_accept") {
					spawn_incoming_driver(shared, task.task_id);
				}
			}
		}
	}
}

pub(super) async fn load_task_and_files(
	shared: &Arc<MeshShared>,
	task_id: &str,
) -> Result<Option<(TransferTask, Vec<TaskFileRow>)>, CoreError> {
	let shared_c = Arc::clone(shared);
	let tid = task_id.to_owned();
	tasks::run_blocking(move || {
		shared_c.state_db.run_read_tx(|tx| {
			let Some(task) = tx_get_task(tx, &tid)? else {
				return Ok(None);
			};
			let files = tx_get_task_files(tx, &tid)?;
			Ok(Some((task, files)))
		})
	})
	.await
}

pub(super) async fn fail_if_active_and_emit(
	shared: &Arc<MeshShared>,
	task_id: &str,
	code: TaskErrorCode,
	msg: &str,
) {
	let shared_c = Arc::clone(shared);
	let tid = task_id.to_owned();
	let message = msg.to_owned();
	if let Ok(Some(updated)) = tasks::run_blocking(move || {
		shared_c.state_db.run_write_tx(move |tx| {
			let Some(cur) = tx_get_task(tx, &tid)? else {
				return Ok(None);
			};
			if cur.state.is_terminal() || cur.state == TransferTaskState::Paused {
				return Ok(None);
			}
			tx_fail_task(tx, &tid, code, &message, now_ms())
		})
	})
	.await
	{
		emit_task_updated(shared, &updated);
	}
}
