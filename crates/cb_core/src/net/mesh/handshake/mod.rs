//! Pre-authentication control handshake: Hello/HelloAck, OPAQUE, bidirectional
//! KeyConfirmation, ticket reservation and trust admission (§3.3, §3.4.3).

mod flow;
mod machine;

pub(crate) use flow::run_handshake;

use iroh::endpoint::{RecvStream, SendStream};

use super::session::{CandidatePriority, SessionKeys};
use crate::domain::peers::PeerAuthOutcome;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HandshakeRole {
	Initiator,
	Responder,
}

pub(crate) struct PeerMeta {
	pub endpoint_id: String,
	pub device_name: String,
	pub capabilities: u64,
}

pub(crate) struct HandshakeResult {
	pub send: SendStream,
	pub recv: RecvStream,
	pub meta: PeerMeta,
	pub keys: SessionKeys,
	pub priority: CandidatePriority,
	pub sas: String,
	pub auth: PeerAuthOutcome,
}

pub(super) struct CoreHandshake {
	pub meta: PeerMeta,
	pub keys: SessionKeys,
	pub priority: CandidatePriority,
	pub sas: String,
	pub auth: PeerAuthOutcome,
}

#[derive(Default)]
pub(super) struct TicketProgress {
	pub reserved_nonce: Option<[u8; 32]>,
	pub reached_opaque: bool,
}
