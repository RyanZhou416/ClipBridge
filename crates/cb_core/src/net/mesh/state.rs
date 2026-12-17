//! Shared MeshManager state, session registry helpers, dial backoff and frame I/O
//! (核心文档 §3.2.6, §3.4.1).

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use iroh::endpoint::{RecvStream, SendStream};
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl};
use parking_lot::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::session::{CtrlSession, PendingApproval};
use super::MeshCallbacks;
use crate::api::error::CoreError;
use crate::api::events::{CoreEvent, LogLevel};
use crate::net::protocol::close_code;
use crate::net::protocol::opaque::OpaqueMaterial;
use crate::net::protocol::pair_ticket::PairTicketRegistry;
use crate::net::protocol::wire::{encode_envelope, encode_frame, CtrlMessage, WireEnvelope};
use crate::policy::types::{NetworkPolicy, RelayConfig};
use crate::runtime::tasks::CoreTasks;
use crate::store::blobs::BlobStore;
use crate::store::db::StateDb;
use crate::util::hlc::HlcClock;

pub(crate) const PREAUTH_GLOBAL_MAX: usize = 32;
pub(crate) const DIAL_BACKOFF_INITIAL_MS: u64 = 1_000;
pub(crate) const DIAL_BACKOFF_MAX_MS: u64 = 60_000;

/// One bound iroh Endpoint plus its per-ALPN Router and reconnect generation token.
pub(crate) struct ActiveEndpoint {
	pub endpoint: Endpoint,
	pub router: Router,
	pub generation: u64,
	pub reconnect_cancel: CancellationToken,
}

/// Per-peer dial backoff state; `backoff_ms == 0` means "never failed yet".
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct DialBackoff {
	pub next_attempt_ms: i64,
	pub backoff_ms: u64,
}

/// Everything shared by the MeshManager API, protocol handlers and managed tasks.
pub(crate) struct MeshShared {
	pub endpoint_id_hex: String,
	pub local_id: [u8; 32],
	pub device_seed: Zeroizing<[u8; 32]>,
	pub opaque_material: RwLock<Arc<OpaqueMaterial>>,
	pub network_policy: RwLock<NetworkPolicy>,
	pub allow_http_relay: bool,
	pub state_db: Arc<StateDb>,
	pub blobs: Arc<BlobStore>,
	#[allow(
		dead_code,
		reason = "HLC clock is reserved for future task-message ordering"
	)]
	pub hlc: Arc<HlcClock>,
	pub tasks: CoreTasks,
	pub callbacks: Arc<dyn MeshCallbacks>,
	pub shutdown: AtomicBool,
	pub sleeping: AtomicBool,
	pub foreground: AtomicBool,
	pub cancel: CancellationToken,
	pub generation: AtomicU64,
	pub endpoint_slot: Mutex<Option<ActiveEndpoint>>,
	pub pair_tickets: Mutex<PairTicketRegistry>,
	pub sessions: Mutex<HashMap<String, Arc<CtrlSession>>>,
	pub pending_approvals: Mutex<HashMap<String, PendingApproval>>,
	pub re_pair_allowlist: Mutex<HashMap<String, i64>>,
	pub peer_epochs: Mutex<HashMap<String, u64>>,
	pub preauth: Mutex<HashMap<String, usize>>,
	pub dialing: Mutex<HashSet<String>>,
	pub dial_state: Mutex<HashMap<String, DialBackoff>>,
	pub active_incoming_tasks: Mutex<HashMap<String, Arc<CancellationToken>>>,
	pub net_signal_seq: AtomicU64,
}

impl MeshShared {
	pub(crate) fn is_shutdown(&self) -> bool {
		self.shutdown.load(Ordering::Acquire) || self.callbacks.is_shutting_down()
	}

	pub(crate) fn emit_event(&self, event: CoreEvent) {
		if self.shutdown.load(Ordering::Acquire) {
			return;
		}
		self.callbacks.emit_event(event);
	}

	pub(crate) fn log(&self, level: LogLevel, message: &str) {
		self.callbacks.emit_log(level, "net.mesh", message);
	}

	pub(crate) fn last_peer_epoch(&self, endpoint_id: &str) -> u64 {
		self.peer_epochs
			.lock()
			.get(endpoint_id)
			.copied()
			.unwrap_or(0)
	}
}

/// One in-flight pre-authentication control connection slot (§3.3.3).
pub(crate) struct PreauthGuard {
	shared: Arc<MeshShared>,
	endpoint_id: String,
}

impl PreauthGuard {
	pub(crate) fn new(shared: &Arc<MeshShared>, endpoint_id: &str) -> Result<Self, u32> {
		let mut map = shared.preauth.lock();
		let total: usize = map.values().sum();
		let current = map.get(endpoint_id).copied().unwrap_or(0);
		if total >= PREAUTH_GLOBAL_MAX || current >= 1 {
			return Err(close_code::PREAUTH_LIMIT_EXCEEDED);
		}
		*map.entry(endpoint_id.to_owned()).or_insert(0) += 1;
		Ok(Self {
			shared: Arc::clone(shared),
			endpoint_id: endpoint_id.to_owned(),
		})
	}
}

impl Drop for PreauthGuard {
	fn drop(&mut self) {
		let mut map = self.shared.preauth.lock();
		let remove = match map.get_mut(&self.endpoint_id) {
			Some(count) => {
				*count = count.saturating_sub(1);
				*count == 0
			}
			None => false,
		};
		if remove {
			map.remove(&self.endpoint_id);
		}
	}
}

/// Errors from the `u32be` frame reader/writer.
#[derive(Debug)]
#[allow(dead_code, reason = "fields retained for Debug diagnostics")]
pub(crate) enum FrameError {
	TooLarge {
		limit_bytes: usize,
		actual_bytes: usize,
	},
	Protocol(String),
	Closed,
}

/// Read one `u32be(len) || payload` frame, checking `len` before allocating.
pub(crate) async fn read_frame(
	recv: &mut RecvStream,
	max_bytes: usize,
) -> Result<Vec<u8>, FrameError> {
	let mut prefix = [0u8; 4];
	recv.read_exact(&mut prefix)
		.await
		.map_err(|_| FrameError::Closed)?;
	let length = u32::from_be_bytes(prefix) as usize;
	if length > max_bytes {
		return Err(FrameError::TooLarge {
			limit_bytes: max_bytes,
			actual_bytes: length,
		});
	}
	let mut payload = vec![0u8; length];
	if length > 0 {
		recv.read_exact(&mut payload)
			.await
			.map_err(|_| FrameError::Closed)?;
	}
	Ok(payload)
}

/// Encode one control envelope inside a `u32be` frame.
pub(crate) fn encode_ctrl_frame(
	id: u64,
	re: Option<u64>,
	msg: CtrlMessage,
	max_bytes: usize,
) -> Result<Vec<u8>, FrameError> {
	let payload = encode_envelope(&WireEnvelope { id, re, msg })
		.map_err(|error| FrameError::Protocol(error.to_string()))?;
	encode_frame(&payload, max_bytes).map_err(|_| FrameError::TooLarge {
		limit_bytes: max_bytes,
		actual_bytes: payload.len(),
	})
}

/// Write a raw frame produced by [`encode_ctrl_frame`] to a stream.
pub(crate) async fn write_raw_frame(send: &mut SendStream, frame: &[u8]) -> Result<(), FrameError> {
	send.write_all(frame).await.map_err(|_| FrameError::Closed)
}

/// Build an `EndpointAddr` from ticket/address-book strings, filtered by the
/// current `NetworkPolicy.relay` (disabled drops relays, custom keeps only
/// matching relays, default accepts any relay).
pub(crate) fn endpoint_addr_from_parts(
	policy: &NetworkPolicy,
	endpoint_id_hex: &str,
	direct_addrs: &[String],
	relay_urls: &[String],
) -> Option<EndpointAddr> {
	let id: EndpointId = endpoint_id_hex.parse().ok()?;
	let mut addr = EndpointAddr::new(id);
	for text in direct_addrs {
		if let Ok(socket) = text.parse::<SocketAddr>() {
			if socket.ip().is_unspecified() {
				continue;
			}
			addr = addr.with_ip_addr(socket);
		}
	}
	for text in relay_urls {
		let Ok(parsed) = text.parse::<RelayUrl>() else {
			continue;
		};
		let allowed = match &policy.relay {
			RelayConfig::Disabled => false,
			RelayConfig::Default => true,
			RelayConfig::Custom { urls } => urls.iter().any(|configured| {
				configured
					.parse::<RelayUrl>()
					.map(|value| value == parsed)
					.unwrap_or(false)
			}),
		};
		if allowed {
			addr = addr.with_relay_url(parsed);
		}
	}
	Some(addr)
}

/// Record a failed dial attempt and schedule the next retry with ±20% jitter.
pub(crate) fn note_dial_failure(shared: &MeshShared, endpoint_id: &str) {
	let mut states = shared.dial_state.lock();
	let entry = states.entry(endpoint_id.to_owned()).or_default();
	let base = if entry.backoff_ms == 0 {
		DIAL_BACKOFF_INITIAL_MS
	} else {
		entry.backoff_ms
	};
	let jitter = 80 + (crate::util::rng::random_u64() % 41);
	let delay = (base.saturating_mul(jitter) / 100) as i64;
	entry.next_attempt_ms = crate::util::time::now_ms().saturating_add(delay);
	entry.backoff_ms = base.saturating_mul(2).min(DIAL_BACKOFF_MAX_MS);
}

/// Reset a peer's dial backoff after a successful authentication.
pub(crate) fn note_dial_success(shared: &MeshShared, endpoint_id: &str) {
	shared.dial_state.lock().remove(endpoint_id);
}

/// Remove the session only when it is still the installed one.
pub(crate) fn remove_session_if_current(shared: &MeshShared, session: &Arc<CtrlSession>) -> bool {
	let mut sessions = shared.sessions.lock();
	let remove = sessions
		.get(&session.endpoint_id)
		.is_some_and(|current| Arc::ptr_eq(current, session));
	if remove {
		sessions.remove(&session.endpoint_id);
	}
	remove
}

/// Remove the pending-approval entry only when it belongs to this session.
pub(crate) fn remove_pending_if(shared: &MeshShared, session: &Arc<CtrlSession>) {
	let mut pending = shared.pending_approvals.lock();
	let remove = pending
		.get(&session.endpoint_id)
		.is_some_and(|entry| Arc::ptr_eq(&entry.session, session));
	if remove {
		pending.remove(&session.endpoint_id);
	}
}

/// Snapshot used by `live_peer_snapshot` and `PeerInfo` composition.
pub(crate) fn live_snapshot(shared: &MeshShared, endpoint_id: &str) -> super::LivePeerSnapshot {
	let session = shared.sessions.lock().get(endpoint_id).cloned();
	let now = crate::util::time::now_ms();
	let pending = {
		let pending = shared.pending_approvals.lock();
		match pending.get(endpoint_id) {
			Some(entry) if entry.expires_ms > now && session.is_some() => Some(entry.sas.clone()),
			_ => None,
		}
	};
	match session {
		Some(session) if session.is_trusted() => super::LivePeerSnapshot {
			online: true,
			session_epoch: session.epoch(),
			pending_sas: None,
		},
		Some(session) => super::LivePeerSnapshot {
			online: false,
			session_epoch: session.epoch(),
			pending_sas: pending,
		},
		None => super::LivePeerSnapshot {
			online: false,
			session_epoch: shared.last_peer_epoch(endpoint_id),
			pending_sas: None,
		},
	}
}

/// Build the `CoreError` used when `MeshManager::start` receives an inconsistent config.
pub(crate) fn invalid_argument(reason: &str) -> CoreError {
	CoreError::InvalidArgument {
		reason: reason.to_owned(),
	}
}
