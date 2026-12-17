//! Handshake driver: 10s pre-auth budget, ticket reservation lifecycle and the
//! pre-auth message waiting rules.

use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::{Connection, RecvStream, SendStream, VarInt};

use super::super::state::{
	encode_ctrl_frame, read_frame, write_raw_frame, FrameError, MeshShared, PreauthGuard,
};
use super::machine::handshake_core;
use super::{HandshakeResult, HandshakeRole, TicketProgress};
use crate::api::events::CoreEvent;
use crate::api::types::PeerAddrs;
use crate::net::protocol::close_code;
use crate::net::protocol::wire::{decode_envelope, CtrlMessage, WireDecodeError, WireEnvelope};
use crate::runtime::budget::CTRL_PREAUTH_MAX_FRAME_BYTES;

const ABORT_CLOSE_ID: u64 = u64::MAX - 1;

pub(super) struct HandshakeError {
	pub close: Option<u32>,
	pub transport: bool,
}

impl HandshakeError {
	pub(super) fn close(code: u32) -> Self {
		Self {
			close: Some(code),
			transport: false,
		}
	}

	pub(super) fn transport() -> Self {
		Self {
			close: None,
			transport: true,
		}
	}

	pub(super) fn peer_closed() -> Self {
		Self {
			close: None,
			transport: false,
		}
	}

	pub(super) fn internal() -> Self {
		Self {
			close: None,
			transport: false,
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HandshakeKind {
	Hello,
	HelloAck,
	OpaqueMsg1,
	OpaqueMsg2,
	OpaqueMsg3,
	KeyConfirm,
}

impl HandshakeKind {
	pub(super) fn of(message: &CtrlMessage) -> Option<Self> {
		match message {
			CtrlMessage::Hello { .. } => Some(Self::Hello),
			CtrlMessage::HelloAck { .. } => Some(Self::HelloAck),
			CtrlMessage::OpaqueMsg1(_) => Some(Self::OpaqueMsg1),
			CtrlMessage::OpaqueMsg2(_) => Some(Self::OpaqueMsg2),
			CtrlMessage::OpaqueMsg3(_) => Some(Self::OpaqueMsg3),
			CtrlMessage::KeyConfirm(_) => Some(Self::KeyConfirm),
			_ => None,
		}
	}
}

pub(super) fn take_id(counter: &mut u64) -> u64 {
	let id = *counter;
	*counter = counter.saturating_add(1);
	id
}

pub(super) async fn send_handshake(
	send: &mut SendStream,
	id: u64,
	re: Option<u64>,
	msg: CtrlMessage,
) -> Result<(), HandshakeError> {
	let frame = encode_ctrl_frame(id, re, msg, CTRL_PREAUTH_MAX_FRAME_BYTES)
		.map_err(|_| HandshakeError::close(close_code::FRAME_TOO_LARGE))?;
	write_raw_frame(send, &frame)
		.await
		.map_err(|_| HandshakeError::transport())
}

pub(super) async fn send_close_frame(send: &mut SendStream, code: u32) {
	let msg = CtrlMessage::Close { code, reason: None };
	if let Ok(frame) = encode_ctrl_frame(ABORT_CLOSE_ID, None, msg, CTRL_PREAUTH_MAX_FRAME_BYTES) {
		let _ = write_raw_frame(send, &frame).await;
		let _ = send.finish();
	}
}

/// Wait for the required handshake message while dropping pre-auth data messages
/// (Ping/Pong/SpaceKey*/OpLog*) and unknown types per §3.4.8.
pub(super) async fn await_handshake(
	recv: &mut RecvStream,
	want: HandshakeKind,
) -> Result<WireEnvelope, HandshakeError> {
	loop {
		let payload = match read_frame(recv, CTRL_PREAUTH_MAX_FRAME_BYTES).await {
			Ok(payload) => payload,
			Err(FrameError::TooLarge { .. }) => {
				return Err(HandshakeError::close(close_code::FRAME_TOO_LARGE));
			}
			Err(FrameError::Protocol(_)) | Err(FrameError::Closed) => {
				return Err(HandshakeError::transport());
			}
		};
		let envelope = match decode_envelope(&payload) {
			Ok(envelope) => envelope,
			Err(WireDecodeError::FrameTooLarge { .. }) => {
				return Err(HandshakeError::close(close_code::FRAME_TOO_LARGE));
			}
			Err(_) => return Err(HandshakeError::close(close_code::PROTOCOL_ERROR)),
		};
		if HandshakeKind::of(&envelope.msg) == Some(want) {
			return Ok(envelope);
		}
		match &envelope.msg {
			CtrlMessage::Close { .. } => return Err(HandshakeError::peer_closed()),
			CtrlMessage::Unknown { .. } | CtrlMessage::SnapshotMeta => continue,
			CtrlMessage::Ping(_)
			| CtrlMessage::Pong(_)
			| CtrlMessage::SpaceKeyOffer { .. }
			| CtrlMessage::SpaceKeyAck { .. }
			| CtrlMessage::OpLogVector { .. }
			| CtrlMessage::OpLogBatch { .. }
			| CtrlMessage::OpLogAck { .. } => continue,
			CtrlMessage::Error { .. } => {
				return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
			}
			_ => return Err(HandshakeError::close(close_code::PROTOCOL_ERROR)),
		}
	}
}

pub(super) fn opaque_failure(
	shared: &Arc<MeshShared>,
	local_trusted: bool,
	local_epoch: u64,
	remote_epoch: Option<u64>,
	remote_hex: &str,
) -> HandshakeError {
	if local_trusted && remote_epoch.is_some_and(|epoch| epoch != local_epoch) {
		shared
			.callbacks
			.emit_event(CoreEvent::AccountPasswordRotated {
				endpoint_id: remote_hex.to_owned(),
			});
		HandshakeError::close(close_code::ACCOUNT_PASSWORD_ROTATED)
	} else {
		HandshakeError::close(close_code::OPAQUE_FAILED)
	}
}

fn apply_ticket_failure(
	shared: &MeshShared,
	progress: &TicketProgress,
	conn_token: u64,
	transport: bool,
	timeout: bool,
) {
	let Some(nonce) = progress.reserved_nonce else {
		return;
	};
	let mut registry = shared.pair_tickets.lock();
	if transport && !progress.reached_opaque && !timeout {
		registry.release_if_reserved(&nonce, conn_token);
	} else {
		let _ = registry.consume(&nonce, conn_token);
	}
}

/// Run the complete happy-path handshake from the current side.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_handshake(
	shared: Arc<MeshShared>,
	conn: Connection,
	mut send: SendStream,
	mut recv: RecvStream,
	role: HandshakeRole,
	pair_ticket_nonce: Option<[u8; 32]>,
	observed_addrs: Option<PeerAddrs>,
	budget: Duration,
) -> Result<HandshakeResult, ()> {
	let remote_hex = crate::util::hash::bytes_to_hex(conn.remote_id().as_bytes());
	let Ok(_preauth_guard) = PreauthGuard::new(&shared, &remote_hex) else {
		send_close_frame(&mut send, close_code::PREAUTH_LIMIT_EXCEEDED).await;
		conn.close(
			VarInt::from_u32(close_code::PREAUTH_LIMIT_EXCEEDED),
			b"preauth limit",
		);
		return Err(());
	};
	let conn_token = conn.stable_id() as u64;
	let mut progress = TicketProgress::default();
	let outcome = tokio::time::timeout(
		budget,
		handshake_core(
			&shared,
			&conn,
			&mut send,
			&mut recv,
			role,
			pair_ticket_nonce,
			observed_addrs,
			&mut progress,
			conn_token,
		),
	)
	.await;
	match outcome {
		Ok(Ok(core)) => {
			if let Some(nonce) = progress.reserved_nonce {
				let consumed = { shared.pair_tickets.lock().consume(&nonce, conn_token) };
				if let Err(code) = consumed {
					send_close_frame(&mut send, code).await;
					conn.close(VarInt::from_u32(code), b"");
					return Err(());
				}
			}
			Ok(HandshakeResult {
				send,
				recv,
				meta: core.meta,
				keys: core.keys,
				priority: core.priority,
				sas: core.sas,
				auth: core.auth,
			})
		}
		Ok(Err(error)) => {
			apply_ticket_failure(&shared, &progress, conn_token, error.transport, false);
			if let Some(code) = error.close {
				send_close_frame(&mut send, code).await;
				conn.close(VarInt::from_u32(code), b"");
			} else {
				conn.close(VarInt::from_u32(0), b"");
			}
			Err(())
		}
		Err(_) => {
			apply_ticket_failure(&shared, &progress, conn_token, false, true);
			send_close_frame(&mut send, close_code::HANDSHAKE_TIMEOUT).await;
			conn.close(
				VarInt::from_u32(close_code::HANDSHAKE_TIMEOUT),
				b"handshake timeout",
			);
			Err(())
		}
	}
}
