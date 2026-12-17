//! Client side of `cb/blob/1`: request, header/session-proof validation and
//! verified streaming download into the blob CAS.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::{Connection, VarInt};
use iroh::EndpointAddr;
use parking_lot::Mutex;
use subtle::ConstantTimeEq;
use tokio::sync::mpsc;

use super::super::session::{BlobClientConn, CtrlSession};
use super::super::state::{endpoint_addr_from_parts, read_frame, FrameError, MeshShared};
use super::{local_proof, remote_proof};
use crate::api::clipboard_types::FetchFailureReason;
use crate::api::error::CoreError;
use crate::domain::peers::tx_get_peer;
use crate::net::protocol::bao::{decode_and_verify_full_blob, total_groups};
use crate::net::protocol::error_code;
use crate::net::protocol::wire::{
	encode_frame, BlobRequest, BlobResponse, ChunkRange, TransferRef,
};
use crate::net::protocol::ALPN_BLOB;
use crate::runtime::budget::{
	BAO_BLOCK_SIZE_LOG2, BLOB_REQ_MAX_FRAME_BYTES, BLOB_RESP_MAX_FRAME_BYTES,
};
use crate::runtime::tasks;
use crate::store::clipboard_read::tx_get_item;
use crate::sync::engine::tx_mark_representation_blob_ready;
use crate::util::hash::Blake3Hash;
use crate::util::id::new_uuid_v7;
use crate::util::time::now_ms;

pub(super) const STREAM_READ_TIMEOUT_SECS: u64 = 20;
pub(super) const BLOB_CONNECT_TIMEOUT_SECS: u64 = 10;

pub(super) struct ChannelReader {
	rx: mpsc::Receiver<Result<Vec<u8>, ()>>,
	current: Vec<u8>,
	offset: usize,
}

impl ChannelReader {
	pub(super) fn new(rx: mpsc::Receiver<Result<Vec<u8>, ()>>) -> Self {
		Self {
			rx,
			current: Vec::new(),
			offset: 0,
		}
	}
}

impl Read for ChannelReader {
	fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
		if buf.is_empty() {
			return Ok(0);
		}
		loop {
			if self.offset < self.current.len() {
				let remaining = &self.current[self.offset..];
				let count = remaining.len().min(buf.len());
				buf[..count].copy_from_slice(&remaining[..count]);
				self.offset += count;
				return Ok(count);
			}
			match self.rx.blocking_recv() {
				Some(Ok(chunk)) => {
					self.current = chunk;
					self.offset = 0;
				}
				Some(Err(())) => {
					return Err(std::io::Error::other("blob stream read failed"));
				}
				None => return Ok(0),
			}
		}
	}
}

pub(super) fn remove_staging(path: &Path) {
	let _ = std::fs::remove_file(path);
	let mut part = path.as_os_str().to_os_string();
	part.push(".part");
	let _ = std::fs::remove_file(PathBuf::from(part));
}

fn map_blob_error(code: u32) -> FetchFailureReason {
	match code {
		error_code::BLOB_NOT_FOUND | error_code::POLICY_DENIED => FetchFailureReason::Denied,
		error_code::BLOB_SESSION_INVALID
		| error_code::TRANSFER_REF_INVALID
		| error_code::BLOB_RANGE_INVALID
		| error_code::BLOB_SOURCE_CHANGED
		| error_code::BLOB_VERIFY_FAILED
		| error_code::BLOB_UNSUPPORTED_BLOCK_SIZE
		| error_code::BLOB_LIMIT_EXCEEDED
		| error_code::BAD_MESSAGE => FetchFailureReason::Protocol,
		error_code::TRANSFER_ABORTED | error_code::INTERNAL | error_code::RATE_LIMITED => {
			FetchFailureReason::Offline
		}
		_ => FetchFailureReason::Internal,
	}
}

pub(super) async fn drop_blob_client(session: &CtrlSession) {
	let client = session.blob_client.lock().await.take();
	if let Some(client) = client {
		client.conn.close(VarInt::from_u32(0), b"");
	}
}

pub(super) async fn dial_addr_for_peer(
	shared: &Arc<MeshShared>,
	endpoint_id: &str,
) -> Option<EndpointAddr> {
	let shared_c = Arc::clone(shared);
	let id = endpoint_id.to_owned();
	let row = tasks::run_blocking(move || shared_c.state_db.run_read_tx(|tx| tx_get_peer(tx, &id)))
		.await
		.unwrap_or_default();
	let policy = shared.network_policy.read().clone();
	let (direct, relays) = match row.and_then(|row| row.last_addrs) {
		Some(addrs) => {
			let relay = addrs.relay_url.map(|url| vec![url]).unwrap_or_default();
			(addrs.direct_addrs, relay)
		}
		None => (Vec::new(), Vec::new()),
	};
	endpoint_addr_from_parts(&policy, endpoint_id, &direct, &relays)
}

/// Fetch one clipboard blob through the `cb/blob/1` data plane and commit it only
/// after per-16 KiB-group verification succeeds.
pub(crate) async fn fetch_clipboard_blob(
	shared: Arc<MeshShared>,
	item_id: String,
	blake3_hex: String,
	expected_size_bytes: u64,
	cancel_check: Arc<dyn Fn() -> bool + Send + Sync>,
) -> Result<(), (FetchFailureReason, String)> {
	let hash = Blake3Hash::from_hex(&blake3_hex).map_err(|error| {
		(
			FetchFailureReason::Protocol,
			format!("blake3_hex is invalid: {error}"),
		)
	})?;
	let canonical_hex = hash.to_hex();
	if canonical_hex != blake3_hex {
		return Err((
			FetchFailureReason::Protocol,
			"blake3_hex must be canonical lowercase hex".to_owned(),
		));
	}
	if expected_size_bytes == 0 {
		return Err((
			FetchFailureReason::Protocol,
			"zero-byte blobs must not use cb/blob/1".to_owned(),
		));
	}
	if cancel_check() {
		return Err((FetchFailureReason::Canceled, "fetch canceled".to_owned()));
	}
	let lookup = {
		let shared_c = Arc::clone(&shared);
		let item = item_id.clone();
		let hex = canonical_hex.clone();
		tasks::run_blocking(move || {
			shared_c.state_db.run_read_tx(|tx| {
				let Some(item) = tx_get_item(tx, &item)? else {
					return Ok(None);
				};
				let matches = item
					.representations
					.iter()
					.any(|rep| rep.blake3_hex == hex && rep.size_bytes == expected_size_bytes);
				Ok(matches.then_some(item.origin_device_id))
			})
		})
		.await
	};
	let origin = match lookup {
		Ok(Some(origin)) => origin,
		Ok(None) => {
			return Err((
				FetchFailureReason::Protocol,
				"item representation does not reference the requested blob".to_owned(),
			));
		}
		_ => {
			return Err((
				FetchFailureReason::Internal,
				"load item for blob fetch failed".to_owned(),
			));
		}
	};
	let mut sessions: Vec<Arc<CtrlSession>> = {
		let sessions = shared.sessions.lock();
		sessions
			.values()
			.filter(|session| session.is_trusted() && session.accept_from.load(Ordering::Acquire))
			.cloned()
			.collect()
	};
	sessions.sort_by(|left, right| {
		let left_pref = left.endpoint_id == origin;
		let right_pref = right.endpoint_id == origin;
		right_pref
			.cmp(&left_pref)
			.then_with(|| left.endpoint_id.cmp(&right.endpoint_id))
	});
	if sessions.is_empty() {
		return Err((
			FetchFailureReason::Offline,
			"no trusted peer accepts blobs".to_owned(),
		));
	}
	let mut last_error = None;
	for session in sessions {
		if cancel_check() {
			return Err((FetchFailureReason::Canceled, "fetch canceled".to_owned()));
		}
		match fetch_from_session(
			&shared,
			&session,
			&item_id,
			hash,
			&canonical_hex,
			expected_size_bytes,
			&cancel_check,
		)
		.await
		{
			Ok(()) => return Ok(()),
			Err((FetchFailureReason::Canceled, message)) => {
				return Err((FetchFailureReason::Canceled, message));
			}
			Err(error) => last_error = Some(error),
		}
	}
	Err(last_error.unwrap_or((
		FetchFailureReason::Offline,
		"no peer supplied the blob".to_owned(),
	)))
}

pub(super) async fn ensure_blob_conn(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
) -> Result<Connection, (FetchFailureReason, String)> {
	if !session.is_trusted() || session.closed.is_cancelled() {
		return Err((
			FetchFailureReason::Offline,
			"control session is not available".to_owned(),
		));
	}
	let current = shared
		.sessions
		.lock()
		.get(&session.endpoint_id)
		.is_some_and(|candidate| Arc::ptr_eq(candidate, session));
	if !current {
		return Err((
			FetchFailureReason::Offline,
			"control session was replaced".to_owned(),
		));
	}
	let existing = {
		let mut guard = session.blob_client.lock().await;
		match guard.as_ref() {
			Some(client)
				if client.conn.close_reason().is_none()
					&& client.session_epoch == session.epoch() =>
			{
				Some(client.conn.clone())
			}
			Some(_) => {
				*guard = None;
				None
			}
			None => None,
		}
	};
	if let Some(conn) = existing {
		return Ok(conn);
	}
	let endpoint = shared
		.endpoint_slot
		.lock()
		.as_ref()
		.map(|active| active.endpoint.clone())
		.ok_or_else(|| {
			(
				FetchFailureReason::Offline,
				"endpoint is not bound".to_owned(),
			)
		})?;
	let addr = dial_addr_for_peer(shared, &session.endpoint_id)
		.await
		.ok_or_else(|| {
			(
				FetchFailureReason::Offline,
				"peer address is unavailable".to_owned(),
			)
		})?;
	let conn = tokio::time::timeout(
		Duration::from_secs(BLOB_CONNECT_TIMEOUT_SECS),
		endpoint.connect(addr, ALPN_BLOB),
	)
	.await
	.map_err(|_| {
		(
			FetchFailureReason::Timeout,
			"blob connection timed out".to_owned(),
		)
	})?
	.map_err(|_| {
		(
			FetchFailureReason::Offline,
			"blob connection failed".to_owned(),
		)
	})?;
	let still_current = shared
		.sessions
		.lock()
		.get(&session.endpoint_id)
		.is_some_and(|candidate| Arc::ptr_eq(candidate, session));
	if !still_current {
		conn.close(VarInt::from_u32(0), b"");
		return Err((
			FetchFailureReason::Offline,
			"control session was replaced".to_owned(),
		));
	}
	*session.blob_client.lock().await = Some(BlobClientConn {
		conn: conn.clone(),
		session_epoch: session.epoch(),
	});
	Ok(conn)
}

async fn fetch_from_session(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	item_id: &str,
	hash: Blake3Hash,
	canonical_hex: &str,
	expected_size_bytes: u64,
	cancel_check: &Arc<dyn Fn() -> bool + Send + Sync>,
) -> Result<(), (FetchFailureReason, String)> {
	let conn = ensure_blob_conn(shared, session).await?;
	let opened = tokio::time::timeout(
		Duration::from_secs(BLOB_CONNECT_TIMEOUT_SECS),
		conn.open_bi(),
	)
	.await;
	let (mut send, mut recv) = match opened {
		Ok(Ok(pair)) => pair,
		Ok(Err(_)) => {
			drop_blob_client(session).await;
			return Err((
				FetchFailureReason::Offline,
				"open blob stream failed".to_owned(),
			));
		}
		Err(_) => {
			return Err((
				FetchFailureReason::Timeout,
				"open blob stream timed out".to_owned(),
			));
		}
	};
	let total = total_groups(expected_size_bytes);
	let request = BlobRequest {
		transfer_id: new_uuid_v7(),
		target: TransferRef::ClipboardBlob {
			item_id: item_id.to_owned(),
			blob_hash: *hash.as_bytes(),
		},
		blake3_hash: *hash.as_bytes(),
		block_size: BAO_BLOCK_SIZE_LOG2,
		chunk_ranges: vec![ChunkRange {
			start_group: 0,
			group_count: total,
		}],
		session_proof: local_proof(session),
	};
	let Ok(payload) = request.encode() else {
		let _ = send.reset(VarInt::from_u32(error_code::BAD_MESSAGE));
		return Err((
			FetchFailureReason::Internal,
			"encode blob request failed".to_owned(),
		));
	};
	let Ok(frame) = encode_frame(&payload, BLOB_REQ_MAX_FRAME_BYTES) else {
		return Err((
			FetchFailureReason::Protocol,
			"blob request exceeds the frame limit".to_owned(),
		));
	};
	if send.write_all(&frame).await.is_err() {
		drop_blob_client(session).await;
		return Err((
			FetchFailureReason::Offline,
			"write blob request failed".to_owned(),
		));
	}
	let _ = send.finish();
	let header = match tokio::time::timeout(
		Duration::from_secs(BLOB_CONNECT_TIMEOUT_SECS),
		read_frame(&mut recv, BLOB_RESP_MAX_FRAME_BYTES),
	)
	.await
	{
		Ok(Ok(header)) => header,
		Ok(Err(FrameError::TooLarge { .. })) => {
			drop_blob_client(session).await;
			return Err((
				FetchFailureReason::Protocol,
				"blob response header exceeds the frame limit".to_owned(),
			));
		}
		Ok(Err(_)) => {
			return Err((
				FetchFailureReason::Offline,
				"read blob response failed".to_owned(),
			));
		}
		Err(_) => {
			return Err((
				FetchFailureReason::Timeout,
				"blob response timed out".to_owned(),
			));
		}
	};
	let response = match BlobResponse::decode(&header) {
		Ok(response) => response,
		Err(code) => {
			let _ = recv.stop(VarInt::from_u32(error_code::BLOB_VERIFY_FAILED));
			return Err((
				FetchFailureReason::Protocol,
				format!("invalid blob response header (0x{code:04X})"),
			));
		}
	};
	let expected_proof = remote_proof(session);
	if !bool::from(expected_proof[..].ct_eq(&response.session_proof[..])) {
		drop_blob_client(session).await;
		conn.close(VarInt::from_u32(0), b"");
		return Err((
			FetchFailureReason::Protocol,
			"blob response session proof mismatch".to_owned(),
		));
	}
	if response.status == 1 {
		let code = response.code.unwrap_or(error_code::BAD_MESSAGE);
		if code == error_code::BLOB_SESSION_INVALID {
			drop_blob_client(session).await;
			conn.close(VarInt::from_u32(0), b"");
		}
		return Err((
			map_blob_error(code),
			format!("peer rejected blob request (0x{code:04X})"),
		));
	}
	let (Some(size), Some(block_size), Some(response_groups)) = (
		response.size_bytes,
		response.block_size,
		response.total_groups,
	) else {
		let _ = recv.stop(VarInt::from_u32(error_code::BLOB_VERIFY_FAILED));
		return Err((
			FetchFailureReason::Protocol,
			"successful blob response is missing metadata".to_owned(),
		));
	};
	if size != expected_size_bytes || block_size != BAO_BLOCK_SIZE_LOG2 || response_groups != total
	{
		let _ = recv.stop(VarInt::from_u32(error_code::BLOB_SOURCE_CHANGED));
		return Err((
			FetchFailureReason::Protocol,
			"blob response metadata does not match the request".to_owned(),
		));
	}
	let temp_path = shared.blobs.staging_temp_path("fetch");
	let (tx, rx) = mpsc::channel::<Result<Vec<u8>, ()>>(8);
	let feed_reason: Arc<Mutex<Option<FetchFailureReason>>> = Arc::new(Mutex::new(None));
	let cancel_feed = Arc::clone(cancel_check);
	let reason_feed = Arc::clone(&feed_reason);
	let tasks = shared.tasks.clone();
	drop(tasks.spawn(async move {
		loop {
			if cancel_feed() {
				*reason_feed.lock() = Some(FetchFailureReason::Canceled);
				let _ = tx.send(Err(())).await;
				break;
			}
			let chunk = tokio::time::timeout(
				Duration::from_secs(STREAM_READ_TIMEOUT_SECS),
				recv.read_chunk(64 * 1024),
			)
			.await;
			match chunk {
				Ok(Ok(Some(chunk))) => {
					if tx.send(Ok(chunk.to_vec())).await.is_err() {
						break;
					}
				}
				Ok(Ok(None)) => break,
				Ok(Err(_)) => {
					*reason_feed.lock() = Some(FetchFailureReason::Offline);
					let _ = tx.send(Err(())).await;
					break;
				}
				Err(_) => {
					*reason_feed.lock() = Some(FetchFailureReason::Timeout);
					let _ = tx.send(Err(())).await;
					break;
				}
			}
		}
	}));
	let mut reader = ChannelReader::new(rx);
	let decode_path = temp_path.clone();
	let decoded = tasks::run_blocking(move || {
		decode_and_verify_full_blob(&mut reader, hash, expected_size_bytes, &decode_path).map_err(
			|_| CoreError::FetchFailed {
				reason: "bao verification failed".to_owned(),
			},
		)
	})
	.await;
	if decoded.is_err() {
		let reason = feed_reason.lock().take().unwrap_or_else(|| {
			if cancel_check() {
				FetchFailureReason::Canceled
			} else {
				FetchFailureReason::Protocol
			}
		});
		remove_staging(&temp_path);
		return Err((reason, "blob verification failed".to_owned()));
	}
	let commit_shared = Arc::clone(shared);
	let commit_path = temp_path.clone();
	let committed = tasks::run_blocking(move || {
		commit_shared
			.blobs
			.commit_verified_temp_file(&commit_path, hash, expected_size_bytes)
	})
	.await;
	if committed.is_err() {
		remove_staging(&temp_path);
		return Err((
			FetchFailureReason::Storage,
			"commit verified blob failed".to_owned(),
		));
	}
	let db_shared = Arc::clone(shared);
	let hex = canonical_hex.to_owned();
	let marked = tasks::run_blocking(move || {
		db_shared.state_db.run_write_tx(move |tx| {
			tx_mark_representation_blob_ready(tx, &hex, expected_size_bytes, now_ms())
		})
	})
	.await;
	if marked.is_err() {
		return Err((
			FetchFailureReason::Storage,
			"mark blob ready in state.db failed".to_owned(),
		));
	}
	Ok(())
}
