//! Client side of `cb/blob/1` for directed `TransferRef::TaskFile` downloads
//! with per-16 KiB-group bao-tree verification into `staging/tasks/` (§3.5.2–§3.5.3).

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::{RecvStream, VarInt};
use parking_lot::Mutex;
use subtle::ConstantTimeEq;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::super::session::CtrlSession;
use super::super::state::{read_frame, FrameError, MeshShared};
use super::fetch::{
	drop_blob_client, ensure_blob_conn, remove_staging, ChannelReader, BLOB_CONNECT_TIMEOUT_SECS,
	STREAM_READ_TIMEOUT_SECS,
};
use super::{local_proof, remote_proof};
use crate::api::error::CoreError;
use crate::api::events::CoreEvent;
use crate::api::transfers::types::{TaskErrorCode, TransferDirection};
use crate::net::protocol::bao::{decode_and_verify_full_blob, total_groups};
use crate::net::protocol::error_code;
use crate::net::protocol::wire::{
	encode_frame, BlobRequest, BlobResponse, ChunkRange, TransferRef,
};
use crate::runtime::budget::{
	BAO_BLOCK_SIZE_LOG2, BLOB_REQ_MAX_FRAME_BYTES, BLOB_RESP_MAX_FRAME_BYTES,
};
use crate::runtime::tasks;
use crate::util::hash::Blake3Hash;

#[derive(Debug)]
#[allow(dead_code, reason = "Offline carries diagnostic reason text")]
pub(crate) enum TaskFetchError {
	Interrupted,
	Offline(String),
	Fatal(TaskErrorCode, String),
}

pub(crate) struct TaskFileFetchRequest<'a> {
	pub transfer_id: &'a str,
	pub task_id: &'a str,
	pub file_index: u32,
	pub expected_hash: Blake3Hash,
	pub expected_size_bytes: u64,
	pub staged_path: &'a Path,
	pub cancel: Arc<CancellationToken>,
}

enum FeedAbort {
	Interrupted,
	Offline(String),
}

fn off(msg: impl Into<String>) -> TaskFetchError {
	TaskFetchError::Offline(msg.into())
}

fn verify_err(msg: impl Into<String>) -> TaskFetchError {
	TaskFetchError::Fatal(TaskErrorCode::TaskVerifyFailed, msg.into())
}

fn map_remote_blob_error(code: u32) -> TaskFetchError {
	let msg = format!("peer rejected task file request (0x{code:04X})");
	match code {
		error_code::BLOB_SESSION_INVALID
		| error_code::TRANSFER_ABORTED
		| error_code::RATE_LIMITED
		| error_code::INTERNAL => off(msg),
		error_code::BLOB_SOURCE_CHANGED | error_code::BLOB_NOT_FOUND => {
			TaskFetchError::Fatal(TaskErrorCode::TaskSourceChanged, msg)
		}
		error_code::POLICY_DENIED => TaskFetchError::Fatal(TaskErrorCode::TaskDenied, msg),
		_ => verify_err(msg),
	}
}

fn spawn_stream_feeder(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	cancel: Arc<CancellationToken>,
	mut recv: RecvStream,
	tx: mpsc::Sender<Result<Vec<u8>, ()>>,
	abort_slot: Arc<Mutex<Option<FeedAbort>>>,
) {
	let shared_c = Arc::clone(shared);
	let session_closed = session.closed.clone();
	let timeout = Duration::from_secs(STREAM_READ_TIMEOUT_SECS);
	drop(shared.tasks.spawn(async move {
		loop {
			let read = if shared_c.is_shutdown()
				|| shared_c.sleeping.load(Ordering::Acquire)
				|| cancel.is_cancelled()
			{
				Err(FeedAbort::Interrupted)
			} else {
				tokio::select! {
					_ = cancel.cancelled() => Err(FeedAbort::Interrupted),
					_ = shared_c.cancel.cancelled() => Err(FeedAbort::Interrupted),
					_ = session_closed.cancelled() => Err(FeedAbort::Offline("session closed".into())),
					res = tokio::time::timeout(timeout, recv.read_chunk(64 * 1024)) => match res {
						Ok(Ok(opt)) => Ok(opt),
						Ok(Err(_)) | Err(_) => Err(FeedAbort::Offline("blob read failed".into())),
					},
				}
			};
			match read {
				Ok(Some(bytes)) => {
					if tx.send(Ok(bytes.to_vec())).await.is_err() {
						break;
					}
				}
				Ok(None) => break,
				Err(abort) => {
					if matches!(abort, FeedAbort::Interrupted) {
						let _ = recv.stop(VarInt::from_u32(error_code::TRANSFER_ABORTED));
					}
					*abort_slot.lock() = Some(abort);
					let _ = tx.send(Err(())).await;
					break;
				}
			}
		}
	}));
}

/// Download and verify one non-empty `TaskFile` into `req.staged_path`.
pub(crate) async fn fetch_task_file(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	req: TaskFileFetchRequest<'_>,
) -> Result<(), TaskFetchError> {
	if req.expected_size_bytes == 0 {
		return Err(verify_err("zero-byte task file must not use cb/blob/1"));
	}
	let is_stopped = || {
		shared.is_shutdown() || shared.sleeping.load(Ordering::Acquire) || req.cancel.is_cancelled()
	};
	if is_stopped() {
		return Err(TaskFetchError::Interrupted);
	}
	let conn = ensure_blob_conn(shared, session)
		.await
		.map_err(|(_, msg)| off(msg))?;
	let conn_timeout = Duration::from_secs(BLOB_CONNECT_TIMEOUT_SECS);
	let (mut send, mut recv) = match tokio::time::timeout(conn_timeout, conn.open_bi()).await {
		Ok(Ok(pair)) => pair,
		Ok(Err(_)) => {
			drop_blob_client(session).await;
			return Err(off("open blob stream failed"));
		}
		Err(_) => return Err(off("open blob stream timed out")),
	};
	let total = total_groups(req.expected_size_bytes);
	let hash_bytes = *req.expected_hash.as_bytes();
	let request = BlobRequest {
		transfer_id: req.transfer_id.to_owned(),
		target: TransferRef::TaskFile {
			task_id: req.task_id.to_owned(),
			file_index: req.file_index,
			blob_hash: hash_bytes,
		},
		blake3_hash: hash_bytes,
		block_size: BAO_BLOCK_SIZE_LOG2,
		chunk_ranges: vec![ChunkRange {
			start_group: 0,
			group_count: total,
		}],
		session_proof: local_proof(session),
	};
	let Ok(payload) = request.encode() else {
		let _ = send.reset(VarInt::from_u32(error_code::BAD_MESSAGE));
		return Err(verify_err("encode task file request failed"));
	};
	let Ok(frame) = encode_frame(&payload, BLOB_REQ_MAX_FRAME_BYTES) else {
		return Err(verify_err("task file request exceeds frame limit"));
	};
	if send.write_all(&frame).await.is_err() {
		drop_blob_client(session).await;
		return Err(off("write task file request failed"));
	}
	let _ = send.finish();
	let header = match tokio::time::timeout(
		conn_timeout,
		read_frame(&mut recv, BLOB_RESP_MAX_FRAME_BYTES),
	)
	.await
	{
		Ok(Ok(header)) => header,
		Ok(Err(FrameError::TooLarge { .. })) => {
			drop_blob_client(session).await;
			return Err(verify_err("blob response header exceeds frame limit"));
		}
		Ok(Err(_)) | Err(_) => return Err(off("read task file response failed")),
	};
	let response = BlobResponse::decode(&header).map_err(|code| {
		let _ = recv.stop(VarInt::from_u32(error_code::BLOB_VERIFY_FAILED));
		verify_err(format!("invalid blob response header (0x{code:04X})"))
	})?;
	if !bool::from(remote_proof(session)[..].ct_eq(&response.session_proof[..])) {
		drop_blob_client(session).await;
		conn.close(VarInt::from_u32(0), b"");
		return Err(verify_err("blob response session proof mismatch"));
	}
	if response.status == 1 {
		let code = response.code.unwrap_or(error_code::BAD_MESSAGE);
		if code == error_code::BLOB_SESSION_INVALID {
			drop_blob_client(session).await;
			conn.close(VarInt::from_u32(0), b"");
		}
		return Err(map_remote_blob_error(code));
	}
	let (Some(size), Some(block_size), Some(groups)) = (
		response.size_bytes,
		response.block_size,
		response.total_groups,
	) else {
		let _ = recv.stop(VarInt::from_u32(error_code::BLOB_VERIFY_FAILED));
		return Err(verify_err("successful blob response missing metadata"));
	};
	if size != req.expected_size_bytes || block_size != BAO_BLOCK_SIZE_LOG2 || groups != total {
		let _ = recv.stop(VarInt::from_u32(error_code::BLOB_SOURCE_CHANGED));
		return Err(TaskFetchError::Fatal(
			TaskErrorCode::TaskSourceChanged,
			"blob response metadata mismatch".to_owned(),
		));
	}
	let (tx, rx) = mpsc::channel::<Result<Vec<u8>, ()>>(8);
	let feed_abort: Arc<Mutex<Option<FeedAbort>>> = Arc::new(Mutex::new(None));
	spawn_stream_feeder(
		shared,
		session,
		Arc::clone(&req.cancel),
		recv,
		tx,
		Arc::clone(&feed_abort),
	);
	let mut reader = ChannelReader::new(rx);
	let decode_path = req.staged_path.to_path_buf();
	let (hash, expected_size) = (req.expected_hash, req.expected_size_bytes);
	let decoded = tasks::run_blocking(move || {
		if let Some(parent) = decode_path.parent() {
			std::fs::create_dir_all(parent).map_err(|e| {
				CoreError::io(format!("create task staging dir {}", parent.display()), e)
			})?;
		}
		remove_staging(&decode_path);
		decode_and_verify_full_blob(&mut reader, hash, expected_size, &decode_path).map_err(|_| {
			CoreError::FetchFailed {
				reason: "bao verification failed".to_owned(),
			}
		})
	})
	.await;
	if decoded.is_err() {
		let cleanup_path = req.staged_path.to_path_buf();
		let _ = tasks::run_blocking(move || {
			remove_staging(&cleanup_path);
			Ok(())
		})
		.await;
		return match feed_abort.lock().take() {
			Some(FeedAbort::Interrupted) => Err(TaskFetchError::Interrupted),
			Some(FeedAbort::Offline(msg)) => Err(off(msg)),
			None if is_stopped() => Err(TaskFetchError::Interrupted),
			None => Err(verify_err("bao-tree verification failed")),
		};
	}
	shared.emit_event(CoreEvent::TransferProgress {
		transfer_id: req.transfer_id.to_owned(),
		task_id: Some(req.task_id.to_owned()),
		direction: Some(TransferDirection::Incoming),
		item_id: None,
		rep_index: None,
		bytes_done: req.expected_size_bytes,
		total_bytes: req.expected_size_bytes,
	});
	Ok(())
}
