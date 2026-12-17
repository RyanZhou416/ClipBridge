//! The byte-level handshake state machine from Hello through trust admission.

use std::sync::Arc;

use iroh::endpoint::{Connection, RecvStream, SendStream};
use subtle::ConstantTimeEq;

use super::flow::{
	await_handshake, opaque_failure, send_handshake, take_id, HandshakeError, HandshakeKind,
};
use super::{CoreHandshake, HandshakeRole, PeerMeta, TicketProgress};
use crate::api::types::{PeerAddrs, TrustState};
use crate::domain::peers::{tx_get_peer, tx_record_authenticated_peer, PeerAuthOutcome};
use crate::net::mesh::session::{CandidatePriority, SessionKeys};
use crate::net::mesh::state::MeshShared;
use crate::net::protocol::close_code;
use crate::net::protocol::opaque::{
	compute_key_confirmation, derive_sas, is_opaque_client, ordered_transcript, verify_mac_ct,
	HandshakeKeys, OpaqueClientLogin, OpaqueServerLogin, ROLE_CLIENT, ROLE_SERVER,
};
use crate::net::protocol::wire::CtrlMessage;
use crate::net::protocol::{CAP_DEFAULT, PROTOCOL_VERSION};
use crate::policy::types::TrustPolicyMode;
use crate::runtime::tasks;
use crate::util::hash::{bytes_to_hex, hash_slices};
use crate::util::rng;
use crate::util::time::now_ms;

fn fresh_nonce() -> [u8; 32] {
	loop {
		let mut nonce = [0u8; 32];
		rng::fill_bytes(&mut nonce);
		if nonce != [0u8; 32] {
			return nonce;
		}
	}
}

fn ct_eq32(left: &[u8; 32], right: &[u8; 32]) -> bool {
	bool::from(left[..].ct_eq(&right[..]))
}

fn account_id_hash(account_uid: &str) -> [u8; 32] {
	hash_slices(&[b"cb-acct", account_uid.as_bytes()])
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handshake_core(
	shared: &Arc<MeshShared>,
	conn: &Connection,
	send: &mut SendStream,
	recv: &mut RecvStream,
	role: HandshakeRole,
	initiator_ticket_nonce: Option<[u8; 32]>,
	observed_addrs: Option<PeerAddrs>,
	progress: &mut TicketProgress,
	conn_token: u64,
) -> Result<CoreHandshake, HandshakeError> {
	let local_id = shared.local_id;
	let remote_id = *conn.remote_id().as_bytes();
	let remote_hex = bytes_to_hex(&remote_id);
	let mut tls_ekm = [0u8; 32];
	conn.export_keying_material(&mut tls_ekm, b"cb-ekm", &[])
		.map_err(|_| HandshakeError::transport())?;
	let peer_row = {
		let shared_c = Arc::clone(shared);
		let remote = remote_hex.clone();
		match tasks::run_blocking(move || {
			shared_c.state_db.run_read_tx(|tx| tx_get_peer(tx, &remote))
		})
		.await
		{
			Ok(row) => row,
			_ => return Err(HandshakeError::internal()),
		}
	};
	let local_trusted = matches!(&peer_row, Some(row) if row.trust_state == TrustState::Trusted);
	let local_epoch = shared.callbacks.account_key_epoch();
	let local_account_hash = account_id_hash(shared.callbacks.canonical_account_uid());
	let local_nonce = fresh_nonce();
	let local_name = shared.callbacks.device_name().to_owned();
	let local_caps = CAP_DEFAULT;
	let mut out_id = 1u64;
	let (remote_nonce, remote_caps, remote_name, remote_epoch) = match role {
		HandshakeRole::Initiator => {
			let hello_id = take_id(&mut out_id);
			send_handshake(
				send,
				hello_id,
				None,
				CtrlMessage::Hello {
					min_protocol_version: PROTOCOL_VERSION,
					max_protocol_version: PROTOCOL_VERSION,
					capabilities: local_caps,
					device_name: local_name,
					nonce: local_nonce,
					account_id_hash: local_account_hash,
					pair_ticket_nonce: initiator_ticket_nonce,
					account_key_epoch: local_trusted.then_some(local_epoch),
				},
			)
			.await?;
			let envelope = await_handshake(recv, HandshakeKind::HelloAck).await?;
			if envelope.re != Some(hello_id) {
				return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
			}
			let CtrlMessage::HelloAck {
				selected_version,
				capabilities,
				nonce,
				device_name,
				account_id_hash,
				account_key_epoch,
			} = envelope.msg
			else {
				return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
			};
			if selected_version != PROTOCOL_VERSION {
				return Err(HandshakeError::close(close_code::UNSUPPORTED_VERSION));
			}
			if capabilities & !local_caps != 0 {
				return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
			}
			if !ct_eq32(&account_id_hash, &local_account_hash) {
				return Err(HandshakeError::close(close_code::AUTH_ACCOUNT_MISMATCH));
			}
			if nonce == [0u8; 32] {
				return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
			}
			(nonce, capabilities, device_name, account_key_epoch)
		}
		HandshakeRole::Responder => {
			let envelope = await_handshake(recv, HandshakeKind::Hello).await?;
			let CtrlMessage::Hello {
				min_protocol_version,
				max_protocol_version,
				capabilities,
				device_name,
				nonce,
				account_id_hash,
				pair_ticket_nonce,
				account_key_epoch,
			} = envelope.msg
			else {
				return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
			};
			let low = min_protocol_version.max(PROTOCOL_VERSION);
			let high = max_protocol_version.min(PROTOCOL_VERSION);
			if low > high {
				return Err(HandshakeError::close(close_code::UNSUPPORTED_VERSION));
			}
			if !ct_eq32(&account_id_hash, &local_account_hash) {
				return Err(HandshakeError::close(close_code::AUTH_ACCOUNT_MISMATCH));
			}
			if nonce == [0u8; 32] {
				return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
			}
			if let Some(ticket_nonce) = pair_ticket_nonce {
				let reserved = {
					let mut registry = shared.pair_tickets.lock();
					registry.reserve(&ticket_nonce, conn_token, now_ms())
				};
				if let Err(code) = reserved {
					return Err(HandshakeError::close(code));
				}
				progress.reserved_nonce = Some(ticket_nonce);
			}
			let ack_id = take_id(&mut out_id);
			send_handshake(
				send,
				ack_id,
				Some(envelope.id),
				CtrlMessage::HelloAck {
					selected_version: PROTOCOL_VERSION,
					capabilities: local_caps & capabilities,
					nonce: local_nonce,
					device_name: local_name,
					account_id_hash: local_account_hash,
					account_key_epoch: local_trusted.then_some(local_epoch),
				},
			)
			.await?;
			(nonce, capabilities, device_name, account_key_epoch)
		}
	};
	let transcript =
		ordered_transcript(&local_id, &remote_id, &local_nonce, &remote_nonce, &tls_ekm);
	let local_is_client = is_opaque_client(&local_id, &remote_id);
	let material = shared.opaque_material.read().clone();
	let derived: HandshakeKeys = if local_is_client {
		let (login, ke1) = {
			let material_c = Arc::clone(&material);
			match tasks::run_blocking(move || OpaqueClientLogin::start(&material_c)).await {
				Ok(value) => value,
				_ => {
					return Err(opaque_failure(
						shared,
						local_trusted,
						local_epoch,
						remote_epoch,
						&remote_hex,
					));
				}
			}
		};
		let msg1_id = take_id(&mut out_id);
		progress.reached_opaque = true;
		send_handshake(send, msg1_id, None, CtrlMessage::OpaqueMsg1(ke1)).await?;
		let msg2_env = await_handshake(recv, HandshakeKind::OpaqueMsg2).await?;
		if msg2_env.re != Some(msg1_id) {
			return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
		}
		let CtrlMessage::OpaqueMsg2(ke2) = msg2_env.msg else {
			return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
		};
		let (msg3, keys) = {
			let material_c = Arc::clone(&material);
			match tasks::run_blocking(move || login.finish(&material_c, &ke2)).await {
				Ok(value) => value,
				_ => {
					return Err(opaque_failure(
						shared,
						local_trusted,
						local_epoch,
						remote_epoch,
						&remote_hex,
					));
				}
			}
		};
		let msg3_id = take_id(&mut out_id);
		send_handshake(
			send,
			msg3_id,
			Some(msg2_env.id),
			CtrlMessage::OpaqueMsg3(msg3),
		)
		.await?;
		let confirm_id = take_id(&mut out_id);
		let client_mac = compute_key_confirmation(&keys.bind_key, ROLE_CLIENT, &transcript);
		send_handshake(send, confirm_id, None, CtrlMessage::KeyConfirm(client_mac)).await?;
		let server_env = await_handshake(recv, HandshakeKind::KeyConfirm).await?;
		if server_env.re != Some(confirm_id) {
			return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
		}
		let CtrlMessage::KeyConfirm(server_mac) = server_env.msg else {
			return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
		};
		let expected = compute_key_confirmation(&keys.bind_key, ROLE_SERVER, &transcript);
		if !verify_mac_ct(&expected, &server_mac) {
			return Err(HandshakeError::close(close_code::KEY_CONFIRM_FAILED));
		}
		keys
	} else {
		let msg1_env = await_handshake(recv, HandshakeKind::OpaqueMsg1).await?;
		let CtrlMessage::OpaqueMsg1(ke1) = msg1_env.msg else {
			return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
		};
		progress.reached_opaque = true;
		let (login, ke2) = {
			let material_c = Arc::clone(&material);
			match tasks::run_blocking(move || OpaqueServerLogin::start(&material_c, &ke1)).await {
				Ok(value) => value,
				_ => {
					return Err(opaque_failure(
						shared,
						local_trusted,
						local_epoch,
						remote_epoch,
						&remote_hex,
					));
				}
			}
		};
		let msg2_id = take_id(&mut out_id);
		send_handshake(
			send,
			msg2_id,
			Some(msg1_env.id),
			CtrlMessage::OpaqueMsg2(ke2),
		)
		.await?;
		let msg3_env = await_handshake(recv, HandshakeKind::OpaqueMsg3).await?;
		if msg3_env.re != Some(msg2_id) {
			return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
		}
		let CtrlMessage::OpaqueMsg3(ke3) = msg3_env.msg else {
			return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
		};
		let keys = match tasks::run_blocking(move || login.finish(&ke3)).await {
			Ok(value) => value,
			_ => {
				return Err(opaque_failure(
					shared,
					local_trusted,
					local_epoch,
					remote_epoch,
					&remote_hex,
				));
			}
		};
		let client_env = await_handshake(recv, HandshakeKind::KeyConfirm).await?;
		let CtrlMessage::KeyConfirm(client_mac) = client_env.msg else {
			return Err(HandshakeError::close(close_code::PROTOCOL_ERROR));
		};
		let expected = compute_key_confirmation(&keys.bind_key, ROLE_CLIENT, &transcript);
		if !verify_mac_ct(&expected, &client_mac) {
			return Err(HandshakeError::close(close_code::KEY_CONFIRM_FAILED));
		}
		let server_mac = compute_key_confirmation(&keys.bind_key, ROLE_SERVER, &transcript);
		let confirm_id = take_id(&mut out_id);
		send_handshake(
			send,
			confirm_id,
			Some(client_env.id),
			CtrlMessage::KeyConfirm(server_mac),
		)
		.await?;
		keys
	};
	let sas = derive_sas(&derived.bind_key, &transcript);
	let local_role_tag = if local_is_client {
		ROLE_CLIENT
	} else {
		ROLE_SERVER
	};
	let remote_role_tag = if local_is_client {
		ROLE_SERVER
	} else {
		ROLE_CLIENT
	};
	let (low_id, high_id) = if local_id < remote_id {
		(local_id, remote_id)
	} else {
		(remote_id, local_id)
	};
	let (client_nonce, server_nonce) = if local_is_client {
		(local_nonce, remote_nonce)
	} else {
		(remote_nonce, local_nonce)
	};
	let keys = SessionKeys {
		blob_auth_key: derived.blob_auth_key,
		local_role_tag,
		remote_role_tag,
		low_id,
		high_id,
		client_nonce,
		server_nonce,
	};
	let is_initiator = matches!(role, HandshakeRole::Initiator);
	let initiator_id = if is_initiator { local_id } else { remote_id };
	let (initiator_nonce, responder_nonce) = if is_initiator {
		(local_nonce, remote_nonce)
	} else {
		(remote_nonce, local_nonce)
	};
	let priority = CandidatePriority {
		initiator_is_smaller: initiator_id == low_id,
		initiator_nonce,
		responder_nonce,
	};
	let allow_repair = match role {
		HandshakeRole::Responder => progress.reserved_nonce.is_some(),
		HandshakeRole::Initiator => {
			if initiator_ticket_nonce.is_none() {
				false
			} else {
				let mut allow = shared.re_pair_allowlist.lock();
				let valid = allow
					.get(&remote_hex)
					.is_some_and(|expires| *expires >= now_ms());
				if !valid {
					allow.remove(&remote_hex);
				}
				valid
			}
		}
	};
	let policy = shared.callbacks.current_policy();
	let auto_trust = policy.trust.policy == TrustPolicyMode::AutoTrustSameAccount;
	let default_share = policy.peers.default_share_to;
	let default_accept = policy.peers.default_accept_from;
	let now = now_ms();
	let auth = {
		let shared_c = Arc::clone(shared);
		let remote = remote_hex.clone();
		let name = remote_name.clone();
		match tasks::run_blocking(move || {
			shared_c.state_db.run_write_tx(move |tx| {
				tx_record_authenticated_peer(
					tx,
					&remote,
					&name,
					observed_addrs.as_ref(),
					auto_trust,
					allow_repair,
					default_share,
					default_accept,
					now,
				)
			})
		})
		.await
		{
			Ok(auth) => auth,
			_ => return Err(HandshakeError::internal()),
		}
	};
	if matches!(auth, PeerAuthOutcome::RevokedBlocked(_)) {
		return Err(HandshakeError::close(close_code::TRUST_REVOKED));
	}
	Ok(CoreHandshake {
		meta: PeerMeta {
			endpoint_id: remote_hex,
			device_name: remote_name,
			capabilities: local_caps & remote_caps,
		},
		keys,
		priority,
		sas,
		auth,
	})
}
