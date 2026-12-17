//! Control session lifecycle: inbound/outbound handshake entry points, the
//! post-authentication reader loop, heartbeat and session cleanup (§3.2.6, §3.4).

use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use iroh::endpoint::{Connection, RecvStream, VarInt};
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointAddr};
use tokio_util::sync::CancellationToken;

use super::handshake::{run_handshake, HandshakeResult, HandshakeRole, PeerMeta};
use super::session::{
	install_session, CtrlSession, HeartbeatPending, InstallResult, PendingApproval,
};
use super::state::{
	read_frame, remove_pending_if, remove_session_if_current, FrameError, MeshShared,
};
use super::sync_session;
use super::task_session;
use crate::api::events::CoreEvent;
use crate::domain::peers::PeerAuthOutcome as DomainPeerAuthOutcome;
use crate::net::protocol::wire::{decode_envelope, CtrlMessage, WireDecodeError};
use crate::net::protocol::{
	close_code, error_code, ALPN_CTRL, CAP_OPLOG_VECTOR_SYNC, CAP_TASK_TRANSFER,
};
use crate::runtime::budget::{
	CTRL_POSTAUTH_MAX_FRAME_BYTES, HANDSHAKE_TIMEOUT_MS, HEARTBEAT_INTERVAL_MS,
	HEARTBEAT_MAX_MISSED, HEARTBEAT_TIMEOUT_MS, PENDING_PEER_TRUST_TTL_MS,
};
use crate::util::time::now_ms;

pub(crate) struct CtrlHandler {
	pub shared: Weak<MeshShared>,
}

impl std::fmt::Debug for CtrlHandler {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter.write_str("CtrlHandler")
	}
}

impl ProtocolHandler for CtrlHandler {
	async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
		let Some(shared) = self.shared.upgrade() else {
			connection.close(VarInt::from_u32(close_code::GOING_AWAY), b"");
			return Ok(());
		};
		if shared.is_shutdown() {
			connection.close(VarInt::from_u32(close_code::GOING_AWAY), b"");
			return Ok(());
		}
		let generation = shared.generation.load(Ordering::Acquire);
		let tasks = shared.tasks.clone();
		drop(tasks.spawn(async move {
			run_inbound(shared, connection, generation).await;
		}));
		Ok(())
	}
}

pub(crate) async fn run_inbound(shared: Arc<MeshShared>, conn: Connection, generation: u64) {
	if shared.is_shutdown() {
		conn.close(VarInt::from_u32(close_code::GOING_AWAY), b"");
		return;
	}
	let started = Instant::now();
	let accepted = tokio::time::timeout(
		Duration::from_millis(HANDSHAKE_TIMEOUT_MS),
		conn.accept_bi(),
	)
	.await;
	let (send, recv) = match accepted {
		Ok(Ok(pair)) => pair,
		_ => {
			conn.close(
				VarInt::from_u32(close_code::HANDSHAKE_TIMEOUT),
				b"handshake timeout",
			);
			return;
		}
	};
	let remaining = Duration::from_millis(HANDSHAKE_TIMEOUT_MS).saturating_sub(started.elapsed());
	let outcome = tokio::select! {
		_ = shared.cancel.cancelled() => {
			conn.close(VarInt::from_u32(close_code::GOING_AWAY), b"");
			return;
		}
		result = run_handshake(
			Arc::clone(&shared),
			conn.clone(),
			send,
			recv,
			HandshakeRole::Responder,
			None,
			None,
			remaining,
		) => result,
	};
	let Ok(result) = outcome else {
		return;
	};
	finish_authenticated(shared, conn, result, generation).await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_outbound(
	shared: Arc<MeshShared>,
	endpoint: Endpoint,
	addr: EndpointAddr,
	pair_ticket_nonce: Option<[u8; 32]>,
	observed_addrs: Option<crate::api::types::PeerAddrs>,
	generation: u64,
	cancel: CancellationToken,
) -> bool {
	if shared.is_shutdown() || cancel.is_cancelled() {
		return false;
	}
	if shared.generation.load(Ordering::Acquire) != generation {
		return false;
	}
	let connected = tokio::select! {
		_ = cancel.cancelled() => return false,
		result = tokio::time::timeout(Duration::from_secs(15), endpoint.connect(addr, ALPN_CTRL)) => result,
	};
	let conn = match connected {
		Ok(Ok(conn)) => conn,
		_ => return false,
	};
	if shared.is_shutdown()
		|| cancel.is_cancelled()
		|| shared.generation.load(Ordering::Acquire) != generation
	{
		conn.close(VarInt::from_u32(close_code::GOING_AWAY), b"");
		return false;
	}
	let started = Instant::now();
	let opened = tokio::select! {
		_ = cancel.cancelled() => {
			conn.close(VarInt::from_u32(close_code::GOING_AWAY), b"");
			return false;
		}
		result = tokio::time::timeout(Duration::from_millis(HANDSHAKE_TIMEOUT_MS), conn.open_bi()) => result,
	};
	let (send, recv) = match opened {
		Ok(Ok(pair)) => pair,
		_ => {
			conn.close(
				VarInt::from_u32(close_code::HANDSHAKE_TIMEOUT),
				b"handshake timeout",
			);
			return false;
		}
	};
	let remaining = Duration::from_millis(HANDSHAKE_TIMEOUT_MS).saturating_sub(started.elapsed());
	let outcome = tokio::select! {
		_ = cancel.cancelled() => {
			conn.close(VarInt::from_u32(close_code::GOING_AWAY), b"");
			return false;
		}
		result = run_handshake(
			Arc::clone(&shared),
			conn.clone(),
			send,
			recv,
			HandshakeRole::Initiator,
			pair_ticket_nonce,
			observed_addrs,
			remaining,
		) => result,
	};
	let Ok(result) = outcome else {
		return false;
	};
	finish_authenticated(shared, conn, result, generation).await;
	true
}

async fn finish_authenticated(
	shared: Arc<MeshShared>,
	conn: Connection,
	result: HandshakeResult,
	generation: u64,
) {
	let HandshakeResult {
		send,
		recv,
		meta,
		keys,
		priority,
		sas,
		auth,
	} = result;
	if shared.is_shutdown() || shared.generation.load(Ordering::Acquire) != generation {
		conn.close(VarInt::from_u32(close_code::GOING_AWAY), b"");
		return;
	}
	let PeerMeta {
		endpoint_id,
		device_name,
		capabilities,
	} = meta;
	let session = Arc::new(CtrlSession::new(
		endpoint_id.clone(),
		device_name,
		capabilities,
		keys,
		priority,
		send,
		conn.clone(),
	));
	match install_session(&shared, &session) {
		InstallResult::Duplicate => {
			session.send_close(close_code::DUPLICATE_SESSION).await;
			return;
		}
		InstallResult::Installed { superseded, .. } => {
			if let Some(old) = superseded {
				remove_pending_if(&shared, &old);
				let tasks = shared.tasks.clone();
				drop(tasks.spawn(async move {
					old.send_close(close_code::SESSION_SUPERSEDED).await;
				}));
			}
		}
	}
	super::state::note_dial_success(&shared, &endpoint_id);
	match auth {
		DomainPeerAuthOutcome::Trusted(row) => {
			session.trusted.store(true, Ordering::Release);
			session.share_to.store(row.share_to, Ordering::Release);
			session
				.accept_from
				.store(row.accept_from, Ordering::Release);
			remove_pending_if(&shared, &session);
			let epoch = session.epoch();
			if !shared.is_shutdown() {
				shared.emit_event(CoreEvent::PeerUpdated {
					peer: row.to_peer_info(true, epoch, None),
				});
				shared.emit_event(CoreEvent::PeerPresenceChanged {
					endpoint_id: endpoint_id.clone(),
					online: true,
					session_epoch: epoch,
				});
				sync_session::on_trusted(&shared, &session).await;
				task_session::on_peer_trusted(&shared, &session).await;
			}
			run_control_loop(shared, session, recv).await;
		}
		DomainPeerAuthOutcome::PendingTrust(row) | DomainPeerAuthOutcome::RevokedRePairing(row) => {
			let expires_ms = now_ms().saturating_add(PENDING_PEER_TRUST_TTL_MS);
			{
				let mut pending = shared.pending_approvals.lock();
				pending.insert(
					endpoint_id.clone(),
					PendingApproval {
						sas: sas.clone(),
						expires_ms,
						session: Arc::clone(&session),
					},
				);
			}
			let epoch = session.epoch();
			if !shared.is_shutdown() {
				shared.emit_event(CoreEvent::PendingPeerApproval {
					endpoint_id: endpoint_id.clone(),
					device_name: row.device_name.clone(),
					sas: sas.clone(),
					expires_ms,
				});
				shared.emit_event(CoreEvent::PeerUpdated {
					peer: row.to_peer_info(false, epoch, Some(sas)),
				});
			}
			run_control_loop(shared, session, recv).await;
		}
		DomainPeerAuthOutcome::RevokedBlocked(_) => {
			session.send_close(close_code::TRUST_REVOKED).await;
		}
	}
}

fn spawn_heartbeat(shared: &Arc<MeshShared>, session: &Arc<CtrlSession>) {
	let session_c = Arc::clone(session);
	let shared_c = Arc::clone(shared);
	let tasks = shared.tasks.clone();
	drop(tasks.spawn(async move {
		let mut ticker = tokio::time::interval(Duration::from_secs(1));
		ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
		loop {
			tokio::select! {
				_ = session_c.closed.cancelled() => break,
				_ = ticker.tick() => {
					let now = now_ms();
					let pending = *session_c.heartbeat_pending.lock();
					if let Some(pending) = pending {
						if now.saturating_sub(pending.sent_ms) >= HEARTBEAT_TIMEOUT_MS as i64 {
							*session_c.heartbeat_pending.lock() = None;
							let missed = session_c.heartbeat_missed.fetch_add(1, Ordering::AcqRel) + 1;
							if missed >= HEARTBEAT_MAX_MISSED {
								session_c.terminate(None).await;
								break;
							}
						}
					} else if now.saturating_sub(session_c.last_inbound_ms.load(Ordering::Relaxed))
						>= HEARTBEAT_INTERVAL_MS as i64
					{
						let seq = session_c.ping_seq.fetch_add(1, Ordering::Relaxed) + 1;
						*session_c.heartbeat_pending.lock() = Some(HeartbeatPending { seq, sent_ms: now });
						if session_c.send_message(CtrlMessage::Ping(seq)).await.is_err() {
							*session_c.heartbeat_pending.lock() = None;
						}
					}
					sync_session::tick_offer(&shared_c, &session_c).await;
				}
			}
		}
	}));
}

fn heartbeat_on_pong(session: &CtrlSession, seq: u64) {
	let mut pending = session.heartbeat_pending.lock();
	if pending.is_some_and(|current| current.seq == seq) {
		*pending = None;
		session.heartbeat_missed.store(0, Ordering::Release);
	}
}

async fn maybe_send_not_trusted(session: &CtrlSession, message_id: u64) {
	if session
		.not_trusted_sent
		.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
		.is_ok()
	{
		let message = CtrlMessage::Error {
			code: crate::net::protocol::error_code::NOT_TRUSTED,
			message: None,
		};
		let _ = session
			.send_message_with_re(Some(message_id), message)
			.await;
	}
}

async fn run_control_loop(
	shared: Arc<MeshShared>,
	session: Arc<CtrlSession>,
	mut recv: RecvStream,
) {
	spawn_heartbeat(&shared, &session);
	loop {
		if shared.is_shutdown() || session.closed.is_cancelled() {
			break;
		}
		let payload = match read_frame(&mut recv, CTRL_POSTAUTH_MAX_FRAME_BYTES).await {
			Ok(payload) => payload,
			Err(FrameError::TooLarge { .. }) => {
				session.send_close(close_code::FRAME_TOO_LARGE).await;
				break;
			}
			Err(_) => break,
		};
		session.last_inbound_ms.store(now_ms(), Ordering::Relaxed);
		let envelope = match decode_envelope(&payload) {
			Ok(envelope) => envelope,
			Err(WireDecodeError::FrameTooLarge { .. }) => {
				session.send_close(close_code::FRAME_TOO_LARGE).await;
				break;
			}
			Err(_) => {
				session.send_close(close_code::PROTOCOL_ERROR).await;
				break;
			}
		};
		let message_id = envelope.id;
		let trusted = session.is_trusted();
		let bit1 = session.capabilities & CAP_OPLOG_VECTOR_SYNC != 0;
		let bit2 = session.capabilities & CAP_TASK_TRANSFER != 0;
		match envelope.msg {
			CtrlMessage::Ping(seq) => {
				let _ = session
					.send_message_with_re(Some(message_id), CtrlMessage::Pong(seq))
					.await;
			}
			CtrlMessage::Pong(seq) => heartbeat_on_pong(&session, seq),
			CtrlMessage::Close { .. } => break,
			CtrlMessage::Error { .. } => {}
			CtrlMessage::SnapshotMeta | CtrlMessage::Unknown { .. } => {}
			CtrlMessage::SpaceKeyOffer {
				space_id,
				space_key_id,
				space_epoch,
				created_ms,
				wrapped_by_account,
			} => {
				if trusted && bit1 {
					sync_session::handle_space_key_offer(
						&shared,
						&session,
						message_id,
						space_id,
						space_key_id,
						space_epoch,
						created_ms,
						wrapped_by_account,
					)
					.await;
				} else if !trusted {
					maybe_send_not_trusted(&session, message_id).await;
				}
			}
			CtrlMessage::SpaceKeyAck {
				space_id,
				space_key_id,
				space_epoch,
				accepted,
				code,
				key_check,
			} => {
				if trusted && bit1 {
					sync_session::handle_space_key_ack(
						&shared,
						&session,
						space_id,
						space_key_id,
						space_epoch,
						accepted,
						code,
						key_check,
					)
					.await;
				} else if !trusted {
					maybe_send_not_trusted(&session, message_id).await;
				}
			}
			CtrlMessage::OpLogVector { space_id, heads } => {
				if trusted && bit1 {
					sync_session::handle_oplog_vector(&shared, &session, space_id, heads).await;
				} else if !trusted {
					maybe_send_not_trusted(&session, message_id).await;
				}
			}
			CtrlMessage::OpLogBatch {
				space_id,
				space_key_id,
				ops,
			} => {
				if trusted {
					sync_session::handle_oplog_batch(
						&shared,
						&session,
						message_id,
						space_id,
						space_key_id,
						ops,
					)
					.await;
				} else {
					maybe_send_not_trusted(&session, message_id).await;
				}
			}
			CtrlMessage::OpLogAck {
				space_id,
				status,
				heads,
				code,
			} => {
				if trusted && bit1 {
					sync_session::handle_oplog_ack(
						&shared, &session, space_id, status, heads, code,
					)
					.await;
				} else if !trusted {
					maybe_send_not_trusted(&session, message_id).await;
				}
			}
			msg @ (CtrlMessage::TaskOffer { .. }
			| CtrlMessage::TaskReply { .. }
			| CtrlMessage::TaskFileDone { .. }
			| CtrlMessage::TaskControl { .. }) => {
				if trusted && bit2 {
					task_session::handle_ctrl_message(&shared, &session, message_id, msg).await;
				} else if trusted {
					let _ = session
						.send_message_with_re(
							Some(message_id),
							CtrlMessage::Error {
								code: error_code::CAPABILITY_REQUIRED,
								message: None,
							},
						)
						.await;
				} else {
					maybe_send_not_trusted(&session, message_id).await;
				}
			}
			CtrlMessage::Hello { .. }
			| CtrlMessage::HelloAck { .. }
			| CtrlMessage::OpaqueMsg1(_)
			| CtrlMessage::OpaqueMsg2(_)
			| CtrlMessage::OpaqueMsg3(_)
			| CtrlMessage::KeyConfirm(_) => {
				session.send_close(close_code::PROTOCOL_ERROR).await;
				break;
			}
		}
	}
	session.terminate(None).await;
	let removed = remove_session_if_current(&shared, &session);
	remove_pending_if(&shared, &session);
	if removed && !shared.is_shutdown() && session.is_trusted() {
		shared.emit_event(CoreEvent::PeerPresenceChanged {
			endpoint_id: session.endpoint_id.clone(),
			online: false,
			session_epoch: session.epoch(),
		});
	}
}
