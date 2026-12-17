//! Incoming OpLog vector/batch accounting and atomic batch application (§3.4.8).

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::{params, OptionalExtension};

use super::super::session::CtrlSession;
use super::super::state::MeshShared;
use super::space::{send_batch, send_vector};
use super::{to_sync_heads, to_sync_ops, to_wire_heads};
use crate::api::clipboard_types::HistoryItem;
use crate::api::error::CoreError;
use crate::api::events::{CoreEvent, LogLevel};
use crate::api::types::SyncPeerState;
use crate::identity::space::{SpaceKey, DEFAULT_SPACE_ID};
use crate::net::protocol::error_code;
use crate::net::protocol::wire::{CtrlMessage, WireOpEntry, WireVectorHead};
use crate::net::protocol::CAP_OPLOG_VECTOR_SYNC;
use crate::runtime::tasks;
use crate::store::clipboard_read::tx_get_item;
use crate::sync::codec::{decode_op_body, ENTITY_ITEM_DELETE, ENTITY_ITEM_PIN, ENTITY_ITEM_UPSERT};
use crate::sync::engine::{tx_apply_oplog_batch, BatchApplyOutcome, SyncOpEntry, SyncVectorHead};
use crate::sync::oplog::{decrypt_oplog_payload, OpAadMeta};
use crate::util::hash::bytes_to_hex;
use crate::util::hlc::Hlc;
use crate::util::time::now_ms;

enum BatchEvent {
	Added(HistoryItem),
	Updated(HistoryItem),
	Deleted {
		item_id: String,
		hlc_ts_ms: i64,
		hlc_counter: u32,
	},
}

enum BatchOutcome {
	Applied {
		heads: Vec<SyncVectorHead>,
		events: Vec<BatchEvent>,
	},
	Gap {
		heads: Vec<SyncVectorHead>,
	},
	DecryptFailed {
		heads: Vec<SyncVectorHead>,
	},
	ApplyFailed {
		heads: Vec<SyncVectorHead>,
		reason: String,
	},
}

pub(crate) async fn handle_oplog_vector(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	space_id: String,
	heads: Vec<WireVectorHead>,
) {
	if space_id != DEFAULT_SPACE_ID
		|| !session.is_trusted()
		|| session.capabilities & CAP_OPLOG_VECTOR_SYNC == 0
	{
		return;
	}
	let remote_heads = to_sync_heads(&heads);
	{
		session.sync.lock().remote_heads = remote_heads;
	}
	if !session.sync.lock().vector_sent {
		let _ = send_vector(shared, session).await;
	}
	let _ = send_batch(shared, session).await;
}

pub(crate) async fn handle_oplog_ack(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	space_id: String,
	status: u8,
	heads: Vec<WireVectorHead>,
	code: Option<u32>,
) {
	if space_id != DEFAULT_SPACE_ID || !session.is_trusted() {
		return;
	}
	let remote_heads = to_sync_heads(&heads);
	match status {
		0 => {
			{
				let mut state = session.sync.lock();
				state.batch_inflight = false;
				state.remote_heads = remote_heads;
				state.gap_retries = 0;
			}
			let _ = send_batch(shared, session).await;
		}
		1 => {
			let retry = {
				let mut state = session.sync.lock();
				state.batch_inflight = false;
				state.remote_heads = remote_heads;
				state.gap_retries = state.gap_retries.saturating_add(1);
				state.gap_retries <= 5
			};
			if retry {
				tokio::time::sleep(Duration::from_millis(200)).await;
				let _ = send_batch(shared, session).await;
			} else {
				shared.log(LogLevel::Warn, "oplog gap retry limit reached");
			}
		}
		_ => {
			session.sync.lock().batch_inflight = false;
			let _ = code;
			shared.log(LogLevel::Warn, "peer rejected oplog batch");
		}
	}
}

async fn send_ack(
	session: &Arc<CtrlSession>,
	message_id: u64,
	status: u8,
	heads: &[SyncVectorHead],
	code: Option<u32>,
) {
	let message = CtrlMessage::OpLogAck {
		space_id: DEFAULT_SPACE_ID.to_owned(),
		status,
		heads: to_wire_heads(heads),
		code,
	};
	let _ = session
		.send_message_with_re(Some(message_id), message)
		.await;
}

fn emit_sync(shared: &MeshShared, session: &CtrlSession, state: SyncPeerState) {
	shared.emit_event(CoreEvent::SyncUpdated {
		space_id: DEFAULT_SPACE_ID.to_owned(),
		peer_endpoint_id: session.endpoint_id.clone(),
		state,
		last_sync_ms: now_ms(),
	});
}

pub(crate) async fn handle_oplog_batch(
	shared: &Arc<MeshShared>,
	session: &Arc<CtrlSession>,
	message_id: u64,
	space_id: String,
	space_key_id: [u8; 16],
	ops: Vec<WireOpEntry>,
) {
	if !session.is_trusted() {
		if session
			.not_trusted_sent
			.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
			.is_ok()
		{
			let message = CtrlMessage::Error {
				code: error_code::NOT_TRUSTED,
				message: None,
			};
			let _ = session
				.send_message_with_re(Some(message_id), message)
				.await;
		}
		return;
	}
	if space_id != DEFAULT_SPACE_ID || session.capabilities & CAP_OPLOG_VECTOR_SYNC == 0 {
		let message = CtrlMessage::Error {
			code: error_code::BAD_MESSAGE,
			message: None,
		};
		let _ = session
			.send_message_with_re(Some(message_id), message)
			.await;
		return;
	}
	if !session.accept_from.load(Ordering::Acquire) {
		let message = CtrlMessage::Error {
			code: error_code::POLICY_DENIED,
			message: None,
		};
		let _ = session
			.send_message_with_re(Some(message_id), message)
			.await;
		return;
	}
	let Ok(key) = shared.callbacks.current_space_key(DEFAULT_SPACE_ID) else {
		let message = CtrlMessage::Error {
			code: error_code::SPACE_KEY_REQUIRED,
			message: None,
		};
		let _ = session
			.send_message_with_re(Some(message_id), message)
			.await;
		return;
	};
	if key.key_id() != space_key_id {
		let message = CtrlMessage::Error {
			code: error_code::SPACE_KEY_REQUIRED,
			message: None,
		};
		let _ = session
			.send_message_with_re(Some(message_id), message)
			.await;
		return;
	}
	let sync_ops = to_sync_ops(ops);
	let now = now_ms();
	let shared_c = Arc::clone(shared);
	let applied = tasks::run_blocking(move || {
		shared_c
			.state_db
			.run_write_tx(move |tx| apply_batch_in_tx(tx, &key, &sync_ops, now))
	})
	.await;
	match applied {
		Ok(BatchOutcome::Applied { heads, events }) => {
			for event in events {
				match event {
					BatchEvent::Added(item) => {
						shared.emit_event(CoreEvent::ItemAdded { item });
					}
					BatchEvent::Updated(item) => {
						shared.emit_event(CoreEvent::ItemUpdated { item });
					}
					BatchEvent::Deleted {
						item_id,
						hlc_ts_ms,
						hlc_counter,
					} => {
						shared.emit_event(CoreEvent::ItemDeleted {
							item_id,
							tombstone_hlc_ts_ms: hlc_ts_ms,
							tombstone_hlc_counter: hlc_counter,
						});
					}
				}
			}
			emit_sync(shared, session, SyncPeerState::Idle);
			send_ack(session, message_id, 0, &heads, None).await;
		}
		Ok(BatchOutcome::Gap { heads }) => {
			emit_sync(shared, session, SyncPeerState::Exchanging);
			send_ack(session, message_id, 1, &heads, Some(error_code::OPLOG_GAP)).await;
		}
		Ok(BatchOutcome::DecryptFailed { heads }) => {
			emit_sync(shared, session, SyncPeerState::Error);
			send_ack(
				session,
				message_id,
				2,
				&heads,
				Some(error_code::OPLOG_DECRYPT_FAILED),
			)
			.await;
		}
		Ok(BatchOutcome::ApplyFailed { heads, reason }) => {
			shared.log(
				LogLevel::Warn,
				&format!("oplog batch apply failed: {reason}"),
			);
			emit_sync(shared, session, SyncPeerState::Error);
			send_ack(
				session,
				message_id,
				2,
				&heads,
				Some(error_code::OPLOG_APPLY_FAILED),
			)
			.await;
		}
		_ => {
			shared.log(LogLevel::Warn, "oplog batch transaction failed");
			emit_sync(shared, session, SyncPeerState::Error);
			send_ack(session, message_id, 2, &[], Some(error_code::INTERNAL)).await;
		}
	}
}

fn apply_batch_in_tx(
	tx: &rusqlite::Transaction<'_>,
	key: &SpaceKey,
	ops: &[SyncOpEntry],
	now: i64,
) -> Result<BatchOutcome, CoreError> {
	let key_id = key.key_id();
	let mut pre: Vec<Option<(String, String, bool)>> = Vec::with_capacity(ops.len());
	for op in ops {
		let origin_hex = bytes_to_hex(&op.origin_id);
		let hlc = Hlc::new(op.hlc_ts_ms, op.hlc_counter);
		let meta = OpAadMeta {
			space_id: DEFAULT_SPACE_ID,
			space_key_id: key_id,
			origin_device_id: &origin_hex,
			origin_seq: op.seq,
			hlc,
		};
		let decoded = decrypt_oplog_payload(key, &meta, &op.ciphertext)
			.ok()
			.and_then(|plaintext| decode_op_body(&plaintext).ok());
		pre.push(match decoded {
			Some(envelope) => {
				let existed = tx
					.query_row(
						"SELECT 1 FROM clipboard_items WHERE item_id = ?1",
						params![envelope.entity_id.as_str()],
						|_| Ok(()),
					)
					.optional()
					.ok()
					.flatten()
					.is_some();
				Some((envelope.entity_type, envelope.entity_id, existed))
			}
			None => None,
		});
	}
	match tx_apply_oplog_batch(tx, DEFAULT_SPACE_ID, key, ops, now)? {
		BatchApplyOutcome::Applied {
			heads, outcomes, ..
		} => {
			let mut events = Vec::new();
			for (index, outcome) in outcomes.iter().enumerate() {
				if !outcome.applied {
					continue;
				}
				let Some(Some((entity_type, entity_id, existed))) = pre.get(index) else {
					continue;
				};
				if entity_type.as_str() == ENTITY_ITEM_DELETE {
					let op = &ops[index];
					events.push(BatchEvent::Deleted {
						item_id: entity_id.clone(),
						hlc_ts_ms: op.hlc_ts_ms,
						hlc_counter: op.hlc_counter,
					});
				} else if entity_type.as_str() == ENTITY_ITEM_UPSERT
					|| entity_type.as_str() == ENTITY_ITEM_PIN
				{
					let Some(item) = tx_get_item(tx, entity_id)? else {
						continue;
					};
					let event = if *existed {
						BatchEvent::Updated(item)
					} else {
						BatchEvent::Added(item)
					};
					events.push(event);
				}
			}
			Ok(BatchOutcome::Applied { heads, events })
		}
		BatchApplyOutcome::Gap { heads } => Ok(BatchOutcome::Gap { heads }),
		BatchApplyOutcome::DecryptFailed { heads } => Ok(BatchOutcome::DecryptFailed { heads }),
		BatchApplyOutcome::ApplyFailed { heads, reason } => {
			Ok(BatchOutcome::ApplyFailed { heads, reason })
		}
	}
}
