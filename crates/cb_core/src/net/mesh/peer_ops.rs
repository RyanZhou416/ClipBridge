//! Peer trust/policy mutations and the clipboard blob fetch entry point.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use subtle::ConstantTimeEq;

use super::state;
use super::sync_session;
use super::task_session;
use super::MeshManager;
use crate::api::clipboard_types::FetchFailureReason;
use crate::api::error::CoreError;
use crate::api::events::CoreEvent;
use crate::api::transfers::types::{
	CreateTransferTaskRequest, HostSignal, TransferControlAction, TransferTask,
};
use crate::api::types::{PeerInfo, PeerPolicyPatch, TrustState};
use crate::domain::peers::{tx_approve_peer, tx_revoke_peer, tx_set_peer_policy};
use crate::net::protocol::close_code;
use crate::runtime::tasks;
use crate::util::time::now_ms;

impl MeshManager {
	pub async fn approve_peer(
		&self,
		endpoint_id: String,
		sas: String,
	) -> Result<PeerInfo, CoreError> {
		if self.shared.is_shutdown() {
			return Err(CoreError::ShuttingDown);
		}
		let now = now_ms();
		let (session, expired, sas_matches) = {
			let pending = self.shared.pending_approvals.lock();
			let Some(entry) = pending.get(&endpoint_id) else {
				return Err(CoreError::PeerNotPending { endpoint_id });
			};
			(
				Arc::clone(&entry.session),
				entry.expires_ms <= now,
				bool::from(entry.sas.as_bytes().ct_eq(sas.as_bytes())),
			)
		};
		if expired {
			self.shared.pending_approvals.lock().remove(&endpoint_id);
			return Err(CoreError::PeerNotPending { endpoint_id });
		}
		if !sas_matches {
			return Err(CoreError::SasMismatch);
		}
		let current = self
			.shared
			.sessions
			.lock()
			.get(&endpoint_id)
			.is_some_and(|candidate| Arc::ptr_eq(candidate, &session));
		if !current || session.closed.is_cancelled() {
			state::remove_pending_if(&self.shared, &session);
			return Err(CoreError::PeerNotPending { endpoint_id });
		}
		let policy = self.shared.callbacks.current_policy();
		let default_share = policy.peers.default_share_to;
		let default_accept = policy.peers.default_accept_from;
		let shared_c = Arc::clone(&self.shared);
		let id = endpoint_id.clone();
		let device_name = session.peer_device_name.clone();
		let row = tasks::run_blocking(move || {
			shared_c.state_db.run_write_tx(move |tx| {
				tx_approve_peer(
					tx,
					&id,
					&device_name,
					None,
					default_share,
					default_accept,
					now,
				)
			})
		})
		.await?;
		session.trusted.store(true, Ordering::Release);
		session.share_to.store(row.share_to, Ordering::Release);
		session
			.accept_from
			.store(row.accept_from, Ordering::Release);
		state::remove_pending_if(&self.shared, &session);
		let epoch = session.epoch();
		let info = row.to_peer_info(true, epoch, None);
		self.shared
			.emit_event(CoreEvent::PeerUpdated { peer: info.clone() });
		self.shared.emit_event(CoreEvent::PeerPresenceChanged {
			endpoint_id: endpoint_id.clone(),
			online: true,
			session_epoch: epoch,
		});
		sync_session::on_trusted(&self.shared, &session).await;
		task_session::on_peer_trusted(&self.shared, &session).await;
		Ok(info)
	}

	pub async fn revoke_peer(&self, endpoint_id: String) -> Result<PeerInfo, CoreError> {
		if self.shared.is_shutdown() {
			return Err(CoreError::ShuttingDown);
		}
		let now = now_ms();
		let shared_c = Arc::clone(&self.shared);
		let id = endpoint_id.clone();
		let row = tasks::run_blocking(move || {
			shared_c
				.state_db
				.run_write_tx(move |tx| tx_revoke_peer(tx, &id, now))
		})
		.await?;
		self.shared.re_pair_allowlist.lock().remove(&endpoint_id);
		let session = self.shared.sessions.lock().get(&endpoint_id).cloned();
		if let Some(session) = session {
			let was_trusted = session.is_trusted();
			session.trusted.store(false, Ordering::Release);
			state::remove_pending_if(&self.shared, &session);
			let removed = state::remove_session_if_current(&self.shared, &session);
			if removed && was_trusted && !self.shared.is_shutdown() {
				self.shared.emit_event(CoreEvent::PeerPresenceChanged {
					endpoint_id: endpoint_id.clone(),
					online: false,
					session_epoch: session.epoch(),
				});
			}
			session.send_close(close_code::TRUST_REVOKED).await;
		}
		let snapshot = super::session::live_snapshot(&self.shared, &endpoint_id);
		let info = row.to_peer_info(
			snapshot.online,
			snapshot.session_epoch,
			snapshot.pending_sas,
		);
		self.shared
			.emit_event(CoreEvent::PeerUpdated { peer: info.clone() });
		Ok(info)
	}

	pub async fn set_peer_policy(
		&self,
		endpoint_id: String,
		patch: PeerPolicyPatch,
	) -> Result<PeerInfo, CoreError> {
		if self.shared.is_shutdown() {
			return Err(CoreError::ShuttingDown);
		}
		let now = now_ms();
		let shared_c = Arc::clone(&self.shared);
		let id = endpoint_id.clone();
		let row = tasks::run_blocking(move || {
			shared_c
				.state_db
				.run_write_tx(move |tx| tx_set_peer_policy(tx, &id, &patch, now))
		})
		.await?;
		let session = self.shared.sessions.lock().get(&endpoint_id).cloned();
		if let Some(session) = &session {
			session.share_to.store(row.share_to, Ordering::Release);
			session
				.accept_from
				.store(row.accept_from, Ordering::Release);
		}
		let snapshot = super::session::live_snapshot(&self.shared, &endpoint_id);
		let info = row.to_peer_info(
			snapshot.online,
			snapshot.session_epoch,
			snapshot.pending_sas,
		);
		self.shared
			.emit_event(CoreEvent::PeerUpdated { peer: info.clone() });
		let push_session = if row.trust_state == TrustState::Trusted && row.share_to {
			session.filter(|session| session.is_trusted())
		} else {
			None
		};
		if let Some(session) = push_session {
			let shared_c = Arc::clone(&self.shared);
			drop(self.shared.tasks.spawn(async move {
				sync_session::push_local_change(&shared_c, &session).await;
			}));
		}
		Ok(info)
	}

	pub async fn fetch_clipboard_blob(
		&self,
		item_id: String,
		blake3_hex: String,
		expected_size_bytes: u64,
		cancel_check: Arc<dyn Fn() -> bool + Send + Sync>,
	) -> Result<(), (FetchFailureReason, String)> {
		if self.shared.is_shutdown() {
			return Err((
				FetchFailureReason::Offline,
				"mesh is shutting down".to_owned(),
			));
		}
		super::blob_channel::fetch_clipboard_blob(
			Arc::clone(&self.shared),
			item_id,
			blake3_hex,
			expected_size_bytes,
			cancel_check,
		)
		.await
	}

	pub async fn create_transfer_task(
		&self,
		req: CreateTransferTaskRequest,
	) -> Result<String, CoreError> {
		task_session::create_transfer_task(&self.shared, req).await
	}

	pub async fn control_transfer_task(
		&self,
		task_id: String,
		action: TransferControlAction,
	) -> Result<TransferTask, CoreError> {
		task_session::control_transfer_task(&self.shared, task_id, action).await
	}

	pub fn on_host_signal(&self, signal: HostSignal) {
		task_session::on_host_signal(&self.shared, signal);
	}
}
