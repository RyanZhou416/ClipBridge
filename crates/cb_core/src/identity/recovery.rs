//! 160-bit recovery key (Crockford Base32) and its X25519 key pair (§4.3.3).
//!
//! The recovery key is generated from the OS CSPRNG, shown to the user as 32
//! Crockford Base32 characters in groups of four (39 characters with hyphens),
//! and never persisted in plaintext or derived-secret form. `Debug` output hides
//! the X25519 static secret.

use std::fmt;

use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

use crate::api::error::CoreError;
use crate::util::hash::{bytes_to_hex, derive_key, hex_to_fixed};
use crate::util::rng;

/// Recovery key length in bytes (160 bits).
pub const RECOVERY_KEY_BYTES: usize = 20;

const RECOVERY_KEY_CHARS: usize = 32;
const RECOVERY_KEY_TEXT_LEN: usize = 39;
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Generate a recovery key from the OS CSPRNG and format it as
/// `XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX-XXXX`.
pub fn generate_recovery_key() -> Zeroizing<String> {
	let mut raw = Zeroizing::new([0u8; RECOVERY_KEY_BYTES]);
	rng::fill_bytes(raw.as_mut_slice());
	encode_display(raw.as_slice())
}

/// Parse a user-supplied recovery key: case-insensitive, separators ignored,
/// `I`/`L` → `1` and `O` → `0`.
pub fn parse_recovery_key(input: &str) -> Result<Zeroizing<[u8; RECOVERY_KEY_BYTES]>, CoreError> {
	let mut normalized = Zeroizing::new(String::with_capacity(RECOVERY_KEY_CHARS));
	for character in input.chars() {
		if character.is_whitespace() || character == '-' {
			continue;
		}
		let mapped = match character.to_ascii_uppercase() {
			'I' | 'L' => '1',
			'O' => '0',
			other => other,
		};
		normalized.push(mapped);
	}
	if normalized.is_empty() {
		return Err(CoreError::RecoveryKeyRequired);
	}
	if normalized.chars().count() != RECOVERY_KEY_CHARS {
		return Err(CoreError::RecoveryKeyInvalid);
	}
	let decoded = decode_normalized(normalized.as_str());
	decoded.ok_or(CoreError::RecoveryKeyInvalid)
}

/// X25519 key pair derived from 20 recovery-key bytes.
pub struct RecoveryKeypair {
	secret: StaticSecret,
	public: [u8; 32],
}

impl RecoveryKeypair {
	/// 32-byte X25519 public key (stored as `account.recovery_pub_key`).
	pub fn public_key(&self) -> &[u8; 32] {
		&self.public
	}

	/// Borrow the static secret to open recovery wraps.
	pub fn secret(&self) -> &StaticSecret {
		&self.secret
	}
}

impl fmt::Debug for RecoveryKeypair {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("RecoveryKeypair")
			.field("public_key", &bytes_to_hex(&self.public))
			.finish_non_exhaustive()
	}
}

/// Derive the recovery X25519 key pair from raw recovery-key bytes.
pub fn derive_recovery_keypair(raw: &[u8; RECOVERY_KEY_BYTES]) -> RecoveryKeypair {
	let secret_bytes = Zeroizing::new(derive_key("cb-recovery-x25519-sk", raw));
	let secret = StaticSecret::from(*secret_bytes);
	let public = PublicKey::from(&secret).to_bytes();
	RecoveryKeypair { secret, public }
}

/// Lowercase hex of a recovery X25519 public key.
pub fn recovery_pub_key_hex(pub_key: &[u8; 32]) -> String {
	bytes_to_hex(pub_key)
}

/// Parse the lowercase hex form of a recovery X25519 public key.
pub fn parse_recovery_pub_key_hex(hex: &str) -> Result<[u8; 32], CoreError> {
	hex_to_fixed::<32>(hex)
}

fn encode_display(raw: &[u8]) -> Zeroizing<String> {
	let mut out = Zeroizing::new(String::with_capacity(RECOVERY_KEY_TEXT_LEN));
	let mut buffer: u32 = 0;
	let mut bits: u32 = 0;
	let mut group_position = 0usize;
	for &byte in raw {
		buffer = (buffer << 8) | u32::from(byte);
		bits += 8;
		while bits >= 5 {
			bits -= 5;
			if group_position == 4 {
				out.push('-');
				group_position = 0;
			}
			let index = ((buffer >> bits) & 0x1f) as usize;
			out.push(char::from(ALPHABET[index]));
			group_position += 1;
		}
	}
	out
}

fn decode_normalized(text: &str) -> Option<Zeroizing<[u8; RECOVERY_KEY_BYTES]>> {
	let mut out = Zeroizing::new([0u8; RECOVERY_KEY_BYTES]);
	let mut buffer: u32 = 0;
	let mut bits: u32 = 0;
	let mut produced = 0usize;
	for character in text.chars() {
		let value = crockford_value(character)?;
		buffer = (buffer << 5) | u32::from(value);
		bits += 5;
		if bits >= 8 {
			bits -= 8;
			if produced >= RECOVERY_KEY_BYTES {
				return None;
			}
			out.as_mut_slice()[produced] = ((buffer >> bits) & 0xff) as u8;
			produced += 1;
		}
	}
	if produced == RECOVERY_KEY_BYTES && bits == 0 {
		Some(out)
	} else {
		None
	}
}

fn crockford_value(character: char) -> Option<u8> {
	let candidate = character.to_ascii_uppercase();
	for (index, &symbol) in ALPHABET.iter().enumerate() {
		if char::from(symbol) == candidate {
			return u8::try_from(index).ok();
		}
	}
	None
}

#[cfg(test)]
mod tests {
	use super::*;

	fn parse(text: &str) -> [u8; RECOVERY_KEY_BYTES] {
		match parse_recovery_key(text) {
			Ok(bytes) => *bytes,
			Err(error) => panic!("parse recovery key: {error}"),
		}
	}

	#[test]
	fn crockford_round_trip_and_grouping() {
		let zeros = encode_display(&[0u8; RECOVERY_KEY_BYTES]);
		assert_eq!(zeros.as_str(), "0000-0000-0000-0000-0000-0000-0000-0000");
		assert_eq!(parse(zeros.as_str()), [0u8; RECOVERY_KEY_BYTES]);
		let ones = encode_display(&[0xffu8; RECOVERY_KEY_BYTES]);
		assert_eq!(ones.as_str(), "ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ");
		assert_eq!(parse(ones.as_str()), [0xffu8; RECOVERY_KEY_BYTES]);
		assert_eq!(zeros.len(), RECOVERY_KEY_TEXT_LEN);
		let raw = [0x08u8; RECOVERY_KEY_BYTES];
		let encoded = encode_display(&raw);
		assert_eq!(parse(encoded.as_str()), raw);
	}

	#[test]
	fn parse_normalizes_case_separators_and_ambiguous_letters() {
		let raw = [0x08u8; RECOVERY_KEY_BYTES];
		let encoded = encode_display(&raw);
		let text = encoded.as_str();
		assert!(text.starts_with('1'));
		assert_eq!(parse(&text.to_ascii_lowercase()), raw);
		let spaced = format!("  {}  ", text.replace('-', " "));
		assert_eq!(parse(&spaced), raw);
		let aliased = text.replace('1', "I").replace('0', "o");
		assert_eq!(parse(&aliased), raw);
		assert_eq!(parse(&text.replace('1', "L")), raw);
		assert_eq!(parse(&text.replace('1', "l")), raw);
	}

	#[test]
	fn parse_rejects_missing_or_malformed_keys() {
		let empty = parse_recovery_key("");
		assert!(matches!(empty, Err(CoreError::RecoveryKeyRequired)));
		let blanks = parse_recovery_key("  -  ");
		assert!(matches!(blanks, Err(CoreError::RecoveryKeyRequired)));
		let short = parse_recovery_key(&"0".repeat(31));
		assert!(matches!(short, Err(CoreError::RecoveryKeyInvalid)));
		let long = parse_recovery_key(&"0".repeat(33));
		assert!(matches!(long, Err(CoreError::RecoveryKeyInvalid)));
		let bad_char = parse_recovery_key(&format!("{}U", "0".repeat(31)));
		assert!(matches!(bad_char, Err(CoreError::RecoveryKeyInvalid)));
		let unicode = parse_recovery_key(&format!("{}é", "0".repeat(31)));
		assert!(matches!(unicode, Err(CoreError::RecoveryKeyInvalid)));
	}

	#[test]
	fn generated_keys_are_well_formed_and_random() {
		let first = generate_recovery_key();
		let second = generate_recovery_key();
		assert_eq!(first.len(), RECOVERY_KEY_TEXT_LEN);
		assert_eq!(first.split('-').count(), 8);
		for group in first.split('-') {
			assert_eq!(group.len(), 4);
			assert!(group.bytes().all(|byte| ALPHABET.contains(&byte)));
		}
		assert_ne!(first.as_str(), second.as_str());
		let parsed = parse_recovery_key(first.as_str());
		assert!(parsed.is_ok());
	}

	#[test]
	fn recovery_keypair_is_deterministic_and_hides_secret() {
		let raw = [5u8; RECOVERY_KEY_BYTES];
		let first = derive_recovery_keypair(&raw);
		let second = derive_recovery_keypair(&raw);
		assert_eq!(first.public_key(), second.public_key());
		let other = derive_recovery_keypair(&[6u8; RECOVERY_KEY_BYTES]);
		assert_ne!(first.public_key(), other.public_key());
		let hex = recovery_pub_key_hex(first.public_key());
		let restored = parse_recovery_pub_key_hex(&hex);
		assert_eq!(restored.expect("pub key"), *first.public_key());
		let debug = format!("{first:?}");
		let secret_hex = bytes_to_hex(&first.secret().to_bytes());
		assert!(debug.contains(hex.as_str()));
		assert!(!debug.contains(secret_hex.as_str()));
		let malformed = parse_recovery_pub_key_hex("ABCDEF");
		assert!(matches!(malformed, Err(CoreError::CorruptData { .. })));
	}

	#[test]
	fn derived_keypairs_agree_on_shared_secret() {
		let alice = derive_recovery_keypair(&[1u8; RECOVERY_KEY_BYTES]);
		let bob = derive_recovery_keypair(&[2u8; RECOVERY_KEY_BYTES]);
		let alice_public = PublicKey::from(*alice.public_key());
		let bob_public = PublicKey::from(*bob.public_key());
		let alice_shared = alice.secret().diffie_hellman(&bob_public);
		let bob_shared = bob.secret().diffie_hellman(&alice_public);
		assert_eq!(alice_shared.as_bytes(), bob_shared.as_bytes());
		assert!(alice_shared.was_contributory());
	}
}
