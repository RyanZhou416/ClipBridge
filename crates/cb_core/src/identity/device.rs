//! Per-Profile device identity: 32-byte Ed25519 seed, derived public key and
//! 64-character lowercase hex `endpoint_id` (§4.3.2).
//!
//! The seed never appears in `Debug` output or error text; the struct owns it
//! inside `Zeroizing` so drop zeroizes the memory copy.

use std::fmt;

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use zeroize::Zeroizing;

use crate::api::error::CoreError;
use crate::util::hash::bytes_to_hex;
use crate::util::rng;

/// Ed25519 seed length in bytes.
pub const DEVICE_KEY_SEED_LEN: usize = 32;

/// Ed25519 device identity; `endpoint_id` is the public key in lowercase hex.
pub struct DeviceIdentity {
	seed: Zeroizing<[u8; DEVICE_KEY_SEED_LEN]>,
	public_key: [u8; 32],
	endpoint_id: String,
}

impl DeviceIdentity {
	/// Generate a fresh identity from the OS CSPRNG.
	pub fn generate() -> Self {
		let mut seed = Zeroizing::new([0u8; DEVICE_KEY_SEED_LEN]);
		rng::fill_bytes(seed.as_mut_slice());
		Self::build(seed)
	}

	/// Build an identity from a stored 32-byte seed; any other length is
	/// `DeviceKeyInvalid`.
	pub fn from_seed_slice(bytes: &[u8]) -> Result<Self, CoreError> {
		if bytes.len() != DEVICE_KEY_SEED_LEN {
			let reason = format!(
				"device key seed must be {DEVICE_KEY_SEED_LEN} bytes, got {}",
				bytes.len()
			);
			return Err(CoreError::DeviceKeyInvalid { reason });
		}
		let mut seed = Zeroizing::new([0u8; DEVICE_KEY_SEED_LEN]);
		seed.as_mut_slice().copy_from_slice(bytes);
		Ok(Self::build(seed))
	}

	/// Borrow the raw seed for persistence in the OS key store.
	pub fn seed_bytes(&self) -> &[u8; DEVICE_KEY_SEED_LEN] {
		&self.seed
	}

	/// Borrow the Ed25519 public key.
	pub fn public_key_bytes(&self) -> &[u8; 32] {
		&self.public_key
	}

	/// 64-character lowercase hex of the public key.
	pub fn endpoint_id(&self) -> &str {
		&self.endpoint_id
	}

	/// Sign `message` with this device's Ed25519 private key.
	pub fn sign(&self, message: &[u8]) -> [u8; 64] {
		let signing_key = SigningKey::from_bytes(&self.seed);
		signing_key.sign(message).to_bytes()
	}

	/// Verify an Ed25519 signature produced by `public_key`.
	pub fn verify_signature(public_key: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
		let Ok(verifying_key) = VerifyingKey::from_bytes(public_key) else {
			return false;
		};
		let sig = Signature::from_bytes(signature);
		verifying_key.verify(message, &sig).is_ok()
	}

	fn build(seed: Zeroizing<[u8; DEVICE_KEY_SEED_LEN]>) -> Self {
		let signing_key = SigningKey::from_bytes(&seed);
		let public_key = signing_key.verifying_key().to_bytes();
		let endpoint_id = bytes_to_hex(&public_key);
		Self {
			seed,
			public_key,
			endpoint_id,
		}
	}
}

impl fmt::Debug for DeviceIdentity {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter
			.debug_struct("DeviceIdentity")
			.field("endpoint_id", &self.endpoint_id)
			.finish_non_exhaustive()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	use crate::util::hash::hex_to_fixed;

	#[test]
	fn derives_endpoint_id_from_ed25519_seed() {
		let seed_result =
			hex_to_fixed::<32>("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
		let seed = seed_result.expect("seed hex");
		let identity = DeviceIdentity::from_seed_slice(&seed).expect("seed");
		let expected = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
		assert_eq!(bytes_to_hex(identity.public_key_bytes()), expected);
		assert_eq!(identity.endpoint_id(), expected);
		assert_eq!(identity.seed_bytes(), &seed);
	}

	#[test]
	fn generated_identities_are_unique_and_well_formed() {
		let first = DeviceIdentity::generate();
		let second = DeviceIdentity::generate();
		assert_eq!(first.endpoint_id().len(), 64);
		assert!(first.endpoint_id().chars().all(|c| c.is_ascii_hexdigit()));
		assert!(first.endpoint_id().chars().all(|c| !c.is_ascii_uppercase()));
		assert_ne!(first.endpoint_id(), second.endpoint_id());
		assert_ne!(first.seed_bytes(), second.seed_bytes());
		let debug = format!("{first:?}");
		let seed_hex = bytes_to_hex(first.seed_bytes());
		assert!(debug.contains(first.endpoint_id()));
		assert!(!debug.contains(seed_hex.as_str()));
	}

	#[test]
	fn rejects_invalid_seed_lengths_and_round_trips() {
		for length in [0usize, 31, 33] {
			let bytes = vec![0u8; length];
			let result = DeviceIdentity::from_seed_slice(&bytes);
			assert!(matches!(result, Err(CoreError::DeviceKeyInvalid { .. })));
		}
		let identity = DeviceIdentity::generate();
		let seed = *identity.seed_bytes();
		let restored = DeviceIdentity::from_seed_slice(&seed).expect("restore");
		assert_eq!(restored.endpoint_id(), identity.endpoint_id());
		assert_eq!(restored.public_key_bytes(), identity.public_key_bytes());
	}
}
