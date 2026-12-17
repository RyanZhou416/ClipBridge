//! SpaceKey-encrypted OpLog envelopes (§4.8.3).
//!
//! The envelope is `0x01 || nonce[24] || ciphertext || tag[16]` using
//! XChaCha20-Poly1305. The AAD binds the space, key id, origin, sequence and
//! HLC, but intentionally not `entity_type`/`entity_id`.

use chacha20poly1305::{
	aead::{Aead, KeyInit, Payload},
	XChaCha20Poly1305, XNonce,
};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::api::error::CoreError;
use crate::identity::space::SpaceKey;
use crate::util::hash::hex_to_fixed;
use crate::util::hlc::Hlc;
use crate::util::rng;

pub const OPLOG_ENVELOPE_VERSION: u8 = 0x01;
pub const OPLOG_MIN_ENVELOPE_LEN: usize = 1 + NONCE_LEN + TAG_LEN;

const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
const ORIGIN_ID_LEN: usize = 32;
const AAD_PREFIX: &[u8] = b"cb-oplog";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpAadMeta<'a> {
	pub space_id: &'a str,
	pub space_key_id: [u8; 16],
	pub origin_device_id: &'a str,
	pub origin_seq: u64,
	pub hlc: Hlc,
}

/// Canonical op id: `"<origin_device_id>:<origin_seq>"` (no padding).
pub fn format_op_id(origin_device_id: &str, origin_seq: u64) -> String {
	format!("{origin_device_id}:{origin_seq}")
}

/// Build the canonical OpLog AAD:
/// `"cb-oplog" || u8(1) || u16be(len(space_id)) || space_id || space_key_id[16]
/// || origin_id[32] || u64be(origin_seq) || i64be(hlc.ts_ms) || u32be(counter)`.
pub fn build_oplog_aad(meta: &OpAadMeta<'_>) -> Result<Vec<u8>, CoreError> {
	let space_id = meta.space_id.as_bytes();
	let Ok(space_id_len) = u16::try_from(space_id.len()) else {
		return Err(invalid("space_id must fit in 65535 UTF-8 bytes"));
	};
	let origin_id = hex_to_fixed::<ORIGIN_ID_LEN>(meta.origin_device_id)?;
	let capacity = AAD_PREFIX.len() + 1 + 2 + space_id.len() + 16 + ORIGIN_ID_LEN + 8 + 8 + 4;
	let mut aad = Vec::with_capacity(capacity);
	aad.extend_from_slice(AAD_PREFIX);
	aad.push(OPLOG_ENVELOPE_VERSION);
	aad.extend_from_slice(&space_id_len.to_be_bytes());
	aad.extend_from_slice(space_id);
	aad.extend_from_slice(&meta.space_key_id);
	aad.extend_from_slice(&origin_id);
	aad.extend_from_slice(&meta.origin_seq.to_be_bytes());
	aad.extend_from_slice(&(meta.hlc.ts_ms as u64).to_be_bytes());
	aad.extend_from_slice(&meta.hlc.counter.to_be_bytes());
	Ok(aad)
}

/// Encrypt plaintext CBOR into `0x01 || nonce[24] || ciphertext || tag[16]`.
pub fn encrypt_oplog_payload(
	space_key: &SpaceKey,
	meta: &OpAadMeta<'_>,
	plaintext_cbor: &[u8],
) -> Result<Vec<u8>, CoreError> {
	ensure_key_id(space_key, meta.space_key_id)?;
	let aad = build_oplog_aad(meta)?;
	let cipher = cipher(space_key)?;
	let mut nonce_bytes = [0u8; NONCE_LEN];
	rng::fill_bytes(&mut nonce_bytes);
	let nonce = XNonce::from_slice(&nonce_bytes);
	let payload = Payload {
		msg: plaintext_cbor,
		aad: aad.as_slice(),
	};
	let ciphertext = cipher
		.encrypt(nonce, payload)
		.map_err(|_| corrupt("oplog payload encryption failed"))?;
	let mut blob = Vec::with_capacity(1 + NONCE_LEN + ciphertext.len());
	blob.push(OPLOG_ENVELOPE_VERSION);
	blob.extend_from_slice(&nonce_bytes);
	blob.extend_from_slice(&ciphertext);
	Ok(blob)
}

/// Decrypt an OpLog envelope after verifying version, minimum length, key id,
/// AEAD tag and AAD.
pub fn decrypt_oplog_payload(
	space_key: &SpaceKey,
	meta: &OpAadMeta<'_>,
	payload_blob: &[u8],
) -> Result<Vec<u8>, CoreError> {
	ensure_key_id(space_key, meta.space_key_id)?;
	if payload_blob.len() < OPLOG_MIN_ENVELOPE_LEN {
		return Err(corrupt("oplog envelope is shorter than the minimum"));
	}
	if payload_blob[0] != OPLOG_ENVELOPE_VERSION {
		return Err(corrupt("unsupported oplog envelope version"));
	}
	let aad = build_oplog_aad(meta)?;
	let cipher = cipher(space_key)?;
	let nonce = XNonce::from_slice(&payload_blob[1..1 + NONCE_LEN]);
	let payload = Payload {
		msg: &payload_blob[1 + NONCE_LEN..],
		aad: aad.as_slice(),
	};
	cipher
		.decrypt(nonce, payload)
		.map_err(|_| corrupt("oplog payload authentication failed"))
}

/// Re-encrypt an existing envelope under a new SpaceKey without inspecting
/// its plaintext; unknown entity types pass through unchanged.
pub fn rewrap_oplog_payload(
	old_space_key: &SpaceKey,
	old_meta: &OpAadMeta<'_>,
	new_space_key: &SpaceKey,
	new_meta: &OpAadMeta<'_>,
	payload_blob: &[u8],
) -> Result<Vec<u8>, CoreError> {
	let plaintext = Zeroizing::new(decrypt_oplog_payload(
		old_space_key,
		old_meta,
		payload_blob,
	)?);
	encrypt_oplog_payload(new_space_key, new_meta, plaintext.as_slice())
}

fn ensure_key_id(space_key: &SpaceKey, space_key_id: [u8; 16]) -> Result<(), CoreError> {
	let computed = space_key.key_id();
	if !bool::from(computed[..].ct_eq(&space_key_id[..])) {
		return Err(corrupt("space_key_id does not match the space key"));
	}
	Ok(())
}

fn cipher(space_key: &SpaceKey) -> Result<XChaCha20Poly1305, CoreError> {
	XChaCha20Poly1305::new_from_slice(space_key.as_bytes()).map_err(|_| CoreError::Internal {
		reason: "space key must be 32 bytes for XChaCha20-Poly1305".to_owned(),
	})
}

fn invalid(reason: impl Into<String>) -> CoreError {
	CoreError::InvalidArgument {
		reason: reason.into(),
	}
}

fn corrupt(reason: impl Into<String>) -> CoreError {
	CoreError::CorruptData {
		reason: reason.into(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const ORIGIN: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
	const OTHER_ORIGIN: &str = "10112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

	fn meta<'a>(space_id: &'a str, key: &SpaceKey, origin: &'a str, seq: u64) -> OpAadMeta<'a> {
		OpAadMeta {
			space_id,
			space_key_id: key.key_id(),
			origin_device_id: origin,
			origin_seq: seq,
			hlc: Hlc::new(1_700_000_000_000, 3),
		}
	}

	#[test]
	fn oplog_aad_matches_the_wire_layout() {
		let space_key = SpaceKey::from_bytes([0x11; 32]);
		let meta = meta("default", &space_key, ORIGIN, 0x0102_0304_0506_0708);
		let aad = build_oplog_aad(&meta).expect("build aad");
		let mut expected = Vec::new();
		expected.extend_from_slice(b"cb-oplog");
		expected.push(OPLOG_ENVELOPE_VERSION);
		expected.extend_from_slice(&7u16.to_be_bytes());
		expected.extend_from_slice(b"default");
		expected.extend_from_slice(&space_key.key_id());
		expected.extend_from_slice(&hex_to_fixed::<32>(ORIGIN).expect("origin bytes"));
		expected.extend_from_slice(&0x0102_0304_0506_0708u64.to_be_bytes());
		expected.extend_from_slice(&1_700_000_000_000i64.to_be_bytes());
		expected.extend_from_slice(&3u32.to_be_bytes());
		assert_eq!(aad, expected);
		assert_eq!(OPLOG_MIN_ENVELOPE_LEN, 41);
		let origin = ORIGIN;
		assert_eq!(format_op_id(ORIGIN, 9), format!("{origin}:9"));
	}

	#[test]
	fn aad_rejects_invalid_metadata() {
		let space_key = SpaceKey::from_bytes([0x11; 32]);
		let bad_origin = meta("default", &space_key, "not-hex", 1);
		assert!(matches!(
			build_oplog_aad(&bad_origin),
			Err(CoreError::CorruptData { .. })
		));
		let long_space = "s".repeat(65_536);
		let long_meta = OpAadMeta {
			space_id: long_space.as_str(),
			..meta("default", &space_key, ORIGIN, 1)
		};
		assert!(matches!(
			build_oplog_aad(&long_meta),
			Err(CoreError::InvalidArgument { .. })
		));
	}

	#[test]
	fn envelope_round_trip_and_tamper_rejections() {
		let space_key = SpaceKey::from_bytes([0x11; 32]);
		let other_key = SpaceKey::from_bytes([0x22; 32]);
		let meta = meta("default", &space_key, ORIGIN, 5);
		let plaintext = b"opaque-op-body-bytes".to_vec();
		let first = encrypt_oplog_payload(&space_key, &meta, &plaintext).expect("encrypt");
		let second = encrypt_oplog_payload(&space_key, &meta, &plaintext).expect("encrypt again");
		assert_ne!(first, second, "nonce must be fresh per encryption");
		assert_eq!(first[0], OPLOG_ENVELOPE_VERSION);
		assert_eq!(first.len(), 1 + 24 + plaintext.len() + 16);
		assert_eq!(
			decrypt_oplog_payload(&space_key, &meta, &first).expect("decrypt"),
			plaintext
		);

		let mut tampered = first.clone();
		let last = tampered.len() - 1;
		tampered[last] ^= 0x01;
		assert!(matches!(
			decrypt_oplog_payload(&space_key, &meta, &tampered),
			Err(CoreError::CorruptData { .. })
		));

		let mut bad_version = first.clone();
		bad_version[0] = 0x02;
		assert!(matches!(
			decrypt_oplog_payload(&space_key, &meta, &bad_version),
			Err(CoreError::CorruptData { .. })
		));
		assert!(matches!(
			decrypt_oplog_payload(&space_key, &meta, &first[..OPLOG_MIN_ENVELOPE_LEN - 1]),
			Err(CoreError::CorruptData { .. })
		));
		assert!(matches!(
			decrypt_oplog_payload(&other_key, &meta, &first),
			Err(CoreError::CorruptData { .. })
		));

		let mut changed = meta.clone();
		changed.origin_seq = 6;
		assert!(matches!(
			decrypt_oplog_payload(&space_key, &changed, &first),
			Err(CoreError::CorruptData { .. })
		));
		let mut changed = meta.clone();
		changed.hlc = Hlc::new(1_700_000_000_001, 3);
		assert!(matches!(
			decrypt_oplog_payload(&space_key, &changed, &first),
			Err(CoreError::CorruptData { .. })
		));
		let mut changed = meta.clone();
		changed.origin_device_id = OTHER_ORIGIN;
		assert!(matches!(
			decrypt_oplog_payload(&space_key, &changed, &first),
			Err(CoreError::CorruptData { .. })
		));
		let mut changed = meta.clone();
		changed.space_id = "other";
		assert!(matches!(
			decrypt_oplog_payload(&space_key, &changed, &first),
			Err(CoreError::CorruptData { .. })
		));
		let mut changed = meta.clone();
		changed.space_key_id[0] ^= 0x01;
		assert!(matches!(
			decrypt_oplog_payload(&space_key, &changed, &first),
			Err(CoreError::CorruptData { .. })
		));
	}

	#[test]
	fn rewrap_re_encrypts_opaque_payloads_under_the_new_key() {
		let old_key = SpaceKey::from_bytes([0x11; 32]);
		let new_key = SpaceKey::from_bytes([0x22; 32]);
		let old_meta = meta("default", &old_key, ORIGIN, 7);
		let new_meta = meta("default", &new_key, ORIGIN, 7);
		let plaintext = b"future-unknown-entity-opaque-cbor".to_vec();
		let blob = encrypt_oplog_payload(&old_key, &old_meta, &plaintext).expect("encrypt old");
		let rewrapped =
			rewrap_oplog_payload(&old_key, &old_meta, &new_key, &new_meta, &blob).expect("rewrap");
		assert_ne!(rewrapped, blob, "rewrap must use a fresh nonce");
		assert_eq!(
			decrypt_oplog_payload(&new_key, &new_meta, &rewrapped).expect("decrypt new"),
			plaintext
		);
		assert!(matches!(
			decrypt_oplog_payload(&old_key, &old_meta, &rewrapped),
			Err(CoreError::CorruptData { .. })
		));
		assert!(matches!(
			decrypt_oplog_payload(&new_key, &new_meta, &blob),
			Err(CoreError::CorruptData { .. })
		));
	}
}
