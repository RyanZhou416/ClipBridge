//! M1-C 网络协议原语集成测试：OPAQUE 握手、KeyConfirmation / SAS、控制面 / 数据面
//! CBOR 编解码、PairTicket 签发验签与两阶段防重放、bao-tree 校验流。
//! 仅可通过 `cb_core` 的公开 API 访问，因此测试位于 `tests/` 而非各源文件内。

use std::fs;
use std::io::Cursor;

use ciborium::Value;

use cb_core::api::CoreError;
use cb_core::identity::{AccountRootKey, DeviceIdentity};
use cb_core::net::protocol::bao::{
	decode_and_verify_full_blob, encode_file_ranges_to_vec, to_bao_chunk_ranges, total_groups,
};
use cb_core::net::protocol::opaque::{
	self, compute_blob_session_proof, compute_key_confirmation, compute_space_key_ack_check,
	derive_sas, is_opaque_client, ordered_transcript, verify_mac_ct, OpaqueClientLogin,
	OpaqueMaterial, OpaqueServerLogin, MAX_OPAQUE_MESSAGE_BYTES, ROLE_CLIENT, ROLE_SERVER,
};
use cb_core::net::protocol::pair_ticket::{
	decode_and_verify_pair_ticket, encode_pair_ticket, PairTicketRegistry, PAIR_TICKET_URI_PREFIX,
};
use cb_core::net::protocol::wire::{
	decode_envelope, decode_frame, decode_strict_cbor, encode_canonical_cbor, encode_envelope,
	encode_frame, validate_chunk_ranges, BlobRequest, BlobResponse, ChunkRange, CtrlMessage,
	TransferRef, WireDecodeError, WireEnvelope, WireOpEntry, WireVectorHead,
};
use cb_core::net::protocol::{
	close_code, error_code, sanitize_device_name, CAP_DEFAULT, DEFAULT_DEVICE_NAME,
};
use cb_core::runtime::budget::{
	PAIR_TICKET_CLOCK_SKEW_MS, PAIR_TICKET_MAX_ACTIVE, PAIR_TICKET_MAX_URI_CHARS,
};
use cb_core::util::hash::blake3_hash;

mod opaque_tests {
	use super::*;

	fn material(password: &str) -> OpaqueMaterial {
		let ark = AccountRootKey::derive("alice@example.com", password).expect("derive ark");
		OpaqueMaterial::from_ark(&ark).expect("derive opaque material")
	}

	fn establish(
		client: &OpaqueMaterial,
		server: &OpaqueMaterial,
	) -> Result<(opaque::HandshakeKeys, opaque::HandshakeKeys), CoreError> {
		let (client_state, ke1) = OpaqueClientLogin::start(client)?;
		let (server_state, ke2) = OpaqueServerLogin::start(server, &ke1)?;
		let (ke3, client_keys) = client_state.finish(client, &ke2)?;
		let server_keys = server_state.finish(&ke3)?;
		Ok((client_keys, server_keys))
	}

	#[test]
	fn deterministic_registration_matches_across_instances() {
		let first = material("correct horse battery staple");
		let second = material("correct horse battery staple");
		assert_eq!(&first.opaque_password[..], &second.opaque_password[..]);
		let first_file = first.password_file.serialize();
		let second_file = second.password_file.serialize();
		assert_eq!(first_file.as_slice(), second_file.as_slice());
		let other_file = material("another long passphrase 42!")
			.password_file
			.serialize();
		assert_ne!(first_file.as_slice(), other_file.as_slice());
	}

	#[test]
	fn opaque_login_binds_roles_and_yields_matching_keys() {
		let shared = material("correct horse battery staple");
		let (client_keys, server_keys) = establish(&shared, &shared).expect("establish session");
		assert_eq!(
			client_keys.opaque_session_key,
			server_keys.opaque_session_key
		);
		assert_eq!(client_keys.bind_key, server_keys.bind_key);
		assert_eq!(client_keys.blob_auth_key, server_keys.blob_auth_key);
		assert_ne!(client_keys.opaque_session_key, [0u8; 32]);

		let (low, high) = ([1u8; 32], [2u8; 32]);
		let (client_nonce, server_nonce, ekm) = ([3u8; 32], [4u8; 32], [5u8; 32]);
		let client_view = ordered_transcript(&low, &high, &client_nonce, &server_nonce, &ekm);
		let server_view = ordered_transcript(&high, &low, &server_nonce, &client_nonce, &ekm);
		assert_eq!(client_view.low_id, server_view.low_id);
		assert_eq!(client_view.low_nonce, server_view.low_nonce);
		assert_eq!(client_view.high_nonce, server_view.high_nonce);
		assert!(is_opaque_client(&low, &high) && !is_opaque_client(&high, &low));

		let client_mac = compute_key_confirmation(&client_keys.bind_key, ROLE_CLIENT, &client_view);
		let server_mac = compute_key_confirmation(&server_keys.bind_key, ROLE_SERVER, &server_view);
		assert!(verify_mac_ct(
			&client_mac,
			&compute_key_confirmation(&server_keys.bind_key, ROLE_CLIENT, &server_view)
		));
		assert!(verify_mac_ct(
			&server_mac,
			&compute_key_confirmation(&client_keys.bind_key, ROLE_SERVER, &client_view)
		));
		assert_ne!(client_mac, server_mac);
		let sas = derive_sas(&client_keys.bind_key, &client_view);
		assert_eq!(sas, derive_sas(&server_keys.bind_key, &server_view));
		assert_eq!(sas.len(), 6);
		assert!(sas.bytes().all(|byte| byte.is_ascii_digit()));

		let proof = compute_blob_session_proof(
			&client_keys.blob_auth_key,
			ROLE_CLIENT,
			&low,
			&high,
			&client_nonce,
			&server_nonce,
		);
		let same_proof = compute_blob_session_proof(
			&server_keys.blob_auth_key,
			ROLE_CLIENT,
			&low,
			&high,
			&client_nonce,
			&server_nonce,
		);
		assert!(verify_mac_ct(&proof, &same_proof));
		let other_role = compute_blob_session_proof(
			&server_keys.blob_auth_key,
			ROLE_SERVER,
			&low,
			&high,
			&client_nonce,
			&server_nonce,
		);
		assert!(!verify_mac_ct(&proof, &other_role));

		let ack = compute_space_key_ack_check(&[9u8; 32], "default", 7, &[8u8; 16]);
		assert_eq!(
			ack,
			compute_space_key_ack_check(&[9u8; 32], "default", 7, &[8u8; 16])
		);
		assert_ne!(
			ack,
			compute_space_key_ack_check(&[9u8; 32], "default", 8, &[8u8; 16])
		);
		assert_ne!(
			ack,
			compute_space_key_ack_check(&[9u8; 32], "default", 7, &[7u8; 16])
		);
	}

	#[test]
	fn wrong_password_and_tampering_fail_closed() {
		let server = material("correct horse battery staple");
		let wrong = establish(&material("a different long passphrase 42!"), &server);
		assert!(matches!(wrong, Err(CoreError::Unauthenticated { .. })));

		let shared = material("correct horse battery staple");
		let (client_keys, server_keys) = establish(&shared, &shared).expect("establish session");
		let (low, high) = ([1u8; 32], [2u8; 32]);
		let (client_nonce, server_nonce, ekm) = ([3u8; 32], [4u8; 32], [5u8; 32]);
		let base = ordered_transcript(&low, &high, &client_nonce, &server_nonce, &ekm);
		let expected = compute_key_confirmation(&client_keys.bind_key, ROLE_CLIENT, &base);
		let mut other_ekm = ekm;
		other_ekm[0] ^= 0x01;
		let tampered_ekm =
			ordered_transcript(&low, &high, &client_nonce, &server_nonce, &other_ekm);
		assert!(!verify_mac_ct(
			&expected,
			&compute_key_confirmation(&server_keys.bind_key, ROLE_CLIENT, &tampered_ekm)
		));
		let mut other_nonce = server_nonce;
		other_nonce[0] ^= 0x01;
		let tampered_nonce = ordered_transcript(&low, &high, &client_nonce, &other_nonce, &ekm);
		assert!(!verify_mac_ct(
			&expected,
			&compute_key_confirmation(&server_keys.bind_key, ROLE_CLIENT, &tampered_nonce)
		));
		assert_ne!(
			derive_sas(&client_keys.bind_key, &base),
			derive_sas(&server_keys.bind_key, &tampered_ekm)
		);

		let oversized = vec![0u8; MAX_OPAQUE_MESSAGE_BYTES + 1];
		assert!(matches!(
			OpaqueServerLogin::start(&shared, &oversized),
			Err(CoreError::Unauthenticated { .. })
		));
		let (client, mut ke1) = OpaqueClientLogin::start(&shared).expect("start client");
		ke1.push(0x00);
		assert!(OpaqueServerLogin::start(&shared, &ke1).is_err());
		assert!(client.finish(&shared, &[]).is_err());
	}
}

mod wire_tests {
	use super::*;

	fn hello() -> WireEnvelope {
		WireEnvelope {
			id: 7,
			re: Some(3),
			msg: CtrlMessage::Hello {
				min_protocol_version: 1,
				max_protocol_version: 1,
				capabilities: CAP_DEFAULT,
				device_name: "Laptop".to_owned(),
				nonce: [1u8; 32],
				account_id_hash: [2u8; 32],
				pair_ticket_nonce: Some([3u8; 32]),
				account_key_epoch: Some(4),
			},
		}
	}

	fn messages() -> Vec<CtrlMessage> {
		vec![
			hello().msg,
			CtrlMessage::HelloAck {
				selected_version: 1,
				capabilities: CAP_DEFAULT,
				nonce: [4u8; 32],
				device_name: "Desktop".to_owned(),
				account_id_hash: [2u8; 32],
				account_key_epoch: Some(4),
			},
			CtrlMessage::OpaqueMsg1(vec![0xAA; 64]),
			CtrlMessage::OpaqueMsg2(vec![0xBB; 32]),
			CtrlMessage::OpaqueMsg3(vec![0xCC; 16]),
			CtrlMessage::KeyConfirm([5u8; 32]),
			CtrlMessage::Ping(9),
			CtrlMessage::Pong(9),
			CtrlMessage::SpaceKeyOffer {
				space_id: "default".to_owned(),
				space_key_id: [6u8; 16],
				space_epoch: 7,
				created_ms: 1_760_000_000_000,
				wrapped_by_account: vec![1u8; 73],
			},
			CtrlMessage::SpaceKeyAck {
				space_id: "default".to_owned(),
				space_key_id: [6u8; 16],
				space_epoch: 7,
				accepted: true,
				code: None,
				key_check: Some([7u8; 32]),
			},
			CtrlMessage::SpaceKeyAck {
				space_id: "default".to_owned(),
				space_key_id: [6u8; 16],
				space_epoch: 6,
				accepted: false,
				code: Some(error_code::SPACE_KEY_NOT_NEWER),
				key_check: None,
			},
			CtrlMessage::OpLogVector {
				space_id: "default".to_owned(),
				heads: vec![WireVectorHead {
					origin_id: [8u8; 32],
					max_seq: 3,
				}],
			},
			CtrlMessage::OpLogBatch {
				space_id: "default".to_owned(),
				space_key_id: [6u8; 16],
				ops: vec![WireOpEntry {
					origin_id: [8u8; 32],
					seq: 1,
					hlc_ts_ms: 1_760_000_000_000,
					hlc_counter: 0,
					ciphertext: vec![1u8; 41],
				}],
			},
			CtrlMessage::OpLogAck {
				space_id: "default".to_owned(),
				status: 0,
				heads: vec![WireVectorHead {
					origin_id: [8u8; 32],
					max_seq: 3,
				}],
				code: None,
			},
			CtrlMessage::SnapshotMeta,
			CtrlMessage::Error {
				code: error_code::BAD_MESSAGE,
				message: Some("bad".to_owned()),
			},
			CtrlMessage::Close {
				code: close_code::GOING_AWAY,
				reason: Some("bye".to_owned()),
			},
			CtrlMessage::Unknown { msg_type: 0x55 },
		]
	}

	#[test]
	fn envelopes_round_trip_all_known_messages() {
		for (index, msg) in messages().into_iter().enumerate() {
			let envelope = WireEnvelope {
				id: index as u64 + 1,
				re: Some(9),
				msg,
			};
			let bytes = encode_envelope(&envelope).expect("encode envelope");
			assert_eq!(decode_envelope(&bytes).expect("decode envelope"), envelope);
		}

		let bytes = encode_envelope(&hello()).expect("encode hello");
		let frame = encode_frame(&bytes, 1024).expect("encode frame");
		assert_eq!(
			decode_frame(&frame, 1024).expect("decode frame"),
			bytes.as_slice()
		);
		assert!(matches!(
			decode_frame(&frame, 4),
			Err(WireDecodeError::FrameTooLarge { .. })
		));
		assert!(matches!(
			decode_frame(&frame[..3], 1024),
			Err(WireDecodeError::ProtocolError(_))
		));
	}

	#[test]
	fn unknown_types_and_unknown_fields_are_ignored_but_preserved() {
		let raw = encode_canonical_cbor(&Value::Map(vec![
			(Value::from(1u64), Value::from(0x55u32)),
			(Value::from(2u64), Value::from(1u64)),
			(
				Value::from(4u64),
				Value::Map(vec![(Value::from(7u64), Value::from("ignored"))]),
			),
		]))
		.expect("encode raw envelope");
		let envelope = decode_envelope(&raw).expect("decode unknown type");
		assert_eq!(envelope.msg, CtrlMessage::Unknown { msg_type: 0x55 });

		let hello = hello();
		let bytes = encode_envelope(&hello).expect("encode hello");
		let Value::Map(mut entries) = decode_strict_cbor(&bytes).expect("decode CBOR") else {
			panic!("envelope must be a CBOR map");
		};
		entries.push((Value::from(9u64), Value::from("ignored")));
		let body = entries
			.iter_mut()
			.find_map(|(key, value)| {
				(key.as_integer()
					.and_then(|integer| u64::try_from(integer).ok())
					== Some(4))
				.then_some(value)
			})
			.expect("envelope must carry body");
		match body {
			Value::Map(fields) => fields.push((Value::from(99u64), Value::from(1u64))),
			_ => panic!("body must be a CBOR map"),
		}
		let bytes = encode_canonical_cbor(&Value::Map(entries)).expect("re-encode envelope");
		assert_eq!(
			decode_envelope(&bytes).expect("decode with unknowns"),
			hello
		);
	}

	#[test]
	fn malformed_cbor_and_illegal_field_types_are_rejected() {
		let duplicate_keys = [0xa2u8, 0x01, 0x01, 0x01, 0x02];
		assert!(matches!(
			decode_strict_cbor(&duplicate_keys),
			Err(CoreError::CorruptData { .. })
		));
		assert!(matches!(
			decode_envelope(&duplicate_keys),
			Err(WireDecodeError::ProtocolError(_))
		));
		let non_integer_key = [0xa1u8, 0x61, b't', 0x01];
		assert!(matches!(
			decode_envelope(&non_integer_key),
			Err(WireDecodeError::ProtocolError(_))
		));
		assert!(matches!(
			decode_strict_cbor(&[0xc0, 0x01]),
			Err(CoreError::CorruptData { .. })
		));
		assert!(matches!(
			decode_strict_cbor(&[0xfa, 0x3f, 0x80, 0x00, 0x00]),
			Err(CoreError::CorruptData { .. })
		));
		assert!(matches!(
			decode_strict_cbor(&[0x01, 0x01]),
			Err(CoreError::CorruptData { .. })
		));

		let body = Value::Map(vec![
			(Value::from(1u64), Value::from(1u32)),
			(Value::from(2u64), Value::from(1u32)),
			(Value::from(3u64), Value::from(0u64)),
			(Value::from(4u64), Value::from("dev")),
			(Value::from(5u64), Value::from("not-bytes")),
			(Value::from(6u64), Value::from(vec![2u8; 32])),
		]);
		let raw = encode_canonical_cbor(&Value::Map(vec![
			(Value::from(1u64), Value::from(0x01u32)),
			(Value::from(2u64), Value::from(1u64)),
			(Value::from(4u64), body),
		]))
		.expect("encode malformed hello");
		assert!(matches!(
			decode_envelope(&raw),
			Err(WireDecodeError::BadMessage(_))
		));
	}

	fn sample_request() -> BlobRequest {
		BlobRequest {
			transfer_id: "0192f0e2-6f7a-7c3b-8a11-1234567890ab".to_owned(),
			target: TransferRef::ClipboardBlob {
				item_id: "item-1".to_owned(),
				blob_hash: [0x11; 32],
			},
			blake3_hash: [0x11; 32],
			block_size: 4,
			chunk_ranges: vec![
				ChunkRange {
					start_group: 0,
					group_count: 1,
				},
				ChunkRange {
					start_group: 2,
					group_count: 2,
				},
			],
			session_proof: [0x33; 32],
		}
	}

	fn sample_response() -> BlobResponse {
		BlobResponse {
			status: 0,
			code: None,
			size_bytes: Some(50 * 1024),
			block_size: Some(4),
			total_groups: Some(4),
			session_proof: [0x44; 32],
		}
	}

	#[test]
	fn blob_request_and_response_round_trip() {
		let request = sample_request();
		let bytes = request.encode().expect("encode request");
		assert_eq!(
			BlobRequest::decode(&bytes).expect("decode request"),
			request
		);

		let task = BlobRequest {
			transfer_id: "transfer-1".to_owned(),
			target: TransferRef::TaskFile {
				task_id: "task-1".to_owned(),
				file_index: 2,
				blob_hash: [0x55; 32],
			},
			blake3_hash: [0x55; 32],
			block_size: 4,
			chunk_ranges: vec![ChunkRange {
				start_group: 0,
				group_count: 1,
			}],
			session_proof: [0x66; 32],
		};
		let bytes = task.encode().expect("encode task request");
		assert_eq!(
			BlobRequest::decode(&bytes).expect("decode task request"),
			task
		);

		let response = sample_response();
		let bytes = response.encode().expect("encode response");
		assert_eq!(
			BlobResponse::decode(&bytes).expect("decode response"),
			response
		);
		let failed = BlobResponse {
			status: 1,
			code: Some(error_code::BLOB_NOT_FOUND),
			size_bytes: None,
			block_size: None,
			total_groups: None,
			session_proof: [0x77; 32],
		};
		let bytes = failed.encode().expect("encode failed response");
		assert_eq!(
			BlobResponse::decode(&bytes).expect("decode failed response"),
			failed
		);

		let mismatched = BlobRequest {
			blake3_hash: [0x99; 32],
			..sample_request()
		};
		assert!(matches!(
			mismatched.encode(),
			Err(CoreError::InvalidArgument { .. })
		));
		let bad_block = BlobRequest {
			block_size: 5,
			..sample_request()
		};
		assert!(matches!(
			bad_block.encode(),
			Err(CoreError::InvalidArgument { .. })
		));
	}

	#[test]
	fn chunk_ranges_are_validated_precisely() {
		let size = 50 * 1024;
		let valid = [
			ChunkRange {
				start_group: 0,
				group_count: 1,
			},
			ChunkRange {
				start_group: 2,
				group_count: 2,
			},
		];
		assert_eq!(validate_chunk_ranges(&valid, size, true), Ok(4));
		assert_eq!(
			validate_chunk_ranges(&valid, size, false),
			Err(error_code::BLOB_RANGE_INVALID)
		);
		let full = [ChunkRange {
			start_group: 0,
			group_count: 4,
		}];
		assert_eq!(validate_chunk_ranges(&full, size, false), Ok(4));
		let partial = [ChunkRange {
			start_group: 0,
			group_count: 1,
		}];
		assert_eq!(
			validate_chunk_ranges(&partial, size, false),
			Err(error_code::BLOB_RANGE_INVALID)
		);
		assert_eq!(
			validate_chunk_ranges(&[], size, true),
			Err(error_code::BLOB_RANGE_INVALID)
		);
		assert_eq!(
			validate_chunk_ranges(&full, 0, true),
			Err(error_code::BLOB_RANGE_INVALID)
		);
		let overlapping = [
			ChunkRange {
				start_group: 1,
				group_count: 2,
			},
			ChunkRange {
				start_group: 2,
				group_count: 1,
			},
		];
		assert_eq!(
			validate_chunk_ranges(&overlapping, size, true),
			Err(error_code::BLOB_RANGE_INVALID)
		);
		let empty_range = [ChunkRange {
			start_group: 0,
			group_count: 0,
		}];
		assert_eq!(
			validate_chunk_ranges(&empty_range, size, true),
			Err(error_code::BLOB_RANGE_INVALID)
		);
		let past_end = [ChunkRange {
			start_group: 3,
			group_count: 2,
		}];
		assert_eq!(
			validate_chunk_ranges(&past_end, size, true),
			Err(error_code::BLOB_RANGE_INVALID)
		);
	}
}

mod pair_ticket_tests {
	use super::*;

	const NOW_MS: i64 = 1_760_000_000_000;

	fn issue(issuer: &DeviceIdentity, now_ms: i64) -> (cb_core::api::PairTicket, [u8; 32]) {
		match encode_pair_ticket(
			issuer,
			vec!["192.168.1.20:4433".to_owned(), "[fe80::1]:4433".to_owned()],
			vec!["https://relay.example".to_owned()],
			None,
			now_ms,
			false,
		) {
			Ok(issued) => issued,
			Err(error) => panic!("encode pair ticket: {error}"),
		}
	}

	#[test]
	fn pair_ticket_round_trips_and_verifies_signature() {
		let issuer = DeviceIdentity::generate();
		let (issued, nonce) = issue(&issuer, NOW_MS);
		assert!(issued.uri.starts_with(PAIR_TICKET_URI_PREFIX));
		assert!(issued.uri.chars().count() <= PAIR_TICKET_MAX_URI_CHARS);
		assert_eq!(issued.endpoint_id.as_str(), issuer.endpoint_id());
		let decoded =
			decode_and_verify_pair_ticket(&issued.uri, NOW_MS, false).expect("decode pair ticket");
		assert_eq!(decoded.endpoint_id, *issuer.public_key_bytes());
		assert_eq!(decoded.endpoint_id_hex.as_str(), issuer.endpoint_id());
		assert_eq!(decoded.nonce, nonce);
		assert_eq!(
			decoded.direct_addrs,
			vec!["192.168.1.20:4433".to_owned(), "[fe80::1]:4433".to_owned()]
		);
		assert_eq!(decoded.relay_urls, vec!["https://relay.example".to_owned()]);
		assert_eq!(decoded.issued_at_ms, NOW_MS);
		assert_eq!(decoded.expires_at_ms, NOW_MS + 600_000);
		assert_eq!(issued.expires_ms, decoded.expires_at_ms);
	}

	#[test]
	fn tampered_and_out_of_window_tickets_are_rejected() {
		let issuer = DeviceIdentity::generate();
		let (issued, _) = issue(&issuer, NOW_MS);
		let mut tampered = issued.uri.clone();
		let last = tampered.pop().expect("uri is not empty");
		tampered.push(if last == 'A' { 'B' } else { 'A' });
		assert!(matches!(
			decode_and_verify_pair_ticket(&tampered, NOW_MS, false),
			Err(CoreError::InvalidPairTicket { .. })
		));
		assert!(matches!(
			decode_and_verify_pair_ticket("cb-pair://not-base64!", NOW_MS, false),
			Err(CoreError::InvalidPairTicket { .. })
		));
		assert!(matches!(
			decode_and_verify_pair_ticket("https://example", NOW_MS, false),
			Err(CoreError::InvalidPairTicket { .. })
		));
		assert!(decode_and_verify_pair_ticket(
			&issued.uri,
			NOW_MS + 600_000 + PAIR_TICKET_CLOCK_SKEW_MS + 1,
			false
		)
		.is_err());
		assert!(decode_and_verify_pair_ticket(
			&issued.uri,
			NOW_MS - PAIR_TICKET_CLOCK_SKEW_MS - 1,
			false
		)
		.is_err());
		assert!(decode_and_verify_pair_ticket(&issued.uri, NOW_MS + 599_000, false).is_ok());
	}

	#[test]
	fn encode_rejects_invalid_ttl_addresses_and_relays() {
		let issuer = DeviceIdentity::generate();
		for ttl in [0u32, 59, 3601] {
			assert!(matches!(
				encode_pair_ticket(&issuer, Vec::new(), Vec::new(), Some(ttl), NOW_MS, false),
				Err(CoreError::InvalidArgument { .. })
			));
		}
		assert!(matches!(
			encode_pair_ticket(
				&issuer,
				vec!["host.example:4433".to_owned()],
				Vec::new(),
				None,
				NOW_MS,
				false
			),
			Err(CoreError::InvalidArgument { .. })
		));
		assert!(matches!(
			encode_pair_ticket(
				&issuer,
				Vec::new(),
				vec!["http://relay.example".to_owned()],
				None,
				NOW_MS,
				false
			),
			Err(CoreError::InvalidArgument { .. })
		));
		assert!(encode_pair_ticket(
			&issuer,
			Vec::new(),
			vec!["http://relay.example".to_owned()],
			None,
			NOW_MS,
			true
		)
		.is_ok());
		for url in [
			"https://user@relay.example",
			"https://relay.example#frag",
			"https://",
		] {
			assert!(encode_pair_ticket(
				&issuer,
				Vec::new(),
				vec![url.to_owned()],
				None,
				NOW_MS,
				false
			)
			.is_err());
		}
	}

	#[test]
	fn registry_moves_through_two_phase_states() {
		let mut registry = PairTicketRegistry::default();
		let nonce = [7u8; 32];
		let expires_at_ms = NOW_MS + 600_000;
		assert_eq!(
			registry.reserve(&nonce, 1, NOW_MS),
			Err(close_code::PAIR_TICKET_INVALID)
		);
		assert_eq!(registry.register(nonce, expires_at_ms, NOW_MS), Ok(()));
		assert_eq!(
			registry.register(nonce, expires_at_ms, NOW_MS),
			Err(close_code::PAIR_TICKET_REPLAYED)
		);
		assert_eq!(registry.reserve(&nonce, 1, NOW_MS), Ok(()));
		assert_eq!(
			registry.reserve(&nonce, 2, NOW_MS),
			Err(close_code::PAIR_TICKET_REPLAYED)
		);
		registry.release_if_reserved(&nonce, 1);
		assert_eq!(registry.reserve(&nonce, 2, NOW_MS), Ok(()));
		assert_eq!(registry.consume(&nonce, 2), Ok(()));
		assert_eq!(
			registry.reserve(&nonce, 3, NOW_MS),
			Err(close_code::PAIR_TICKET_REPLAYED)
		);
		registry.prune(NOW_MS + 600_000 + PAIR_TICKET_CLOCK_SKEW_MS + 1);
		assert_eq!(
			registry.reserve(&nonce, 3, NOW_MS),
			Err(close_code::PAIR_TICKET_INVALID)
		);

		let mut full = PairTicketRegistry::default();
		for index in 0..PAIR_TICKET_MAX_ACTIVE {
			assert_eq!(
				full.register([index as u8; 32], expires_at_ms, NOW_MS),
				Ok(())
			);
		}
		assert_eq!(
			full.register([0xffu8; 32], expires_at_ms, NOW_MS),
			Err(close_code::PAIR_TICKET_INVALID)
		);
	}
}

mod bao_tests {
	use super::*;

	fn data_of(size: usize) -> Vec<u8> {
		(0..size).map(|index| (index % 251) as u8).collect()
	}

	#[test]
	fn small_and_multi_group_blobs_round_trip() {
		let dir = tempfile::tempdir().expect("temp dir");
		let source = dir.path().join("source.bin");
		for size in [1_000usize, 16 * 1024, 50 * 1024] {
			let data = data_of(size);
			fs::write(&source, &data).expect("write source");
			let hash = blake3_hash(&data);
			let groups = total_groups(size as u64);
			let wanted = [ChunkRange {
				start_group: 0,
				group_count: groups,
			}];
			let encoded = encode_file_ranges_to_vec(&source, hash, size as u64, &wanted)
				.expect("encode ranges");
			let dest = dir.path().join(format!("dest-{size}.bin"));
			let mut reader = Cursor::new(encoded.as_slice());
			decode_and_verify_full_blob(&mut reader, hash, size as u64, &dest)
				.expect("decode blob");
			assert_eq!(fs::read(&dest).expect("read dest"), data);
		}
		assert_eq!(total_groups(0), 0);
		assert_eq!(total_groups(1), 1);
		assert_eq!(total_groups(50 * 1024), 4);
	}

	#[test]
	fn tampered_truncated_and_trailing_streams_fail_without_landing() {
		let dir = tempfile::tempdir().expect("temp dir");
		let size = 50 * 1024usize;
		let data = data_of(size);
		let source = dir.path().join("source.bin");
		fs::write(&source, &data).expect("write source");
		let hash = blake3_hash(&data);
		let wanted = [ChunkRange {
			start_group: 0,
			group_count: total_groups(size as u64),
		}];
		let encoded =
			encode_file_ranges_to_vec(&source, hash, size as u64, &wanted).expect("encode ranges");

		let dest = dir.path().join("tampered.bin");
		let mut tampered = encoded.clone();
		let last = tampered.len() - 1;
		tampered[last] ^= 0x01;
		let mut reader = Cursor::new(tampered.as_slice());
		assert_eq!(
			decode_and_verify_full_blob(&mut reader, hash, size as u64, &dest),
			Err(error_code::BLOB_VERIFY_FAILED)
		);
		assert!(!dest.exists());

		let dest = dir.path().join("trailing.bin");
		let mut trailing = encoded.clone();
		trailing.push(0x00);
		let mut reader = Cursor::new(trailing.as_slice());
		assert_eq!(
			decode_and_verify_full_blob(&mut reader, hash, size as u64, &dest),
			Err(error_code::BLOB_VERIFY_FAILED)
		);
		assert!(!dest.exists());

		let dest = dir.path().join("truncated.bin");
		let truncated = encoded[..encoded.len() - 1].to_vec();
		let mut reader = Cursor::new(truncated.as_slice());
		assert_eq!(
			decode_and_verify_full_blob(&mut reader, hash, size as u64, &dest),
			Err(error_code::BLOB_VERIFY_FAILED)
		);
		assert!(!dest.exists());
	}

	#[test]
	fn changed_source_and_partial_ranges_are_reported() {
		let dir = tempfile::tempdir().expect("temp dir");
		let source = dir.path().join("source.bin");
		let data = vec![7u8; 32 * 1024];
		fs::write(&source, &data).expect("write source");
		let wanted = [ChunkRange {
			start_group: 0,
			group_count: total_groups(data.len() as u64),
		}];
		let hash = blake3_hash(&data);
		let mut changed = data.clone();
		changed[0] ^= 0xff;
		fs::write(&source, &changed).expect("rewrite source");
		assert_eq!(
			encode_file_ranges_to_vec(&source, hash, data.len() as u64, &wanted),
			Err(error_code::BLOB_SOURCE_CHANGED)
		);

		let changed_hash = blake3_hash(&changed);
		let full = encode_file_ranges_to_vec(&source, changed_hash, changed.len() as u64, &wanted)
			.expect("encode changed source");
		let ranges =
			to_bao_chunk_ranges(&wanted, changed.len() as u64).expect("build chunk ranges");
		assert!(!ranges.is_empty());
		let partial = [ChunkRange {
			start_group: 1,
			group_count: 1,
		}];
		let partial_encoded =
			encode_file_ranges_to_vec(&source, changed_hash, changed.len() as u64, &partial)
				.expect("encode partial range");
		assert!(partial_encoded.len() < full.len());
		assert_eq!(
			decode_and_verify_full_blob(
				&mut Cursor::new(partial_encoded.as_slice()),
				changed_hash,
				changed.len() as u64,
				&dir.path().join("partial.bin")
			),
			Err(error_code::BLOB_VERIFY_FAILED)
		);
	}
}

#[test]
fn device_names_are_cleaned_and_truncated() {
	assert_eq!(sanitize_device_name("Bad\u{0007}Name"), "BadName");
	assert_eq!(
		sanitize_device_name("\u{0007}\u{0000}"),
		DEFAULT_DEVICE_NAME
	);
	assert_eq!(sanitize_device_name(""), DEFAULT_DEVICE_NAME);
	let long = "a".repeat(100);
	assert_eq!(sanitize_device_name(&long).len(), 64);
	let emoji = "😀".repeat(20);
	let cleaned = sanitize_device_name(&emoji);
	assert_eq!(cleaned.len(), 64);
	assert_eq!(cleaned.chars().count(), 16);
}
