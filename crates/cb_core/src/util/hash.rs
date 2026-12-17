#![allow(
	clippy::disallowed_methods,
	clippy::disallowed_types,
	reason = "G1 BLAKE3 唯一出口"
)]

use crate::api::error::CoreError;

/// SHA-512 alias exported solely for the locked OPAQUE TripleDh<Ristretto255, Sha512> suite (G1).
pub type OpaqueSha512 = sha2::Sha512;

/// `bao-tree` root hash alias exported from `util::hash` so other modules never reference `blake3::` directly (G1).
pub type BaoHash = bao_tree::blake3::Hash;

/// 32-byte BLAKE3 root hash newtype.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Blake3Hash([u8; 32]);

impl Blake3Hash {
	pub fn from_bytes(bytes: [u8; 32]) -> Self {
		Self(bytes)
	}

	pub fn as_bytes(&self) -> &[u8; 32] {
		&self.0
	}

	/// Lowercase, 64-character hex representation.
	pub fn to_hex(&self) -> String {
		hex_lower(&self.0)
	}

	pub fn from_hex(hex: &str) -> Result<Self, String> {
		let bytes = hex.as_bytes();
		if bytes.len() != 64 {
			return Err(format!("expected 64 hex characters, got {}", bytes.len()));
		}
		let mut out = [0u8; 32];
		for (index, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
			let high = decode_nibble(pair[0])
				.ok_or_else(|| format!("invalid hex character at position {}", index * 2))?;
			let low = decode_nibble(pair[1])
				.ok_or_else(|| format!("invalid hex character at position {}", index * 2 + 1))?;
			out[index] = (high << 4) | low;
		}
		Ok(Self(out))
	}
}

pub fn blake3_hash(data: &[u8]) -> Blake3Hash {
	Blake3Hash(*blake3::hash(data).as_bytes())
}

pub fn blake3_derive_key(context: &str, key_material: &[u8]) -> [u8; 32] {
	blake3::derive_key(context, key_material)
}

/// Derive a 32-byte key from `key_material` under the given BLAKE3 context.
pub fn derive_key(context: &str, key_material: &[u8]) -> [u8; 32] {
	blake3::derive_key(context, key_material)
}

/// Hash a sequence of byte slices with a single BLAKE3 hasher.
pub fn hash_slices(parts: &[&[u8]]) -> [u8; 32] {
	let mut hasher = blake3::Hasher::new();
	for &part in parts {
		hasher.update(part);
	}
	*hasher.finalize().as_bytes()
}

pub fn blake3_keyed_hash(key: &[u8; 32], data: &[u8]) -> Blake3Hash {
	Blake3Hash(*blake3::keyed_hash(key, data).as_bytes())
}

/// Compute a 32-byte keyed BLAKE3 MAC over concatenated slices.
pub fn keyed_hash_slices(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
	let mut hasher = blake3::Hasher::new_keyed(key);
	for &part in parts {
		hasher.update(part);
	}
	*hasher.finalize().as_bytes()
}

/// Convert a 32-byte root hash into a `bao-tree` hash (G1 single blake3 exit).
pub fn to_bao_hash(bytes: [u8; 32]) -> BaoHash {
	bao_tree::blake3::Hash::from_bytes(bytes)
}

pub struct Blake3Hasher(blake3::Hasher);

impl Blake3Hasher {
	pub fn new() -> Self {
		Self(blake3::Hasher::new())
	}

	pub fn update(&mut self, data: &[u8]) {
		self.0.update(data);
	}

	pub fn finalize(&self) -> Blake3Hash {
		Blake3Hash(*self.0.finalize().as_bytes())
	}
}

impl Default for Blake3Hasher {
	fn default() -> Self {
		Self::new()
	}
}

pub fn hex_lower(bytes: &[u8]) -> String {
	const DIGITS: &[u8; 16] = b"0123456789abcdef";
	let mut out = String::with_capacity(bytes.len() * 2);
	for &byte in bytes {
		out.push(char::from(DIGITS[usize::from(byte >> 4)]));
		out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
	}
	out
}

/// Lowercase hexadecimal encoding of `bytes`.
pub fn bytes_to_hex(bytes: &[u8]) -> String {
	hex_lower(bytes)
}

/// Decode exactly `2 * N` canonical lowercase hex characters into `N` bytes.
///
/// Uppercase characters are rejected so persisted text has one canonical form.
pub fn hex_to_fixed<const N: usize>(hex: &str) -> Result<[u8; N], CoreError> {
	let bytes = hex.as_bytes();
	if bytes.len() != N * 2 {
		return Err(corrupt(
			"hex length does not match the requested byte count",
		));
	}
	let mut out = [0u8; N];
	for (index, pair) in bytes.as_chunks::<2>().0.iter().enumerate() {
		let high = decode_nibble_lower(pair[0])
			.ok_or_else(|| corrupt("invalid lowercase hex character"))?;
		let low = decode_nibble_lower(pair[1])
			.ok_or_else(|| corrupt("invalid lowercase hex character"))?;
		out[index] = (high << 4) | low;
	}
	Ok(out)
}

fn corrupt(reason: &str) -> CoreError {
	CoreError::CorruptData {
		reason: reason.to_owned(),
	}
}

fn decode_nibble_lower(byte: u8) -> Option<u8> {
	match byte {
		b'0'..=b'9' => Some(byte - b'0'),
		b'a'..=b'f' => Some(byte - b'a' + 10),
		_ => None,
	}
}

fn decode_nibble(byte: u8) -> Option<u8> {
	match byte {
		b'0'..=b'9' => Some(byte - b'0'),
		b'a'..=b'f' => Some(byte - b'a' + 10),
		b'A'..=b'F' => Some(byte - b'A' + 10),
		_ => None,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn hex_helpers_round_trip_fixed_sizes() {
		let text = "000102031020304055aabbccddeeff7f";
		let decoded = hex_to_fixed::<16>(text).expect("decode 16 bytes");
		assert_eq!(bytes_to_hex(&decoded), text);
		let byte = hex_to_fixed::<1>("ab").expect("decode one byte");
		assert_eq!(byte, [0xabu8]);
		let hash = blake3_hash(b"clipbridge");
		assert_eq!(bytes_to_hex(hash.as_bytes()), hash.to_hex());
	}

	#[test]
	fn hex_to_fixed_rejects_bad_length_and_uppercase() {
		let short = hex_to_fixed::<16>("0001");
		assert!(matches!(short, Err(CoreError::CorruptData { .. })));
		let uppercase = hex_to_fixed::<1>("AB");
		assert!(matches!(uppercase, Err(CoreError::CorruptData { .. })));
		let invalid = hex_to_fixed::<1>("0g");
		assert!(matches!(invalid, Err(CoreError::CorruptData { .. })));
		let odd = hex_to_fixed::<1>("abc");
		assert!(matches!(odd, Err(CoreError::CorruptData { .. })));
	}

	#[test]
	fn hash_slices_matches_joined_input_and_derive_key_is_context_bound() {
		let split = hash_slices(&[&b"clip"[..], &b"bridge"[..]]);
		let joined = hash_slices(&[&b"clipbridge"[..]]);
		assert_eq!(split, joined);
		let first = derive_key("cb-test-context", b"material");
		let second = derive_key("cb-test-context", b"material");
		let other = derive_key("cb-other-context", b"material");
		assert_eq!(first, second);
		assert_ne!(first, other);
	}
}
