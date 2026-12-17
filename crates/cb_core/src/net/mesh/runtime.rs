//! Endpoint/Router binding, managed reconnect loop and expired pending-trust pruning.

use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::{presets, PortmapperConfig};
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey};
use tokio_util::sync::CancellationToken;

use super::blob_channel::BlobHandler;
use super::ctrl_session::{self, CtrlHandler};
use super::session::{live_snapshot, CtrlSession};
use super::state::{self, ActiveEndpoint, MeshShared};
use crate::api::error::CoreError;
use crate::api::events::{CoreEvent, LogLevel};
use crate::api::types::PeerAddrs;
use crate::domain::peers::{tx_get_peer, tx_list_trusted_peers_for_reconnect};
use crate::net::protocol::close_code;
use crate::net::protocol::{ALPN_BLOB, ALPN_CTRL};
use crate::policy::types::{NetworkPolicy, RelayConfig};
use crate::runtime::tasks;
use crate::util::time::now_ms;

pub(crate) async fn bind_endpoint(
	shared: &Arc<MeshShared>,
	policy: NetworkPolicy,
	generation: u64,
	reconnect_cancel: CancellationToken,
) -> Result<ActiveEndpoint, CoreError> {
	let seed: &[u8; 32] = &shared.device_seed;
	let secret = SecretKey::from_bytes(seed);
	let mut builder = Endpoint::builder(presets::Minimal).secret_key(secret);
	let relay_mode = match &policy.relay {
		RelayConfig::Disabled => RelayMode::Disabled,
		RelayConfig::Default => RelayMode::Default,
		RelayConfig::Custom { urls } => {
			let map = iroh::RelayMap::try_from_iter(urls.iter().map(String::as_str)).map_err(
				|error| {
					state::invalid_argument(&format!(
						"invalid relay URL in network policy: {error}"
					))
				},
			)?;
			RelayMode::Custom(map)
		}
	};
	if loopback_only_from_env() {
		builder = builder
			.clear_ip_transports()
			.bind_addr(SocketAddr::from(([127, 0, 0, 1], 0)))
			.map_err(|error| {
				shared.log(LogLevel::Warn, &format!("bind loopback failed: {error}"));
				CoreError::NetworkUnavailable
			})?
			.portmapper_config(PortmapperConfig::Disabled)
			.relay_mode(RelayMode::Disabled);
	} else {
		builder = builder.relay_mode(relay_mode);
		if policy.mdns_enabled {
			builder =
				builder.address_lookup(iroh_mdns_address_lookup::MdnsAddressLookup::builder());
		}
	}
	let endpoint = match builder.bind().await {
		Ok(endpoint) => endpoint,
		Err(error) => {
			shared.log(LogLevel::Warn, &format!("bind endpoint failed: {error}"));
			return Err(CoreError::NetworkUnavailable);
		}
	};
	let weak = Arc::downgrade(shared);
	let router = Router::builder(endpoint.clone())
		.accept(
			ALPN_CTRL,
			CtrlHandler {
				shared: weak.clone(),
			},
		)
		.accept(ALPN_BLOB, BlobHandler { shared: weak })
		.spawn();
	Ok(ActiveEndpoint {
		endpoint,
		router,
		generation,
		reconnect_cancel,
	})
}

pub(crate) fn spawn_control_dial(
	shared: &Arc<MeshShared>,
	endpoint_id: &str,
	target: EndpointAddr,
	pair_ticket_nonce: Option<[u8; 32]>,
	observed_addrs: Option<PeerAddrs>,
	track_backoff: bool,
) -> bool {
	let (endpoint, generation, cancel) = {
		let slot = shared.endpoint_slot.lock();
		let Some(active) = slot.as_ref() else {
			return false;
		};
		(
			active.endpoint.clone(),
			active.generation,
			active.reconnect_cancel.clone(),
		)
	};
	if !shared.dialing.lock().insert(endpoint_id.to_owned()) {
		return true;
	}
	let shared_c = Arc::clone(shared);
	let id = endpoint_id.to_owned();
	drop(shared.tasks.spawn(async move {
		let success = ctrl_session::run_outbound(
			Arc::clone(&shared_c),
			endpoint,
			target,
			pair_ticket_nonce,
			observed_addrs,
			generation,
			cancel,
		)
		.await;
		if track_backoff {
			if success {
				state::note_dial_success(&shared_c, &id);
			} else {
				state::note_dial_failure(&shared_c, &id);
			}
		}
		shared_c.dialing.lock().remove(&id);
	}));
	true
}

fn prune_re_pair_allowlist(shared: &MeshShared) {
	let now = now_ms();
	shared
		.re_pair_allowlist
		.lock()
		.retain(|_, expires| *expires >= now);
}

async fn prune_expired_pending(shared: &Arc<MeshShared>) {
	let now = now_ms();
	let mut expired: Vec<(String, Arc<CtrlSession>)> = Vec::new();
	{
		let mut pending = shared.pending_approvals.lock();
		let ids: Vec<String> = pending
			.iter()
			.filter(|(_, entry)| entry.expires_ms <= now)
			.map(|(id, _)| id.clone())
			.collect();
		for id in ids {
			if let Some(entry) = pending.remove(&id) {
				expired.push((id, entry.session));
			}
		}
	}
	for (endpoint_id, session) in expired {
		session.terminate(Some(close_code::NORMAL)).await;
		state::remove_session_if_current(shared, &session);
		let shared_c = Arc::clone(shared);
		let id = endpoint_id.clone();
		let row =
			tasks::run_blocking(move || shared_c.state_db.run_read_tx(|tx| tx_get_peer(tx, &id)))
				.await;
		if let Ok(Some(row)) = row {
			let snapshot = live_snapshot(shared, &endpoint_id);
			let info = row.to_peer_info(false, snapshot.session_epoch, None);
			shared.emit_event(CoreEvent::PeerUpdated { peer: info });
		}
	}
}

pub(crate) async fn reconnect_loop(
	shared: Arc<MeshShared>,
	generation: u64,
	cancel: CancellationToken,
) {
	loop {
		if shared.is_shutdown()
			|| cancel.is_cancelled()
			|| shared.generation.load(Ordering::Acquire) != generation
		{
			break;
		}
		prune_expired_pending(&shared).await;
		prune_re_pair_allowlist(&shared);
		let shared_c = Arc::clone(&shared);
		let peers = tasks::run_blocking(move || {
			shared_c
				.state_db
				.run_read_tx(tx_list_trusted_peers_for_reconnect)
		})
		.await;
		if let Ok(rows) = peers {
			let now = now_ms();
			let policy = shared.network_policy.read().clone();
			for row in rows {
				if shared.is_shutdown()
					|| cancel.is_cancelled()
					|| shared.generation.load(Ordering::Acquire) != generation
				{
					break;
				}
				let endpoint_id = row.endpoint_id;
				let last_addrs = row.last_addrs;
				if shared
					.sessions
					.lock()
					.get(&endpoint_id)
					.is_some_and(|session| session.is_trusted())
				{
					continue;
				}
				if shared.dialing.lock().contains(&endpoint_id) {
					continue;
				}
				let allowed = {
					let mut states = shared.dial_state.lock();
					let entry = states.entry(endpoint_id.clone()).or_default();
					now >= entry.next_attempt_ms
				};
				if !allowed {
					continue;
				}
				let (direct, relays) = match &last_addrs {
					Some(addrs) => (
						addrs.direct_addrs.clone(),
						addrs.relay_url.clone().into_iter().collect::<Vec<_>>(),
					),
					None => (Vec::new(), Vec::new()),
				};
				let Some(target) =
					state::endpoint_addr_from_parts(&policy, &endpoint_id, &direct, &relays)
				else {
					continue;
				};
				let _ = spawn_control_dial(&shared, &endpoint_id, target, None, None, true);
			}
		}
		tokio::select! {
			_ = tokio::time::sleep(Duration::from_secs(1)) => {}
			_ = cancel.cancelled() => break,
			_ = shared.cancel.cancelled() => break,
		}
	}
}

fn loopback_only_from_env() -> bool {
	std::env::var_os("CB_TEST_LOOPBACK_ONLY")
		.and_then(|value| value.into_string().ok())
		.is_some_and(|value| {
			let trimmed = value.trim();
			trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
		})
}
