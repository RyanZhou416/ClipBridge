//! SpaceKey offer/ack convergence for the `"default"` space (§3.4.4, §3.4.8).

use std::sync::atomic::Ordering;
use std::sync::Arc;

use subtle::ConstantTimeEq;

use super::super::session::CtrlSession;
use super::super::state::MeshShared;
use super::{to_wire_heads, SYNC_BATCH_BYTES};
use crate::api::events::{CoreEvent, LogLevel};
use crate::identity::space::DEFAULT_SPACE_ID;
use crate::net::protocol::error_code;
use crate::net::protocol::opaque::compute_space_key_ack_check;
use crate::net::protocol::wire::CtrlMessage;
use crate::net::protocol::CAP_OPLOG_VECTOR_SYNC;
use crate::runtime::budget::MAX_SYNC_BATCH_OPS;
use crate::runtime::tasks;
use crate::sync::engine::{
	tx_load_oplog_vector, tx_load_space_offer, tx_read_missing_oplog_batch, SpaceConvergeOutcome,
	SpaceOfferInput,
};
use crate::util::time::now_ms;

use super::to_wire_ops;

async fn send_offer(shared: &Arc<MeshShared>, session: &Arc<CtrlSession>, resend: bool) -> bool {
	if !session.is_trusted() || session.capabilities & CAP_OPLOG_VECTOR_SYNC == 0 {
		return false;
	}
	let shared_c = Arc::clone(shared);
	let loaded = tasks::run_blocking(move || {
		shared_c
			.state_db
			.run_read_tx(|tx| tx_load_space_offer(tx, DEFAULT_SPACE_ID))
	})
	.await;
	let offer = match loaded {
		Ok(offer) => offer,
		_ => {
			shared.log(LogLevel::Warn, "load space offer failed");
			return false;
		}
	};
	let message = CtrlMessage::SpaceKeyOffer {
		space_id: offer.space_id,
		space_key_id: offer.space_key_id,
		space_epoch: offer.space_epoch,
		created_ms: offer.created_ms,
		wrapped_by_account: offer.wrapped_by_account,
	};
	match session.send_message(message).await {
		Ok(()) => {
			let mut state = session.sync.lock();
			state.offer_sent = true;
			state.last_offer_ms = now_ms();
			if resend {
				state.offer_resends = state.offer_resends.saturating_add(1);
			}
			true
		}
		Err(_) => false,
	}
}

async fn ensure_offer(shared: &Arc<MeshShared>, session: &Arc<CtrlSession>) {
	let action = {
		let state = session.sync.lock();
		if !state.offer_sent {
			1
		} else if !state.offer_acked && state.offer_resends < 5 {
			let backoff = 1000i64 << state.offer_resends.min(4);
			if now_ms().saturating_sub(state.last_offer_ms) >= backoff {
				2
			} else {
				0
			}
		} else {
			0
		}
	};
	match action {
		1 => {
			let _ = send_offer(shared, session, false).await;
		}
		2 => {
			let _ = send_offer(shared, session, true).await;
		}
		_ => {}
	}
}

/// Periodic retry hook: resend our current SpaceKey offer with backoff while it
/// has not yet been acknowledged by the peer.
pub(crate) async fn tick_offer(shared: &Arc<MeshShared>, session: &Arc<CtrlSession>) {
	if !session.is_trusted() || session.capabilities & CAP_OPLOG_VECTOR_SYNC == 0 {
		return;
	}
	if !session.sync.lock().offer_acked {
		ensure_offer(shared, session).await;
	}
}

pub(super) async fn send_vector(shared: &Arc<MeshShared>, session: &Arc<CtrlSession>) -> bool {
	if !session.is_trusted()
		|| session.capabilities & CAP_OPLOG_VECTOR_SYNC == 0
		|| !session.sync.lock().key_ready
	{
		return false;
	}
	let shared_c = Arc::clone(shared);
	let loaded = tasks::run_blocking(move || {
		shared_c
			.state_db
			.run_read_tx(|tx| tx_load_oplog_vector(tx, DEFAULT_SPACE_ID))
	})
	.await;
	let heads = match loaded {
		Ok(heads) => heads,
		_ => return false,
	};
	let message = CtrlMessage::OpLogVector {
		space_id: DEFAULT_SPACE_ID.to_owned(),
		heads: to_wire_heads(&heads),
	};
	match session.send_message(message).await {
		Ok(()) => {
			session.sync.lock().vector_sent = true;
			true
		}
		Err(_) => false,
	}
}

pub(super) async fn send_batch(shared: &Arc<MeshShared>, session: &Arc<CtrlSession>) -> bool {
	if !session.is_trusted() || !session.share_to.load(Ordering::Acquire) {
		return false;
	}
	let (key_ready, inflight, remote_heads) = {
		let state = session.sync.lock();
		(
			state.key_ready,
			state.batch_inflight,
			state.remote_heads.clone(),
		)
	};
	if !key_ready || inflight {
		return false;
	}
	let shared_c = Arc::clone(shared);
	let loaded = tasks::run_blocking(move || {
		shared_c.state_db.run_read_tx(|tx| {
			tx_read_missing_oplog_batch(
				tx,
				DEFAULT_SPACE_ID,
				&remote_heads,
				MAX_SYNC_BATCH_OPS,
				SYNC_BATCH_BYTES,
			)
		})
	})
	.await;
	let ops = match loaded {
		Ok(ops) => ops,
		_ => {
			shared.log(LogLevel::Warn, "load missing oplog batch failed");
			return false;
		}
	};
	if ops.is_empty() {
		return false;
	}
	let Ok(key) = shared.callbacks.current_space_key(DEFAULT_SPACE_ID) else {
		shared.log(
			LogLevel::Warn,
			"current space key unavailable for oplog batch",
		);
		return false;
	};
	let message = CtrlMessage::OpLogBatch {
		space_id: DEFAULT_SPACE_ID.to_owned(),
		space_key_id: key.key_id(),
		ops: to_wire_ops(ops),
	};
	match session.send_message(message).await {
		Ok(()) => {
			session.sync.lock().batch_inflight = true;
			true
		}
		Err(_) => false,
	}
}

async fn mark_converged(shared: &Arc<MeshShared>, session: &Arc<CtrlSession>) {
	{
		let mut state = session.sync.lock();
		if state.key_ready {
			return;
		}
		state.key_ready = true;
	}
	let _ = send_vector(shared, session).await;
	let _ = send_batch(shared, session).await;
}

async fn try_mark_ready(shared: &Arc<MeshShared>, session: &Arc<CtrlSession>) {
	let ready = {
		let state = session.sync.lock();
		!state.key_ready
			&& state.offer_sent
			&& state.offer_acked
			&& state.peer_offer_received
			&& state.peer_offer_acked
	};
	if ready {
		mark_converged(shared, session).await;
	}
}

/// Called whenever a session becomes `Trusted`: immediately offer the local
/// SpaceKey so the peer can converge.
pub(crate) async fn on_trusted(shared: &Arc<MeshShared>, session: &Arc<CtrlSession>) {
	if session.capabilities & CAP_OPLOG_VECTOR_SYNC == 0 {
		return;
	}
	let already_sent = session.sync.lock().offer_sent;
	if !already_sent {
		let _ = send_offer(shared, session, false).await;
	}
	try_mark_ready(shared, session).await;
}

/// Push the latest vector and any missing batch to one converged, sharing peer.
pub(crate) async fn push_local_change(shared: &Arc<MeshShared>, session: &Arc<CtrlSession>) {
	if !session.is_trusted()
		|| !session.share_to.load(Ordering::Acquire)
		|| !session.sync.lock().key_ready
	{
		return;
	}
	let _ = send_vector(shared, session).await;
	let _ = send_batch(shared, session).await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_space_key_offer(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	message_id: u64,
	space_id: String,
	space_key_id: [u8; 16],
	space_epoch: u64,
	created_ms: u64,
	wrapped_by_account: Vec<u8>,
) {
	if space_id != DEFAULT_SPACE_ID
		|| !session.is_trusted()
		|| session.capabilities & CAP_OPLOG_VECTOR_SYNC == 0
	{
		return;
	}
	let offer = SpaceOfferInput {
		space_id: space_id.clone(),
		space_key_id,
		space_epoch,
		created_ms,
		wrapped_by_account,
	};
	let now = now_ms();
	let shared_c = Arc::clone(shared);
	let outcome = tasks::run_blocking(move || {
		let callbacks = Arc::clone(&shared_c.callbacks);
		shared_c
			.state_db
			.run_write_tx(move |tx| callbacks.converge_space_key_in_tx(tx, &offer, now))
	})
	.await;
	let mut accepted = false;
	let mut code = None;
	let mut key_check = None;
	match outcome {
		Ok(SpaceConvergeOutcome::Adopted {
			new_space_key,
			space_info,
			..
		}) => {
			key_check = Some(compute_space_key_ack_check(
				new_space_key.as_bytes(),
				&space_id,
				space_epoch,
				&space_key_id,
			));
			shared
				.callbacks
				.adopt_space_key(DEFAULT_SPACE_ID, new_space_key);
			shared.emit_event(CoreEvent::SpacesUpdated {
				spaces: vec![space_info],
			});
			accepted = true;
		}
		Ok(SpaceConvergeOutcome::AlreadyMatching { .. }) => {
			match shared.callbacks.current_space_key(DEFAULT_SPACE_ID) {
				Ok(key) => {
					key_check = Some(compute_space_key_ack_check(
						key.as_bytes(),
						&space_id,
						space_epoch,
						&space_key_id,
					));
					accepted = true;
				}
				Err(_) => code = Some(error_code::SPACE_KEY_UNWRAP_FAILED),
			}
		}
		Ok(SpaceConvergeOutcome::LocalNewer { .. }) => {
			code = Some(error_code::SPACE_KEY_NOT_NEWER);
		}
		Ok(SpaceConvergeOutcome::UnwrapFailed) => {
			code = Some(error_code::SPACE_KEY_UNWRAP_FAILED);
		}
		Ok(SpaceConvergeOutcome::KeyIdMismatch) => {
			code = Some(error_code::SPACE_KEY_ID_MISMATCH);
		}
		_ => {
			shared.log(LogLevel::Warn, "converge space key failed");
			code = Some(error_code::INTERNAL);
		}
	}
	let ack = CtrlMessage::SpaceKeyAck {
		space_id: space_id.clone(),
		space_key_id,
		space_epoch,
		accepted,
		code,
		key_check,
	};
	let _ = session.send_message_with_re(Some(message_id), ack).await;
	{
		let mut state = session.sync.lock();
		state.peer_offer_received = true;
		state.peer_offer_acked = true;
	}
	ensure_offer(shared, session).await;
	if !session.sync.lock().key_ready {
		try_mark_ready(shared, session).await;
	}
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_space_key_ack(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	space_id: String,
	space_key_id: [u8; 16],
	space_epoch: u64,
	accepted: bool,
	code: Option<u32>,
	key_check: Option<[u8; 32]>,
) {
	if space_id != DEFAULT_SPACE_ID
		|| !session.is_trusted()
		|| session.capabilities & CAP_OPLOG_VECTOR_SYNC == 0
	{
		return;
	}
	if accepted {
		let Ok(key) = shared.callbacks.current_space_key(DEFAULT_SPACE_ID) else {
			return;
		};
		if key.key_id() != space_key_id {
			return;
		}
		let Some(check) = key_check else {
			return;
		};
		let expected =
			compute_space_key_ack_check(key.as_bytes(), &space_id, space_epoch, &space_key_id);
		if !bool::from(expected[..].ct_eq(&check[..])) {
			shared.log(LogLevel::Warn, "SpaceKeyAck key_check mismatch");
			return;
		}
		session.sync.lock().offer_acked = true;
		mark_converged(shared, session).await;
	} else {
		let Some(code) = code else {
			return;
		};
		if !matches!(
			code,
			error_code::SPACE_KEY_NOT_NEWER
				| error_code::SPACE_KEY_UNWRAP_FAILED
				| error_code::SPACE_KEY_ID_MISMATCH
		) {
			return;
		}
		session.sync.lock().offer_acked = true;
		try_mark_ready(shared, session).await;
	}
}
