use rand::rngs::OsRng;
use rand::RngCore;

/// Fill `dest` with OS-provided cryptographically secure random bytes.
pub fn fill_bytes(dest: &mut [u8]) {
	OsRng.fill_bytes(dest);
}

pub fn random_u64() -> u64 {
	OsRng.next_u64()
}
