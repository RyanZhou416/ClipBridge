//! Server side of `cb/blob/1`: request validation and raw bao-tree streaming.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use iroh::endpoint::{Connection, RecvStream, SendStream, VarInt};
use subtle::ConstantTimeEq;

use super::super::session::CtrlSession;
use super::super::state::{read_frame, FrameError, MeshShared};
use super::{local_proof, remote_proof};
use crate::api::error::CoreError;
use crate::domain::transfers::tx_get_authorized_outgoing_file;
use crate::net::protocol::bao::encode_file_ranges_to_vec;
use crate::net::protocol::error_code;
use crate::net::protocol::wire::{
	encode_frame, validate_chunk_ranges, BlobRequest, BlobResponse, TransferRef,
};
use crate::net::protocol::CAP_BAO_MULTI_RANGE;
use crate::runtime::budget::{
	BAO_BLOCK_SIZE_LOG2, BLOB_REQ_MAX_FRAME_BYTES, BLOB_RESP_MAX_FRAME_BYTES,
};
use crate::runtime::tasks;
use crate::sync::engine::tx_is_clipboard_blob_authorized;
use crate::util::hash::{bytes_to_hex, Blake3Hash};

enum StreamAction {
	Continue,
	CloseConnection,
}

pub(super) async fn serve_blob(shared: Arc<MeshShared>, conn: Connection) {
	let endpoint_id = bytes_to_hex(conn.remote_id().as_bytes());
	let session = {
		let sessions = shared.sessions.lock();
		sessions.get(&endpoint_id).cloned()
	};
	let Some(session) = session else {
		conn.close(VarInt::from_u32(0), b"");
		return;
	};
	if !session.is_trusted() {
		conn.close(VarInt::from_u32(0), b"");
		return;
	}
	session.blob_accepts.lock().push(conn.clone());
	loop {
		let accepted = conn.accept_bi().await;
		let Ok((mut send, mut recv)) = accepted else {
			break;
		};
		match serve_one(&shared, &session, &mut send, &mut recv).await {
			StreamAction::Continue => {}
			StreamAction::CloseConnection => {
				conn.close(VarInt::from_u32(0), b"");
				break;
			}
		}
	}
	let target = conn.stable_id();
	{
		let mut accepts = session.blob_accepts.lock();
		accepts.retain(|candidate| candidate.stable_id() != target);
	}
	conn.close(VarInt::from_u32(0), b"");
}

async fn send_blob_failure(send: &mut SendStream, proof: [u8; 32], code: u32) {
	let response = BlobResponse {
		status: 1,
		code: Some(code),
		size_bytes: None,
		block_size: None,
		total_groups: None,
		session_proof: proof,
	};
	let Ok(payload) = response.encode() else {
		return;
	};
	let Ok(frame) = encode_frame(&payload, BLOB_RESP_MAX_FRAME_BYTES) else {
		return;
	};
	if send.write_all(&frame).await.is_ok() {
		let _ = send.finish();
	}
}

async fn serve_one(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	send: &mut SendStream,
	recv: &mut RecvStream,
) -> StreamAction {
	let payload = match read_frame(recv, BLOB_REQ_MAX_FRAME_BYTES).await {
		Ok(payload) => payload,
		Err(FrameError::TooLarge { .. }) | Err(_) => return StreamAction::CloseConnection,
	};
	let proof = local_proof(session);
	let request = match BlobRequest::decode(&payload) {
		Ok(request) => request,
		Err(code) => {
			send_blob_failure(send, proof, code).await;
			return StreamAction::Continue;
		}
	};
	let expected = remote_proof(session);
	if !bool::from(expected[..].ct_eq(&request.session_proof[..])) {
		send_blob_failure(send, proof, error_code::BLOB_SESSION_INVALID).await;
		return StreamAction::CloseConnection;
	}
	let current = shared
		.sessions
		.lock()
		.get(&session.endpoint_id)
		.is_some_and(|candidate| Arc::ptr_eq(candidate, session));
	if !current {
		send_blob_failure(send, proof, error_code::BLOB_SESSION_INVALID).await;
		return StreamAction::CloseConnection;
	}
	if !session.is_trusted() || !session.share_to.load(Ordering::Acquire) {
		send_blob_failure(send, proof, error_code::BLOB_NOT_FOUND).await;
		return StreamAction::Continue;
	}
	let Some((path, size_bytes)) =
		resolve_authorized_source(shared, session, &request.target).await
	else {
		send_blob_failure(send, proof, error_code::BLOB_NOT_FOUND).await;
		return StreamAction::Continue;
	};
	let multi_range = session.capabilities & CAP_BAO_MULTI_RANGE != 0;
	let total = match validate_chunk_ranges(&request.chunk_ranges, size_bytes, multi_range) {
		Ok(total) => total,
		Err(code) => {
			send_blob_failure(send, proof, code).await;
			return StreamAction::Continue;
		}
	};
	let ranges = request.chunk_ranges.clone();
	let hash = Blake3Hash::from_bytes(request.blake3_hash);
	let encoded = tasks::run_blocking(move || {
		Ok::<_, CoreError>(encode_file_ranges_to_vec(&path, hash, size_bytes, &ranges))
	})
	.await;
	let encoded = match encoded {
		Ok(Ok(bytes)) => bytes,
		Ok(Err(code)) => {
			send_blob_failure(send, proof, code).await;
			return StreamAction::Continue;
		}
		Err(_) => {
			send_blob_failure(send, proof, error_code::INTERNAL).await;
			return StreamAction::Continue;
		}
	};
	let response = BlobResponse {
		status: 0,
		code: None,
		size_bytes: Some(size_bytes),
		block_size: Some(BAO_BLOCK_SIZE_LOG2),
		total_groups: Some(total),
		session_proof: proof,
	};
	let Ok(response_payload) = response.encode() else {
		send_blob_failure(send, proof, error_code::INTERNAL).await;
		return StreamAction::Continue;
	};
	let Ok(frame) = encode_frame(&response_payload, BLOB_RESP_MAX_FRAME_BYTES) else {
		return StreamAction::CloseConnection;
	};
	if send.write_all(&frame).await.is_err() {
		return StreamAction::CloseConnection;
	}
	if send.write_all(&encoded).await.is_err() {
		return StreamAction::CloseConnection;
	}
	if send.finish().is_err() {
		return StreamAction::CloseConnection;
	}
	StreamAction::Continue
}

async fn resolve_authorized_source(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	target: &TransferRef,
) -> Option<(PathBuf, u64)> {
	match target {
		TransferRef::ClipboardBlob { item_id, blob_hash } => {
			let hex = bytes_to_hex(blob_hash);
			let shared_c = Arc::clone(shared);
			let item = item_id.clone();
			let hash_hex = hex.clone();
			let size_bytes = tasks::run_blocking(move || {
				shared_c
					.state_db
					.run_read_tx(|tx| tx_is_clipboard_blob_authorized(tx, &item, &hash_hex))
			})
			.await
			.ok()??;
			let path = shared.blobs.blob_file_if_exists(&hex)?;
			Some((path, size_bytes))
		}
		TransferRef::TaskFile {
			task_id,
			file_index,
			blob_hash,
		} => {
			let hex = bytes_to_hex(blob_hash);
			let shared_c = Arc::clone(shared);
			let endpoint_id = session.endpoint_id.clone();
			let tid = task_id.clone();
			let idx = *file_index;
			tasks::run_blocking(move || {
				let row = shared_c.state_db.run_read_tx(|tx| {
					tx_get_authorized_outgoing_file(tx, &endpoint_id, &tid, idx, &hex)
				})?;
				let Some(row) = row else {
					return Ok(None);
				};
				let Some(local_path) = row.local_path else {
					return Ok(None);
				};
				let path = PathBuf::from(local_path);
				if !path.is_file() {
					return Ok(None);
				}
				Ok(Some((path, row.size_bytes)))
			})
			.await
			.ok()?
		}
	}
}
