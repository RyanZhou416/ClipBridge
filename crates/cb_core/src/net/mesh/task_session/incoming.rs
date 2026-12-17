//! Incoming directed file transfer pull loop: 0-byte local commit, `cb/blob/1`
//! `TaskFile` verified staging, atomic destination commit and `TaskFileDone`.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::driver::{fail_if_active_and_emit, load_task_and_files};
use super::{
	active_task_session, emit_task_updated, is_sleeping, map_commit_error, task_staging_path,
};
use crate::api::error::CoreError;
use crate::api::transfers::types::{
	TaskErrorCode, TransferDirection, TransferTask, TransferTaskState,
};
use crate::domain::transfers::{
	commit_staged_file, tx_get_task, tx_mark_file_committed, tx_update_task_state, TaskFileRow,
};
use crate::net::mesh::blob_channel::task_fetch::{
	fetch_task_file, TaskFetchError, TaskFileFetchRequest,
};
use crate::net::mesh::state::MeshShared;
use crate::net::protocol::wire::CtrlMessage;
use crate::policy::types::NameConflictPolicy;
use crate::runtime::tasks;
use crate::util::hash::{blake3_hash, Blake3Hash};
use crate::util::id::new_uuid_v7;
use crate::util::time::now_ms;

struct IncomingTaskGuard {
	shared: Arc<MeshShared>,
	task_id: String,
	token: Arc<CancellationToken>,
}

impl Drop for IncomingTaskGuard {
	fn drop(&mut self) {
		let mut active = self.shared.active_incoming_tasks.lock();
		let remove = active
			.get(&self.task_id)
			.is_some_and(|cur| Arc::ptr_eq(cur, &self.token));
		if remove {
			active.remove(&self.task_id);
		}
	}
}

pub(super) fn spawn_incoming_driver(shared: &Arc<MeshShared>, task_id: String) {
	if shared.is_shutdown() || is_sleeping(shared) {
		return;
	}
	let shared_c = Arc::clone(shared);
	drop(shared.tasks.spawn(async move {
		drive_incoming_task(shared_c, task_id).await;
	}));
}

async fn drive_incoming_task(shared: Arc<MeshShared>, task_id: String) {
	let token = Arc::new(CancellationToken::new());
	loop {
		if shared.is_shutdown() || is_sleeping(&shared) {
			return;
		}
		let existing = {
			let mut active = shared.active_incoming_tasks.lock();
			match active.get(&task_id) {
				Some(cur) if !cur.is_cancelled() => return,
				Some(cur) => Some(Arc::clone(cur)),
				None => {
					active.insert(task_id.clone(), Arc::clone(&token));
					None
				}
			}
		};
		if let Some(old) = existing {
			tokio::time::sleep(Duration::from_millis(10)).await;
			if !old.is_cancelled() {
				return;
			}
		} else {
			break;
		}
	}
	let _guard = IncomingTaskGuard {
		shared: Arc::clone(&shared),
		task_id: task_id.clone(),
		token: Arc::clone(&token),
	};
	loop {
		if shared.is_shutdown() || is_sleeping(&shared) || token.is_cancelled() {
			break;
		}
		let Ok(Some((task, files))) = load_task_and_files(&shared, &task_id).await else {
			break;
		};
		if task.direction != TransferDirection::Incoming
			|| task.state.is_terminal()
			|| task.state == TransferTaskState::Paused
			|| task.reason.as_deref() == Some("awaiting_accept")
		{
			break;
		}
		let Some(file) = files.into_iter().find(|f| f.state != "committed") else {
			break;
		};
		let Some(hash) = file
			.blake3_hex
			.as_deref()
			.and_then(|hex| Blake3Hash::from_hex(hex).ok())
		else {
			fail_if_active_and_emit(
				&shared,
				&task_id,
				TaskErrorCode::TaskVerifyFailed,
				"missing file hash",
			)
			.await;
			break;
		};
		let policy = shared.callbacks.current_policy().transfer;
		let dest_root = task
			.destination_root
			.clone()
			.filter(|s| !s.is_empty())
			.unwrap_or(policy.download_dir);
		let Ok(staged_path) = task_staging_path(&shared, &task_id, file.file_index) else {
			fail_if_active_and_emit(
				&shared,
				&task_id,
				TaskErrorCode::TaskNoSpace,
				"staging path unavailable",
			)
			.await;
			break;
		};
		let ok = if file.size_bytes == 0 {
			commit_zero_byte_file(
				&shared,
				&task,
				&file,
				hash,
				&staged_path,
				&dest_root,
				policy.name_conflict_policy,
			)
			.await
		} else {
			pull_and_commit_file(
				&shared,
				&task,
				&file,
				hash,
				&staged_path,
				&dest_root,
				policy.name_conflict_policy,
				&token,
			)
			.await
		};
		if !ok {
			break;
		}
	}
}

#[allow(clippy::too_many_arguments)]
async fn commit_zero_byte_file(
	shared: &Arc<MeshShared>,
	task: &TransferTask,
	file: &TaskFileRow,
	expected_hash: Blake3Hash,
	staged_path: &Path,
	dest_root: &str,
	conflict_policy: NameConflictPolicy,
) -> bool {
	if expected_hash != blake3_hash(b"") {
		fail_if_active_and_emit(
			shared,
			&task.task_id,
			TaskErrorCode::TaskVerifyFailed,
			"empty file hash mismatch",
		)
		.await;
		return false;
	}
	let staged = staged_path.to_path_buf();
	let root = PathBuf::from(dest_root);
	let rel = file.rel_name.clone();
	let committed = tasks::run_blocking(move || {
		if let Some(parent) = staged.parent() {
			std::fs::create_dir_all(parent).map_err(|e| {
				CoreError::io(format!("create task staging dir {}", parent.display()), e)
			})?;
		}
		let empty = File::create(&staged).map_err(|e| {
			CoreError::io(format!("create empty staged file {}", staged.display()), e)
		})?;
		empty.sync_all().map_err(|e| {
			CoreError::io(format!("sync empty staged file {}", staged.display()), e)
		})?;
		drop(empty);
		let res = commit_staged_file(&staged, &root, &rel, conflict_policy);
		if res.is_err() {
			let _ = std::fs::remove_file(&staged);
		}
		res
	})
	.await;
	match committed {
		Ok(path) => {
			mark_committed_and_notify(
				shared,
				&task.task_id,
				&task.endpoint_id,
				file.file_index,
				&expected_hash.to_hex(),
				&path,
			)
			.await;
			true
		}
		Err(err) => {
			fail_if_active_and_emit(
				shared,
				&task.task_id,
				map_commit_error(&err),
				&err.to_string(),
			)
			.await;
			false
		}
	}
}

#[allow(clippy::too_many_arguments)]
async fn pull_and_commit_file(
	shared: &Arc<MeshShared>,
	task: &TransferTask,
	file: &TaskFileRow,
	expected_hash: Blake3Hash,
	staged_path: &Path,
	dest_root: &str,
	conflict_policy: NameConflictPolicy,
	token: &Arc<CancellationToken>,
) -> bool {
	let Some(session) = active_task_session(shared, &task.endpoint_id) else {
		requeue_if_running(shared, &task.task_id, "peer_offline").await;
		return false;
	};
	let transfer_id = new_uuid_v7();
	let shared_c = Arc::clone(shared);
	let tid = task.task_id.clone();
	let xfer = transfer_id.clone();
	let started = tasks::run_blocking(move || {
		shared_c.state_db.run_write_tx(move |tx| {
			let Some(cur) = tx_get_task(tx, &tid)? else {
				return Ok(None);
			};
			if !matches!(
				cur.state,
				TransferTaskState::Queued | TransferTaskState::Running
			) || cur.reason.as_deref() == Some("awaiting_accept")
			{
				return Ok(None);
			}
			tx_update_task_state(
				tx,
				&tid,
				TransferTaskState::Running,
				Some("transferring"),
				Some(&xfer),
				now_ms(),
			)
		})
	})
	.await;
	let Ok(Some(running)) = started else {
		return false;
	};
	emit_task_updated(shared, &running);
	let fetch_res = fetch_task_file(
		shared,
		&session,
		TaskFileFetchRequest {
			transfer_id: &transfer_id,
			task_id: &task.task_id,
			file_index: file.file_index,
			expected_hash,
			expected_size_bytes: file.size_bytes,
			staged_path,
			cancel: Arc::clone(token),
		},
	)
	.await;
	match fetch_res {
		Ok(()) => {}
		Err(TaskFetchError::Interrupted) => {
			requeue_if_running(shared, &task.task_id, "interrupted").await;
			return false;
		}
		Err(TaskFetchError::Offline(_)) => {
			requeue_if_running(shared, &task.task_id, "peer_offline").await;
			return false;
		}
		Err(TaskFetchError::Fatal(code, msg)) => {
			fail_if_active_and_emit(shared, &task.task_id, code, &msg).await;
			return false;
		}
	}
	if shared.is_shutdown() || is_sleeping(shared) || token.is_cancelled() {
		let _ = std::fs::remove_file(staged_path);
		requeue_if_running(shared, &task.task_id, "interrupted").await;
		return false;
	}
	let Ok(Some((cur, _))) = load_task_and_files(shared, &task.task_id).await else {
		let _ = std::fs::remove_file(staged_path);
		return false;
	};
	if cur.state != TransferTaskState::Running {
		let _ = std::fs::remove_file(staged_path);
		return false;
	}
	let staged = staged_path.to_path_buf();
	let root = PathBuf::from(dest_root);
	let rel = file.rel_name.clone();
	let committed = tasks::run_blocking(move || {
		let res = commit_staged_file(&staged, &root, &rel, conflict_policy);
		if res.is_err() {
			let _ = std::fs::remove_file(&staged);
		}
		res
	})
	.await;
	match committed {
		Ok(path) => {
			mark_committed_and_notify(
				shared,
				&task.task_id,
				&task.endpoint_id,
				file.file_index,
				&expected_hash.to_hex(),
				&path,
			)
			.await;
			true
		}
		Err(err) => {
			fail_if_active_and_emit(
				shared,
				&task.task_id,
				map_commit_error(&err),
				&err.to_string(),
			)
			.await;
			false
		}
	}
}

async fn mark_committed_and_notify(
	shared: &Arc<MeshShared>,
	task_id: &str,
	endpoint_id: &str,
	file_index: u32,
	blake3_hex: &str,
	committed_path: &Path,
) {
	let shared_c = Arc::clone(shared);
	let tid = task_id.to_owned();
	let path_str = committed_path.to_string_lossy().into_owned();
	if let Ok(Some(updated)) = tasks::run_blocking(move || {
		shared_c.state_db.run_write_tx(move |tx| {
			tx_mark_file_committed(tx, &tid, file_index, Some(&path_str), now_ms())
		})
	})
	.await
	{
		emit_task_updated(shared, &updated);
		if let Some(session) = active_task_session(shared, endpoint_id) {
			let _ = session
				.send_message(CtrlMessage::TaskFileDone {
					task_id: task_id.to_owned(),
					file_index,
					blake3_hex: blake3_hex.to_owned(),
				})
				.await;
		}
	}
}

async fn requeue_if_running(shared: &Arc<MeshShared>, task_id: &str, reason: &str) {
	let shared_c = Arc::clone(shared);
	let tid = task_id.to_owned();
	let reason_s = reason.to_owned();
	if let Ok(Some(updated)) = tasks::run_blocking(move || {
		shared_c.state_db.run_write_tx(move |tx| {
			let Some(cur) = tx_get_task(tx, &tid)? else {
				return Ok(None);
			};
			if cur.state != TransferTaskState::Running {
				return Ok(None);
			}
			tx_update_task_state(
				tx,
				&tid,
				TransferTaskState::Queued,
				Some(&reason_s),
				None,
				now_ms(),
			)
		})
	})
	.await
	{
		emit_task_updated(shared, &updated);
	}
}
