//! Device and pairing control plane on [`Core`] plus the `Weak<Core>` mesh
//! bridge (核心文档 §4.3.5/§4.3.6、§4.5.2).
//!
//! `CoreMeshBridge` stores only a `Weak<Core>` so the `Core <-> MeshManager`
//! pair never forms a reference cycle; the mesh calls back from network worker
//! threads and every callback is a short, lock-bounded read of live state.

use std::sync::{Arc, Weak};

use crate::api::core::Core;
use crate::api::error::CoreError;
use crate::api::events::{CoreEvent, LogLevel};
use crate::api::types::{
	PairImportOutcome, PairTicket, PeerInfo, PeerPage, PeerPolicyPatch, PeerQuery, SpaceInfo,
};
use crate::identity::space::{SpaceKey, DEFAULT_SPACE_ID};
use crate::net::mesh::MeshCallbacks;
use crate::net::protocol::pair_ticket::encode_pair_ticket;
use crate::policy::{NetworkPolicy, ProfilePolicy, RelayConfig};
use crate::sync::engine::{
	tx_converge_space_key, tx_list_spaces, SpaceConvergeOutcome, SpaceOfferInput,
};

/// `http://` Relay URLs are allowed only when the user configured one
/// explicitly in `network.relay`.
pub(super) fn allow_http_relay(policy: &NetworkPolicy) -> bool {
	matches!(
		&policy.relay,
		RelayConfig::Custom { urls } if urls.iter().any(|url| url.starts_with("http://"))
	)
}

/// `MeshCallbacks` implementation that borrows the owning [`Core`] weakly.
pub(super) struct CoreMeshBridge {
	core: Weak<Core>,
	canonical_account_uid: String,
	device_name: String,
}

impl CoreMeshBridge {
	pub(super) fn new(
		core: Weak<Core>,
		canonical_account_uid: String,
		device_name: String,
	) -> Self {
		Self {
			core,
			canonical_account_uid,
			device_name,
		}
	}

	fn core(&self) -> Result<Arc<Core>, CoreError> {
		self.core.upgrade().ok_or(CoreError::ShuttingDown)
	}
}

impl MeshCallbacks for CoreMeshBridge {
	fn emit_event(&self, event: CoreEvent) {
		if let Some(core) = self.core.upgrade() {
			core.emit_event(event);
		}
	}

	fn emit_log(&self, level: LogLevel, module: &str, message: &str) {
		if let Some(core) = self.core.upgrade() {
			core.emit_log_with_module(level, module, message);
		}
	}

	fn current_policy(&self) -> ProfilePolicy {
		self.core
			.upgrade()
			.map(|core| core.policy.read().clone())
			.unwrap_or_default()
	}

	fn current_space_key(&self, space_id: &str) -> Result<SpaceKey, CoreError> {
		let core = self.core()?;
		let guard = core.secrets.lock();
		let Some(secrets) = guard.as_ref() else {
			return Err(CoreError::ShuttingDown);
		};
		secrets.space_key(space_id)
	}

	fn adopt_space_key(&self, space_id: &str, new_key: SpaceKey) {
		if let Some(core) = self.core.upgrade() {
			let mut guard = core.secrets.lock();
			if let Some(secrets) = guard.as_mut() {
				secrets.replace_space_key(space_id, new_key);
			}
		}
	}

	fn converge_space_key_in_tx(
		&self,
		tx: &rusqlite::Transaction<'_>,
		offer: &SpaceOfferInput,
		now_ms: i64,
	) -> Result<SpaceConvergeOutcome, CoreError> {
		let core = self.core()?;
		let guard = core.secrets.lock();
		let Some(secrets) = guard.as_ref() else {
			return Err(CoreError::ShuttingDown);
		};
		let current = secrets.space_key(&offer.space_id)?;
		tx_converge_space_key(
			tx,
			offer,
			&current,
			&secrets.ark,
			&secrets.recovery_pub_key,
			now_ms,
		)
	}

	fn sign_pair_ticket(
		&self,
		direct_addrs: Vec<String>,
		relay_urls: Vec<String>,
		ttl_seconds: Option<u32>,
		now_ms: i64,
		allow_http_relay: bool,
	) -> Result<(PairTicket, [u8; 32]), CoreError> {
		let core = self.core()?;
		let guard = core.secrets.lock();
		let Some(secrets) = guard.as_ref() else {
			return Err(CoreError::ShuttingDown);
		};
		encode_pair_ticket(
			&secrets.device,
			direct_addrs,
			relay_urls,
			ttl_seconds,
			now_ms,
			allow_http_relay,
		)
	}

	fn account_key_epoch(&self) -> u64 {
		self.core
			.upgrade()
			.and_then(|core| {
				core.secrets
					.lock()
					.as_ref()
					.map(|secrets| secrets.account_key_epoch)
			})
			.unwrap_or(0)
	}

	fn canonical_account_uid(&self) -> &str {
		&self.canonical_account_uid
	}

	fn device_name(&self) -> &str {
		&self.device_name
	}

	fn is_shutting_down(&self) -> bool {
		match self.core.upgrade() {
			Some(core) => core.is_shutting_down(),
			None => true,
		}
	}
}

impl Core {
	/// Tell the mesh that a local OpLog op in the default space was committed.
	pub(super) fn notify_local_oplog_changed(&self) {
		let mesh = self.mesh.read().clone();
		if let Some(mesh) = mesh {
			mesh.notify_local_oplog_changed(DEFAULT_SPACE_ID);
		}
	}

	/// One keyset page of peers with live online/session/SAS overlays.
	pub async fn list_peers(&self, query: PeerQuery) -> Result<PeerPage, CoreError> {
		self.ensure_running()?;
		let state_db = Arc::clone(&self.state_db);
		let mesh = self.mesh.read().clone();
		crate::runtime::tasks::run_blocking(move || {
			state_db.run_read_tx(|tx| {
				crate::domain::peers::tx_list_peers_page(tx, &query, |endpoint_id| match &mesh {
					Some(mesh) => {
						let live = mesh.live_peer_snapshot(endpoint_id);
						(live.online, live.session_epoch, live.pending_sas)
					}
					None => (false, 0, None),
				})
			})
		})
		.await
	}

	/// Promote the live pending handshake whose SAS matches `sas`.
	pub async fn approve_peer(
		&self,
		endpoint_id: String,
		sas: String,
	) -> Result<PeerInfo, CoreError> {
		self.ensure_running()?;
		let mesh = self
			.mesh
			.read()
			.clone()
			.ok_or(CoreError::NetworkUnavailable)?;
		mesh.approve_peer(endpoint_id, sas).await
	}

	/// Revoke a known peer, closing its sessions and keeping the refusal fact.
	pub async fn revoke_peer(&self, endpoint_id: String) -> Result<PeerInfo, CoreError> {
		self.ensure_running()?;
		let mesh = self
			.mesh
			.read()
			.clone()
			.ok_or(CoreError::NetworkUnavailable)?;
		mesh.revoke_peer(endpoint_id).await
	}

	/// Patch `share_to`/`accept_from` for one non-revoked peer.
	pub async fn set_peer_policy(
		&self,
		endpoint_id: String,
		patch: PeerPolicyPatch,
	) -> Result<PeerInfo, CoreError> {
		self.ensure_running()?;
		let mesh = self
			.mesh
			.read()
			.clone()
			.ok_or(CoreError::NetworkUnavailable)?;
		mesh.set_peer_policy(endpoint_id, patch).await
	}

	/// Sign a short-lived `cb-pair://` ticket for this Endpoint.
	pub async fn export_pair_ticket(
		&self,
		ttl_seconds: Option<u32>,
	) -> Result<PairTicket, CoreError> {
		self.ensure_running()?;
		let mesh = self
			.mesh
			.read()
			.clone()
			.ok_or(CoreError::NetworkUnavailable)?;
		mesh.export_pair_ticket(ttl_seconds).await
	}

	/// Verify and import a `cb-pair://` ticket, then start dialing its issuer.
	pub async fn import_pair_ticket(&self, uri: String) -> Result<PairImportOutcome, CoreError> {
		self.ensure_running()?;
		let mesh = self
			.mesh
			.read()
			.clone()
			.ok_or(CoreError::NetworkUnavailable)?;
		mesh.import_pair_ticket(uri).await
	}

	/// List every space in `state.db` for the control plane.
	pub async fn list_spaces(&self) -> Result<Vec<SpaceInfo>, CoreError> {
		self.ensure_running()?;
		let state_db = Arc::clone(&self.state_db);
		crate::runtime::tasks::run_blocking(move || state_db.run_read_tx(tx_list_spaces)).await
	}
}
