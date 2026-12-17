//! One authenticated control session handle plus the per-peer slot bookkeeping
//! (核心文档 §3.2.6, §3.3.7).

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::{Connection, SendStream, VarInt};
use parking_lot::Mutex;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

use super::state::{encode_ctrl_frame, MeshShared};
use super::LivePeerSnapshot;
use crate::api::error::CoreError;
use crate::net::protocol::wire::CtrlMessage;
use crate::runtime::budget::CTRL_POSTAUTH_MAX_FRAME_BYTES;
use crate::sync::engine::SyncVectorHead;

/// Derived per-session blob authorization material (never persisted).
#[derive(Clone, Copy)]
pub(crate) struct SessionKeys {
	pub blob_auth_key: [u8; 32],
	pub local_role_tag: u8,
	pub remote_role_tag: u8,
	pub low_id: [u8; 32],
	pub high_id: [u8; 32],
	pub client_nonce: [u8; 32],
	pub server_nonce: [u8; 32],
}

/// Deterministic double-dial winner tuple (§3.2.6): higher tuple wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CandidatePriority {
	pub initiator_is_smaller: bool,
	pub initiator_nonce: [u8; 32],
	pub responder_nonce: [u8; 32],
}

#[derive(Clone, Copy)]
pub(crate) struct HeartbeatPending {
	pub seq: u64,
	pub sent_ms: i64,
}

#[derive(Default)]
pub(crate) struct SyncState {
	pub offer_sent: bool,
	pub offer_acked: bool,
	pub offer_resends: u32,
	pub last_offer_ms: i64,
	pub peer_offer_received: bool,
	pub peer_offer_acked: bool,
	pub key_ready: bool,
	pub remote_heads: Vec<SyncVectorHead>,
	pub vector_sent: bool,
	pub batch_inflight: bool,
	pub gap_retries: u32,
}

/// One reusable client-side `cb/blob/1` connection bound to a session epoch.
pub(crate) struct BlobClientConn {
	pub conn: Connection,
	pub session_epoch: u64,
}

/// One authenticated (trusted or pending) control session for a peer.
pub(crate) struct CtrlSession {
	pub endpoint_id: String,
	pub epoch: AtomicU64,
	pub priority: CandidatePriority,
	pub conn: Connection,
	pub send: AsyncMutex<SendStream>,
	pub next_id: AtomicU64,
	pub keys: SessionKeys,
	pub capabilities: u64,
	pub trusted: AtomicBool,
	pub share_to: AtomicBool,
	pub accept_from: AtomicBool,
	pub peer_device_name: String,
	pub closed: CancellationToken,
	pub finished: AtomicBool,
	pub sync: Mutex<SyncState>,
	pub blob_client: AsyncMutex<Option<BlobClientConn>>,
	pub blob_accepts: Mutex<Vec<Connection>>,
	pub last_inbound_ms: AtomicI64,
	pub heartbeat_pending: Mutex<Option<HeartbeatPending>>,
	pub heartbeat_missed: AtomicU32,
	pub ping_seq: AtomicU64,
	pub not_trusted_sent: AtomicBool,
}

impl CtrlSession {
	pub(crate) fn new(
		endpoint_id: String,
		device_name: String,
		capabilities: u64,
		keys: SessionKeys,
		priority: CandidatePriority,
		send: SendStream,
		conn: Connection,
	) -> Self {
		Self {
			endpoint_id,
			epoch: AtomicU64::new(0),
			priority,
			conn,
			send: AsyncMutex::new(send),
			next_id: AtomicU64::new(0),
			keys,
			capabilities,
			trusted: AtomicBool::new(false),
			share_to: AtomicBool::new(false),
			accept_from: AtomicBool::new(false),
			peer_device_name: device_name,
			closed: CancellationToken::new(),
			finished: AtomicBool::new(false),
			sync: Mutex::new(SyncState::default()),
			blob_client: AsyncMutex::new(None),
			blob_accepts: Mutex::new(Vec::new()),
			last_inbound_ms: AtomicI64::new(crate::util::time::now_ms()),
			heartbeat_pending: Mutex::new(None),
			heartbeat_missed: AtomicU32::new(0),
			ping_seq: AtomicU64::new(0),
			not_trusted_sent: AtomicBool::new(false),
		}
	}

	pub(crate) fn epoch(&self) -> u64 {
		self.epoch.load(Ordering::Acquire)
	}

	pub(crate) fn is_trusted(&self) -> bool {
		self.trusted.load(Ordering::Acquire)
	}

	pub(crate) async fn send_message(&self, msg: CtrlMessage) -> Result<(), CoreError> {
		self.send_message_with_re(None, msg).await
	}

	pub(crate) async fn send_message_with_re(
		&self,
		re: Option<u64>,
		msg: CtrlMessage,
	) -> Result<(), CoreError> {
		if self.finished.load(Ordering::Acquire) || self.closed.is_cancelled() {
			return Err(CoreError::NotReady {
				reason: "control session is closed".to_owned(),
			});
		}
		let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
		let frame =
			encode_ctrl_frame(id, re, msg, CTRL_POSTAUTH_MAX_FRAME_BYTES).map_err(|_| {
				CoreError::Internal {
					reason: "encode control frame failed".to_owned(),
				}
			})?;
		let mut guard = self.send.lock().await;
		guard
			.write_all(&frame)
			.await
			.map_err(|error| CoreError::Internal {
				reason: format!("write control frame failed: {error}"),
			})
	}

	/// Finish the control stream, close the QUIC connection and all child blob
	/// connections. Idempotent; `close_code` is sent as a `Close` frame first.
	pub(crate) async fn terminate(&self, close_code: Option<u32>) {
		if self.finished.swap(true, Ordering::AcqRel) {
			return;
		}
		if let Ok(mut guard) =
			tokio::time::timeout(Duration::from_millis(500), self.send.lock()).await
		{
			if let Some(code) = close_code {
				let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
				let msg = CtrlMessage::Close { code, reason: None };
				if let Ok(frame) = encode_ctrl_frame(id, None, msg, CTRL_POSTAUTH_MAX_FRAME_BYTES) {
					let _ =
						tokio::time::timeout(Duration::from_millis(500), guard.write_all(&frame))
							.await;
				}
			}
			let _ = guard.finish();
		}
		self.conn
			.close(VarInt::from_u32(close_code.unwrap_or(0)), b"");
		self.closed.cancel();
		self.close_blob_connections().await;
	}

	pub(crate) async fn send_close(&self, code: u32) {
		self.terminate(Some(code)).await;
	}

	async fn close_blob_connections(&self) {
		let accepts: Vec<Connection> = {
			let mut guard = self.blob_accepts.lock();
			guard.drain(..).collect()
		};
		for conn in accepts {
			conn.close(VarInt::from_u32(0), b"");
		}
		let client = self.blob_client.lock().await.take();
		if let Some(client) = client {
			client.conn.close(VarInt::from_u32(0), b"");
		}
	}
}

/// A live authenticated session waiting for local manual approval.
pub(crate) struct PendingApproval {
	pub sas: String,
	pub expires_ms: i64,
	pub session: Arc<CtrlSession>,
}

pub(crate) enum InstallResult {
	Installed {
		superseded: Option<Arc<CtrlSession>>,
	},
	Duplicate,
}

/// Install a session as the peer's unique current control session, applying the
/// deterministic double-dial priority rule.
pub(crate) fn install_session(shared: &MeshShared, session: &Arc<CtrlSession>) -> InstallResult {
	let mut sessions = shared.sessions.lock();
	let duplicate = sessions
		.get(&session.endpoint_id)
		.is_some_and(|existing| existing.priority >= session.priority);
	if duplicate {
		return InstallResult::Duplicate;
	}
	let epoch = {
		let mut epochs = shared.peer_epochs.lock();
		let entry = epochs.entry(session.endpoint_id.clone()).or_insert(0);
		*entry = entry.saturating_add(1);
		*entry
	};
	session.epoch.store(epoch, Ordering::Release);
	let superseded = sessions.insert(session.endpoint_id.clone(), Arc::clone(session));
	InstallResult::Installed { superseded }
}

/// Snapshot used by the public `live_peer_snapshot` API.
pub(crate) fn live_snapshot(shared: &MeshShared, endpoint_id: &str) -> LivePeerSnapshot {
	super::state::live_snapshot(shared, endpoint_id)
}
