//! `MeshManager` lifecycle, network reconfiguration and pair-ticket API.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use iroh::SecretKey;
use parking_lot::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;

use super::runtime::{bind_endpoint, reconnect_loop, spawn_control_dial};
use super::session::CtrlSession;
use super::state::{self, MeshShared};
use super::sync_session;
use super::{LivePeerSnapshot, MeshCallbacks, MeshStartConfig};
use crate::api::error::CoreError;
use crate::api::events::LogLevel;
use crate::api::types::{PairImportOutcome, PairImportState, PairTicket, PeerAddrs, TrustState};
use crate::domain::peers::tx_get_peer;
use crate::identity::space::DEFAULT_SPACE_ID;
use crate::net::protocol::close_code;
use crate::net::protocol::opaque::OpaqueMaterial;
use crate::net::protocol::pair_ticket::{decode_and_verify_pair_ticket, PairTicketRegistry};
use crate::policy::types::{NetworkPolicy, RelayConfig};
use crate::runtime::tasks::{self, CoreTasks};
use crate::store::blobs::BlobStore;
use crate::store::db::StateDb;
use crate::util::hash::{bytes_to_hex, hex_to_fixed};
use crate::util::hlc::HlcClock;
use crate::util::time::now_ms;

/// Single-network-manager facade for one Profile.
pub struct MeshManager {
	pub(crate) shared: Arc<MeshShared>,
}

impl MeshManager {
	pub fn start(
		config: MeshStartConfig,
		state_db: Arc<StateDb>,
		blobs: Arc<BlobStore>,
		hlc: Arc<HlcClock>,
		tasks: CoreTasks,
		callbacks: Arc<dyn MeshCallbacks>,
	) -> Result<Arc<Self>, CoreError> {
		let MeshStartConfig {
			endpoint_id_hex,
			device_seed,
			opaque_material,
			network_policy,
			allow_http_relay,
		} = config;
		let local_id = hex_to_fixed::<32>(&endpoint_id_hex).map_err(|_| {
			state::invalid_argument("endpoint_id_hex must be 64 lowercase hex characters")
		})?;
		let seed: &[u8; 32] = &device_seed;
		let derived = bytes_to_hex(SecretKey::from_bytes(seed).public().as_bytes());
		if derived != endpoint_id_hex {
			return Err(state::invalid_argument(
				"device_seed does not match endpoint_id_hex",
			));
		}
		let generation = 1u64;
		let reconnect_cancel = CancellationToken::new();
		let shared = Arc::new(MeshShared {
			endpoint_id_hex,
			local_id,
			device_seed,
			opaque_material: RwLock::new(opaque_material),
			network_policy: RwLock::new(network_policy.clone()),
			allow_http_relay,
			state_db,
			blobs,
			hlc,
			tasks,
			callbacks,
			shutdown: AtomicBool::new(false),
			sleeping: AtomicBool::new(false),
			foreground: AtomicBool::new(true),
			cancel: CancellationToken::new(),
			generation: AtomicU64::new(generation),
			endpoint_slot: Mutex::new(None),
			pair_tickets: Mutex::new(PairTicketRegistry::default()),
			sessions: Mutex::new(HashMap::new()),
			pending_approvals: Mutex::new(HashMap::new()),
			re_pair_allowlist: Mutex::new(HashMap::new()),
			peer_epochs: Mutex::new(HashMap::new()),
			preauth: Mutex::new(HashMap::new()),
			dialing: Mutex::new(HashSet::new()),
			dial_state: Mutex::new(HashMap::new()),
			active_incoming_tasks: Mutex::new(HashMap::new()),
			net_signal_seq: AtomicU64::new(0),
		});
		let handle = shared.tasks.clone();
		let active = handle.block_on_safe(bind_endpoint(
			&shared,
			network_policy,
			generation,
			reconnect_cancel.clone(),
		))?;
		*shared.endpoint_slot.lock() = Some(active);
		drop(shared.tasks.spawn(reconnect_loop(
			Arc::clone(&shared),
			generation,
			reconnect_cancel,
		)));
		shared.log(LogLevel::Debug, "mesh started");
		Ok(Arc::new(Self { shared }))
	}

	pub fn shutdown(&self) {
		if self.shared.shutdown.swap(true, Ordering::SeqCst) {
			return;
		}
		self.shared.cancel.cancel();
		for token in self.shared.active_incoming_tasks.lock().values() {
			token.cancel();
		}
		let active = self.shared.endpoint_slot.lock().take();
		if let Some(active) = &active {
			active.reconnect_cancel.cancel();
		}
		let sessions: Vec<Arc<CtrlSession>> = {
			let mut guard = self.shared.sessions.lock();
			guard.drain().map(|(_, session)| session).collect()
		};
		self.shared.pending_approvals.lock().clear();
		let shared_task = Arc::clone(&self.shared);
		let tasks = shared_task.tasks.clone();
		tasks.block_on_safe(async move {
			for session in sessions {
				session.terminate(Some(close_code::GOING_AWAY)).await;
			}
			if let Some(active) = active {
				let _ = active.router.shutdown().await;
				active.endpoint.close().await;
			}
			shared_task.pending_approvals.lock().clear();
			shared_task.dialing.lock().clear();
		});
	}

	pub fn reconfigure_network(&self, policy: NetworkPolicy) -> Result<(), CoreError> {
		if self.shared.is_shutdown() {
			return Err(CoreError::ShuttingDown);
		}
		let old_policy = self.shared.network_policy.read().clone();
		if old_policy == policy {
			return Ok(());
		}
		let new_generation = self
			.shared
			.generation
			.fetch_add(1, Ordering::AcqRel)
			.saturating_add(1);
		let old_active = self.shared.endpoint_slot.lock().take();
		if let Some(active) = &old_active {
			active.reconnect_cancel.cancel();
		}
		let sessions: Vec<Arc<CtrlSession>> = {
			let mut guard = self.shared.sessions.lock();
			guard.drain().map(|(_, session)| session).collect()
		};
		self.shared.pending_approvals.lock().clear();
		let shared_task = Arc::clone(&self.shared);
		let tasks = shared_task.tasks.clone();
		let policy_for_task = policy.clone();
		let old_policy_for_task = old_policy.clone();
		let (bind_result, applied_policy) = tasks.block_on_safe(async move {
			for session in sessions {
				session.terminate(Some(close_code::GOING_AWAY)).await;
			}
			if let Some(active) = old_active {
				let _ = active.router.shutdown().await;
				active.endpoint.close().await;
			}
			let first = bind_endpoint(
				&shared_task,
				policy_for_task.clone(),
				new_generation,
				CancellationToken::new(),
			)
			.await;
			match first {
				Ok(active) => (Ok(active), policy_for_task),
				Err(error) => match bind_endpoint(
					&shared_task,
					old_policy_for_task.clone(),
					new_generation,
					CancellationToken::new(),
				)
				.await
				{
					Ok(active) => (Ok(active), old_policy_for_task),
					Err(_) => (Err(error), old_policy_for_task),
				},
			}
		});
		match bind_result {
			Ok(active) => {
				let cancel = active.reconnect_cancel.clone();
				*self.shared.endpoint_slot.lock() = Some(active);
				*self.shared.network_policy.write() = applied_policy;
				self.shared.dial_state.lock().clear();
				drop(self.shared.tasks.spawn(reconnect_loop(
					Arc::clone(&self.shared),
					new_generation,
					cancel,
				)));
				Ok(())
			}
			Err(error) => {
				*self.shared.network_policy.write() = old_policy;
				Err(error)
			}
		}
	}

	pub fn update_opaque_material(&self, material: Arc<OpaqueMaterial>) {
		*self.shared.opaque_material.write() = material;
	}

	pub fn live_peer_snapshot(&self, endpoint_id: &str) -> LivePeerSnapshot {
		super::session::live_snapshot(&self.shared, endpoint_id)
	}

	pub fn notify_local_oplog_changed(&self, space_id: &str) {
		if space_id != DEFAULT_SPACE_ID || self.shared.is_shutdown() {
			return;
		}
		let all: Vec<Arc<CtrlSession>> = {
			let guard = self.shared.sessions.lock();
			guard.values().cloned().collect()
		};
		for session in all {
			if !session.is_trusted()
				|| !session.share_to.load(Ordering::Acquire)
				|| !session.sync.lock().key_ready
			{
				continue;
			}
			let shared_c = Arc::clone(&self.shared);
			drop(self.shared.tasks.spawn(async move {
				sync_session::push_local_change(&shared_c, &session).await;
			}));
		}
	}

	pub async fn export_pair_ticket(
		&self,
		ttl_seconds: Option<u32>,
	) -> Result<PairTicket, CoreError> {
		if self.shared.is_shutdown() {
			return Err(CoreError::ShuttingDown);
		}
		let endpoint = {
			let slot = self.shared.endpoint_slot.lock();
			match slot.as_ref() {
				Some(active) => active.endpoint.clone(),
				None => return Err(CoreError::NetworkUnavailable),
			}
		};
		let relay_disabled = matches!(
			&self.shared.network_policy.read().relay,
			RelayConfig::Disabled
		);
		let mut direct_addrs: Vec<String> = Vec::new();
		for socket in endpoint.bound_sockets() {
			let loopback = match socket.ip() {
				IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
				IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
			};
			let text = SocketAddr::new(loopback, socket.port()).to_string();
			if !direct_addrs.contains(&text) {
				direct_addrs.push(text);
			}
		}
		for socket in endpoint.addr().ip_addrs() {
			if socket.ip().is_unspecified() || socket.ip().is_loopback() {
				continue;
			}
			let text = socket.to_string();
			if !direct_addrs.contains(&text) {
				direct_addrs.push(text);
			}
		}
		direct_addrs.truncate(8);
		let relay_urls: Vec<String> = if relay_disabled {
			Vec::new()
		} else {
			let mut urls = Vec::new();
			for url in endpoint.addr().relay_urls() {
				let text = url.to_string();
				if !urls.contains(&text) {
					urls.push(text);
				}
			}
			urls.truncate(4);
			urls
		};
		if direct_addrs.is_empty() && relay_urls.is_empty() {
			return Err(CoreError::NetworkUnavailable);
		}
		let now = now_ms();
		let (ticket, nonce) = self.shared.callbacks.sign_pair_ticket(
			direct_addrs,
			relay_urls,
			ttl_seconds,
			now,
			self.shared.allow_http_relay,
		)?;
		if let Err(code) = self
			.shared
			.pair_tickets
			.lock()
			.register(nonce, ticket.expires_ms, now)
		{
			return Err(CoreError::Internal {
				reason: format!("register pair ticket failed (0x{code:04X})"),
			});
		}
		Ok(ticket)
	}

	pub async fn import_pair_ticket(&self, uri: String) -> Result<PairImportOutcome, CoreError> {
		if self.shared.is_shutdown() {
			return Err(CoreError::ShuttingDown);
		}
		let now = now_ms();
		let decoded = decode_and_verify_pair_ticket(&uri, now, self.shared.allow_http_relay)?;
		if decoded.endpoint_id_hex == self.shared.endpoint_id_hex {
			return Err(CoreError::InvalidPairTicket {
				reason: "cannot import this device's own pair ticket".to_owned(),
			});
		}
		let endpoint_id = decoded.endpoint_id_hex.clone();
		let row = {
			let shared_c = Arc::clone(&self.shared);
			let id = endpoint_id.clone();
			tasks::run_blocking(move || shared_c.state_db.run_read_tx(|tx| tx_get_peer(tx, &id)))
				.await?
		};
		let (has_pending, expired_pending) = {
			let mut pending = self.shared.pending_approvals.lock();
			let has_pending = pending
				.get(&endpoint_id)
				.is_some_and(|entry| entry.expires_ms > now);
			let expired = if has_pending {
				None
			} else {
				pending.remove(&endpoint_id).map(|entry| entry.session)
			};
			(has_pending, expired)
		};
		if let Some(session) = expired_pending {
			let tasks = self.shared.tasks.clone();
			drop(tasks.spawn(async move {
				session.terminate(Some(close_code::NORMAL)).await;
			}));
		}
		let trust_state = row.as_ref().map(|row| row.trust_state);
		let state = if trust_state == Some(TrustState::Trusted) {
			PairImportState::AlreadyTrusted
		} else if has_pending {
			PairImportState::AlreadyPending
		} else if trust_state == Some(TrustState::Revoked) {
			PairImportState::RePairingRevoked
		} else {
			PairImportState::Dialing
		};
		let policy = self.shared.network_policy.read().clone();
		let Some(target) = state::endpoint_addr_from_parts(
			&policy,
			&endpoint_id,
			&decoded.direct_addrs,
			&decoded.relay_urls,
		) else {
			return Err(CoreError::InvalidPairTicket {
				reason: "pair ticket endpoint id is invalid".to_owned(),
			});
		};
		let observed_addrs = if decoded.direct_addrs.is_empty() && decoded.relay_urls.is_empty() {
			None
		} else {
			Some(PeerAddrs {
				relay_url: decoded.relay_urls.first().cloned(),
				direct_addrs: decoded.direct_addrs.clone(),
				observed_ms: now,
			})
		};
		match state {
			PairImportState::AlreadyTrusted => {
				let online = self
					.shared
					.sessions
					.lock()
					.get(&endpoint_id)
					.is_some_and(|session| session.is_trusted());
				if !online {
					let _ = spawn_control_dial(
						&self.shared,
						&endpoint_id,
						target,
						None,
						observed_addrs,
						true,
					);
				}
			}
			PairImportState::AlreadyPending => {}
			PairImportState::RePairingRevoked | PairImportState::Dialing => {
				if state == PairImportState::RePairingRevoked {
					self.shared
						.re_pair_allowlist
						.lock()
						.insert(endpoint_id.clone(), decoded.expires_at_ms);
				}
				if !spawn_control_dial(
					&self.shared,
					&endpoint_id,
					target,
					Some(decoded.nonce),
					observed_addrs,
					true,
				) {
					return Err(CoreError::NetworkUnavailable);
				}
			}
		}
		Ok(PairImportOutcome {
			endpoint_id,
			expires_ms: decoded.expires_at_ms,
			state,
		})
	}
}
