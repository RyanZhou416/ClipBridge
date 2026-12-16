#![allow(
	clippy::disallowed_methods,
	clippy::disallowed_types,
	reason = "G1 BLAKE3 唯一出口"
)]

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

pub fn blake3_keyed_hash(key: &[u8; 32], data: &[u8]) -> Blake3Hash {
	Blake3Hash(*blake3::keyed_hash(key, data).as_bytes())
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

fn decode_nibble(byte: u8) -> Option<u8> {
	match byte {
		b'0'..=b'9' => Some(byte - b'0'),
		b'a'..=b'f' => Some(byte - b'a' + 10),
		b'A'..=b'F' => Some(byte - b'A' + 10),
		_ => None,
	}
}
