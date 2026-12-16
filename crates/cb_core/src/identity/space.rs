//! Space-layer keys: the random `SpaceKey`, its `space_key_id`, and the
//! account/recovery double wrap (核心文档 §4.3.4).
//!
//! 安全边界声明：本地 `state.db` 中的 `clipboard_items`、
//! `item_representations`、Blob CAS 与任务表是**明文**的，便利本机性能与崩溃
//! 恢复；本地静态机密性依赖操作系统磁盘加密与 Profile 目录权限。`SpaceKey`/
//! `AccountRootKey` 保护的是 OpLog 载荷、密钥包裹与未来云端上传；不得宣称它们
//! 加密了所有本地数据。
//!
//! 包裹格式与 AAD 必须与 §4.3.4 逐字节一致；AAD 绝不包含 `account_key_epoch`。

use std::fmt;

use chacha20poly1305::{
	aead::{Aead, KeyInit, Payload},
	XChaCha20Poly1305, XNonce,
};
use subtle::ConstantTimeEq;
use x25519_dalek::{EphemeralSecret, PublicKey, SharedSecret, StaticSecret};
use zeroize::{Zeroize, Zeroizing};

use crate::api::error::CoreError;
use crate::identity::account::AccountRootKey;
use crate::util::hash::{derive_key, hash_slices};
use crate::util::rng;

/// Default space identifier.
pub const DEFAULT_SPACE_ID: &str = "default";
/// Default space display name.
pub const DEFAULT_SPACE_NAME: &str = "Default";
/// Version byte that prefixes every wrapped space key.
pub const WRAP_VERSION: u8 = 0x01;
/// `wrapped_by_account` length: version + nonce + ciphertext + tag.
pub const WRAPPED_ACCOUNT_LEN: usize = 73;
/// `wrapped_by_recovery` length: version + ephemeral public key + nonce +
/// ciphertext + tag.
pub const WRAPPED_RECOVERY_LEN: usize = 105;

const SPACE_KEY_LEN: usize = 32;
const SPACE_KEY_ID_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
const WRAP_AAD_PREFIX: &[u8] = b"cb-space-wrap";
const SPACE_KEY_ID_PREFIX: &[u8] = b"cb-space-key-id";
const WRAP_KIND_ACCOUNT: u8 = 1;
const WRAP_KIND_RECOVERY: u8 = 2;

/// 32-byte random per-space data key; zeroized on drop and never printed.
pub struct SpaceKey(Zeroizing<[u8; SPACE_KEY_LEN]>);

impl SpaceKey {
	/// Generate a fresh random key from the OS CSPRNG.
	pub fn generate() -> Self {
		let mut bytes = Zeroizing::new([0u8; SPACE_KEY_LEN]);
		rng::fill_bytes(bytes.as_mut_slice());
		Self(bytes)
	}

	/// Wrap existing key bytes (for example after opening a stored wrap).
	pub fn from_bytes(bytes: [u8; SPACE_KEY_LEN]) -> Self {
		Self(Zeroizing::new(bytes))
	}

	/// Borrow the raw key bytes.
	pub fn as_bytes(&self) -> &[u8; SPACE_KEY_LEN] {
		&self.0
	}

	/// `space_key_id = BLAKE3("cb-space-key-id" || space_key)[0..16]`.
	pub fn key_id(&self) -> [u8; SPACE_KEY_ID_LEN] {
		let digest = hash_slices(&[SPACE_KEY_ID_PREFIX, &self.as_bytes()[..]]);
		let mut key_id = [0u8; SPACE_KEY_ID_LEN];
		key_id.copy_from_slice(&digest[..SPACE_KEY_ID_LEN]);
		key_id
	}
}

impl fmt::Debug for SpaceKey {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str("SpaceKey([REDACTED])")
	}
}

/// AAD inputs bound to one stored `spaces` row. `account_key_epoch` is
/// intentionally absent.
#[derive(Debug, Clone, Copy)]
pub struct SpaceWrapMeta<'a> {
	pub space_id: &'a str,
	pub space_epoch: u64,
	pub created_ms: i64,
	pub space_key_id: [u8; SPACE_KEY_ID_LEN],
}

/// Build the canonical length-prefixed AAD for a space-key wrap.
///
/// `kind` is 1 (account wrap) or 2 (recovery wrap); every integer is big-endian.
pub fn wrap_aad(kind: u8, meta: &SpaceWrapMeta<'_>) -> Result<Vec<u8>, CoreError> {
	if !matches!(kind, WRAP_KIND_ACCOUNT | WRAP_KIND_RECOVERY) {
		return Err(invalid(
			"space wrap kind must be 1 (account) or 2 (recovery)",
		));
	}
	let space_id_bytes = meta.space_id.as_bytes();
	let Ok(space_id_len) = u16::try_from(space_id_bytes.len()) else {
		return Err(invalid("space_id must fit in 65535 UTF-8 bytes"));
	};
	let capacity = WRAP_AAD_PREFIX.len() + 1 + 2 + space_id_bytes.len() + 8 + 8 + 16;
	let mut aad = Vec::with_capacity(capacity);
	aad.extend_from_slice(WRAP_AAD_PREFIX);
	aad.push(kind);
	aad.extend_from_slice(&space_id_len.to_be_bytes());
	aad.extend_from_slice(space_id_bytes);
	aad.extend_from_slice(&meta.space_epoch.to_be_bytes());
	aad.extend_from_slice(&(meta.created_ms as u64).to_be_bytes());
	aad.extend_from_slice(&meta.space_key_id);
	Ok(aad)
}

/// Wrap `space_key` with the account root key:
/// `0x01 || nonce(24) || ciphertext(32) || tag(16)` (73 bytes).
pub fn wrap_with_account(
	ark: &AccountRootKey,
	space_key: &SpaceKey,
	meta: &SpaceWrapMeta<'_>,
) -> Result<[u8; WRAPPED_ACCOUNT_LEN], CoreError> {
	let wrap_key = Zeroizing::new(derive_key("cb-wrap-account", ark.as_bytes()));
	let cipher = xchacha_cipher(&wrap_key)?;
	let aad = wrap_aad(WRAP_KIND_ACCOUNT, meta)?;
	let mut nonce_bytes = [0u8; NONCE_LEN];
	rng::fill_bytes(&mut nonce_bytes);
	let nonce = XNonce::from_slice(&nonce_bytes);
	let payload = Payload {
		msg: &space_key.as_bytes()[..],
		aad: aad.as_slice(),
	};
	let ciphertext = match cipher.encrypt(nonce, payload) {
		Ok(ciphertext) => ciphertext,
		Err(_) => return Err(internal("account space wrap encryption failed")),
	};
	if ciphertext.len() != SPACE_KEY_LEN + TAG_LEN {
		return Err(internal("account space wrap ciphertext length is invalid"));
	}
	let mut wrapped = [0u8; WRAPPED_ACCOUNT_LEN];
	wrapped[0] = WRAP_VERSION;
	wrapped[1..25].copy_from_slice(&nonce_bytes);
	wrapped[25..WRAPPED_ACCOUNT_LEN].copy_from_slice(&ciphertext);
	Ok(wrapped)
}

/// Open `wrapped_by_account` (73 bytes, version `0x01`) and verify that the
/// recovered key matches `meta.space_key_id`.
pub fn unwrap_with_account(
	ark: &AccountRootKey,
	wrapped: &[u8],
	meta: &SpaceWrapMeta<'_>,
) -> Result<SpaceKey, CoreError> {
	if wrapped.len() != WRAPPED_ACCOUNT_LEN || wrapped[0] != WRAP_VERSION {
		return Err(corrupt(
			"wrapped_by_account must be 73 bytes at version 0x01",
		));
	}
	let wrap_key = Zeroizing::new(derive_key("cb-wrap-account", ark.as_bytes()));
	let cipher = xchacha_cipher(&wrap_key)?;
	let aad = wrap_aad(WRAP_KIND_ACCOUNT, meta)?;
	let nonce = XNonce::from_slice(&wrapped[1..25]);
	let payload = Payload {
		msg: &wrapped[25..WRAPPED_ACCOUNT_LEN],
		aad: aad.as_slice(),
	};
	let plaintext = match cipher.decrypt(nonce, payload) {
		Ok(plaintext) => Zeroizing::new(plaintext),
		Err(_) => return Err(CoreError::InvalidCredentials),
	};
	space_key_from_plaintext(plaintext.as_slice(), meta)
}

/// Wrap `space_key` with the recovery public key:
/// `0x01 || ephem_pk(32) || nonce(24) || ciphertext(32) || tag(16)` (105 bytes).
///
/// This wrap is local-storage only and must never be sent over the network.
pub fn wrap_with_recovery(
	recovery_pub_key: &[u8; 32],
	space_key: &SpaceKey,
	meta: &SpaceWrapMeta<'_>,
) -> Result<[u8; WRAPPED_RECOVERY_LEN], CoreError> {
	let ephemeral_sk = EphemeralSecret::random_from_rng(rand::rngs::OsRng);
	let ephemeral_public = PublicKey::from(&ephemeral_sk);
	let recovery_public = PublicKey::from(*recovery_pub_key);
	let shared = ephemeral_sk.diffie_hellman(&recovery_public);
	if !shared.was_contributory() {
		return Err(corrupt("x25519 shared secret is not contributory"));
	}
	let ephemeral_public_bytes = ephemeral_public.to_bytes();
	let wrap_key = recovery_wrap_key(&shared, &ephemeral_public_bytes, recovery_pub_key);
	let cipher = xchacha_cipher(&wrap_key)?;
	let aad = wrap_aad(WRAP_KIND_RECOVERY, meta)?;
	let mut nonce_bytes = [0u8; NONCE_LEN];
	rng::fill_bytes(&mut nonce_bytes);
	let nonce = XNonce::from_slice(&nonce_bytes);
	let payload = Payload {
		msg: &space_key.as_bytes()[..],
		aad: aad.as_slice(),
	};
	let ciphertext = match cipher.encrypt(nonce, payload) {
		Ok(ciphertext) => ciphertext,
		Err(_) => return Err(internal("recovery space wrap encryption failed")),
	};
	if ciphertext.len() != SPACE_KEY_LEN + TAG_LEN {
		return Err(internal("recovery space wrap ciphertext length is invalid"));
	}
	let mut wrapped = [0u8; WRAPPED_RECOVERY_LEN];
	wrapped[0] = WRAP_VERSION;
	wrapped[1..33].copy_from_slice(&ephemeral_public_bytes);
	wrapped[33..57].copy_from_slice(&nonce_bytes);
	wrapped[57..WRAPPED_RECOVERY_LEN].copy_from_slice(&ciphertext);
	Ok(wrapped)
}

/// Open `wrapped_by_recovery` (105 bytes, version `0x01`) and verify that the
/// recovered key matches `meta.space_key_id`.
pub fn unwrap_with_recovery(
	recovery_sk: &StaticSecret,
	recovery_pub_key: &[u8; 32],
	wrapped: &[u8],
	meta: &SpaceWrapMeta<'_>,
) -> Result<SpaceKey, CoreError> {
	if wrapped.len() != WRAPPED_RECOVERY_LEN || wrapped[0] != WRAP_VERSION {
		return Err(corrupt(
			"wrapped_by_recovery must be 105 bytes at version 0x01",
		));
	}
	let mut ephemeral_public_bytes = [0u8; 32];
	ephemeral_public_bytes.copy_from_slice(&wrapped[1..33]);
	let ephemeral_public = PublicKey::from(ephemeral_public_bytes);
	let shared = recovery_sk.diffie_hellman(&ephemeral_public);
	if !shared.was_contributory() {
		return Err(corrupt("x25519 shared secret is not contributory"));
	}
	let wrap_key = recovery_wrap_key(&shared, &ephemeral_public_bytes, recovery_pub_key);
	let cipher = xchacha_cipher(&wrap_key)?;
	let aad = wrap_aad(WRAP_KIND_RECOVERY, meta)?;
	let nonce = XNonce::from_slice(&wrapped[33..57]);
	let payload = Payload {
		msg: &wrapped[57..WRAPPED_RECOVERY_LEN],
		aad: aad.as_slice(),
	};
	let plaintext = match cipher.decrypt(nonce, payload) {
		Ok(plaintext) => Zeroizing::new(plaintext),
		Err(_) => return Err(CoreError::InvalidCredentials),
	};
	space_key_from_plaintext(plaintext.as_slice(), meta)
}

fn space_key_from_plaintext(
	plaintext: &[u8],
	meta: &SpaceWrapMeta<'_>,
) -> Result<SpaceKey, CoreError> {
	if plaintext.len() != SPACE_KEY_LEN {
		return Err(corrupt("unwrapped space key must be 32 bytes"));
	}
	let mut bytes = [0u8; SPACE_KEY_LEN];
	bytes.copy_from_slice(plaintext);
	let space_key = SpaceKey::from_bytes(bytes);
	bytes.zeroize();
	let computed = space_key.key_id();
	if !bool::from(computed[..].ct_eq(&meta.space_key_id[..])) {
		return Err(corrupt("unwrapped space key does not match space_key_id"));
	}
	Ok(space_key)
}

fn recovery_wrap_key(
	shared: &SharedSecret,
	ephemeral_public: &[u8; 32],
	recovery_public: &[u8; 32],
) -> Zeroizing<[u8; SPACE_KEY_LEN]> {
	let mut key_material = Zeroizing::new(Vec::with_capacity(96));
	key_material.extend_from_slice(shared.as_bytes());
	key_material.extend_from_slice(ephemeral_public);
	key_material.extend_from_slice(recovery_public);
	Zeroizing::new(derive_key("cb-wrap-recovery", key_material.as_slice()))
}

fn xchacha_cipher(key: &[u8; SPACE_KEY_LEN]) -> Result<XChaCha20Poly1305, CoreError> {
	match XChaCha20Poly1305::new_from_slice(key) {
		Ok(cipher) => Ok(cipher),
		Err(_) => Err(internal("space wrap key must be 32 bytes")),
	}
}

fn invalid(reason: &str) -> CoreError {
	CoreError::InvalidArgument {
		reason: reason.to_owned(),
	}
}

fn internal(reason: &str) -> CoreError {
	CoreError::Internal {
		reason: reason.to_owned(),
	}
}

fn corrupt(reason: &str) -> CoreError {
	CoreError::CorruptData {
		reason: reason.to_owned(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	use crate::identity::recovery::derive_recovery_keypair;

	const UID: &str = "alice@example.com";
	const PASSWORD: &str = "correct horse battery staple";

	fn ark() -> AccountRootKey {
		match AccountRootKey::derive(UID, PASSWORD) {
			Ok(key) => key,
			Err(error) => panic!("derive account root key: {error}"),
		}
	}

	fn meta_for(space_key: &SpaceKey) -> SpaceWrapMeta<'static> {
		SpaceWrapMeta {
			space_id: DEFAULT_SPACE_ID,
			space_epoch: 7,
			created_ms: 1_700_000_000_000,
			space_key_id: space_key.key_id(),
		}
	}

	#[test]
	fn space_key_id_and_debug_redaction() {
		let key = SpaceKey::generate();
		let id = key.key_id();
		let digest = hash_slices(&[SPACE_KEY_ID_PREFIX, &key.as_bytes()[..]]);
		assert_eq!(id.as_slice(), &digest[..16]);
		assert_eq!(format!("{key:?}"), "SpaceKey([REDACTED])");
		let other = SpaceKey::generate();
		assert_ne!(key.as_bytes(), other.as_bytes());
	}

	#[test]
	fn wrap_aad_is_length_prefixed_and_big_endian() {
		let key_id = [0x11u8; SPACE_KEY_ID_LEN];
		let meta = SpaceWrapMeta {
			space_id: "default",
			space_epoch: 0x0102_0304_0506_0708,
			created_ms: 0x0a0b_0c0d_0e0f_1011,
			space_key_id: key_id,
		};
		let aad_result = wrap_aad(WRAP_KIND_ACCOUNT, &meta);
		let aad = aad_result.expect("build aad");
		let mut expected = Vec::new();
		expected.extend_from_slice(b"cb-space-wrap");
		expected.push(1);
		expected.extend_from_slice(&7u16.to_be_bytes());
		expected.extend_from_slice(b"default");
		expected.extend_from_slice(&0x0102_0304_0506_0708u64.to_be_bytes());
		expected.extend_from_slice(&0x0a0b_0c0d_0e0f_1011u64.to_be_bytes());
		expected.extend_from_slice(&key_id);
		assert_eq!(aad, expected);
		assert_eq!(aad.len(), 55);
		let recovery = wrap_aad(WRAP_KIND_RECOVERY, &meta);
		assert!(recovery.is_ok());
		assert_ne!(aad, recovery.expect("aad"));
		let invalid_kind = wrap_aad(3, &meta);
		assert!(matches!(
			invalid_kind,
			Err(CoreError::InvalidArgument { .. })
		));
		let long_id = "a".repeat(65536);
		let long_meta = SpaceWrapMeta {
			space_id: long_id.as_str(),
			space_epoch: 0,
			created_ms: 0,
			space_key_id: key_id,
		};
		let too_long = wrap_aad(WRAP_KIND_ACCOUNT, &long_meta);
		assert!(matches!(too_long, Err(CoreError::InvalidArgument { .. })));
	}

	#[test]
	fn account_wrap_round_trip_and_rejections() {
		let ark_key = ark();
		let space_key = SpaceKey::generate();
		let meta = meta_for(&space_key);
		let wrap_result = wrap_with_account(&ark_key, &space_key, &meta);
		let wrapped = wrap_result.expect("wrap account");
		assert_eq!(wrapped.len(), WRAPPED_ACCOUNT_LEN);
		assert_eq!(wrapped[0], WRAP_VERSION);
		let unwrap_result = unwrap_with_account(&ark_key, &wrapped, &meta);
		let unwrapped = unwrap_result.expect("unwrap account");
		assert_eq!(unwrapped.as_bytes(), space_key.as_bytes());

		let wrong_ark = match AccountRootKey::derive(UID, "another long passphrase 42!") {
			Ok(key) => key,
			Err(error) => panic!("derive wrong ark: {error}"),
		};
		let wrong_result = unwrap_with_account(&wrong_ark, &wrapped, &meta);
		assert!(matches!(wrong_result, Err(CoreError::InvalidCredentials)));

		let mut tampered = wrapped;
		tampered[40] ^= 0x01;
		let tampered_result = unwrap_with_account(&ark_key, &tampered, &meta);
		assert!(matches!(
			tampered_result,
			Err(CoreError::InvalidCredentials)
		));

		let mut tampered_nonce = wrapped;
		tampered_nonce[1] ^= 0x01;
		let nonce_result = unwrap_with_account(&ark_key, &tampered_nonce, &meta);
		assert!(matches!(nonce_result, Err(CoreError::InvalidCredentials)));

		let wrong_aad = SpaceWrapMeta {
			space_epoch: 8,
			..meta
		};
		let aad_result = unwrap_with_account(&ark_key, &wrapped, &wrong_aad);
		assert!(matches!(aad_result, Err(CoreError::InvalidCredentials)));

		let mut bad_version = wrapped;
		bad_version[0] = 0x02;
		let version_result = unwrap_with_account(&ark_key, &bad_version, &meta);
		assert!(matches!(version_result, Err(CoreError::CorruptData { .. })));

		let short_result = unwrap_with_account(&ark_key, &wrapped[..72], &meta);
		assert!(matches!(short_result, Err(CoreError::CorruptData { .. })));

		let mut wrong_meta = meta;
		wrong_meta.space_key_id = [0u8; SPACE_KEY_ID_LEN];
		let mismatched_result = wrap_with_account(&ark_key, &space_key, &wrong_meta);
		let mismatched = mismatched_result.expect("wrap mismatched");
		let mismatch_check = unwrap_with_account(&ark_key, &mismatched, &wrong_meta);
		assert!(matches!(mismatch_check, Err(CoreError::CorruptData { .. })));
	}

	#[test]
	fn recovery_wrap_round_trip_and_rejections() {
		let recovery = derive_recovery_keypair(&[7u8; 20]);
		let other_recovery = derive_recovery_keypair(&[8u8; 20]);
		let space_key = SpaceKey::generate();
		let meta = meta_for(&space_key);
		let wrap_result = wrap_with_recovery(recovery.public_key(), &space_key, &meta);
		let wrapped = wrap_result.expect("wrap recovery");
		assert_eq!(wrapped.len(), WRAPPED_RECOVERY_LEN);
		assert_eq!(wrapped[0], WRAP_VERSION);
		let secret = recovery.secret();
		let public = recovery.public_key();
		let unwrap_result = unwrap_with_recovery(secret, public, &wrapped, &meta);
		let unwrapped = unwrap_result.expect("unwrap recovery");
		assert_eq!(unwrapped.as_bytes(), space_key.as_bytes());

		let wrong_result = unwrap_with_recovery(
			other_recovery.secret(),
			other_recovery.public_key(),
			&wrapped,
			&meta,
		);
		assert!(matches!(wrong_result, Err(CoreError::InvalidCredentials)));

		let mut tampered = wrapped;
		tampered[60] ^= 0x01;
		let tampered_result = unwrap_with_recovery(secret, public, &tampered, &meta);
		assert!(matches!(
			tampered_result,
			Err(CoreError::InvalidCredentials)
		));

		let wrong_meta = SpaceWrapMeta {
			created_ms: meta.created_ms + 1,
			..meta
		};
		let aad_result = unwrap_with_recovery(secret, public, &wrapped, &wrong_meta);
		assert!(matches!(aad_result, Err(CoreError::InvalidCredentials)));

		let mut bad_version = wrapped;
		bad_version[0] = 0x00;
		let version_result = unwrap_with_recovery(secret, public, &bad_version, &meta);
		assert!(matches!(version_result, Err(CoreError::CorruptData { .. })));

		let short_result = unwrap_with_recovery(secret, public, &wrapped[..104], &meta);
		assert!(matches!(short_result, Err(CoreError::CorruptData { .. })));

		let mut zero_ephemeral = wrapped;
		zero_ephemeral[1..33].fill(0);
		let zero_result = unwrap_with_recovery(secret, public, &zero_ephemeral, &meta);
		assert!(matches!(zero_result, Err(CoreError::CorruptData { .. })));

		let zero_public = [0u8; 32];
		let non_contributory = wrap_with_recovery(&zero_public, &space_key, &meta);
		assert!(matches!(
			non_contributory,
			Err(CoreError::CorruptData { .. })
		));
	}

	#[test]
	fn account_and_recovery_wraps_share_one_space_key() {
		let ark_key = ark();
		let recovery = derive_recovery_keypair(&[9u8; 20]);
		let space_key = SpaceKey::generate();
		let meta = meta_for(&space_key);
		let account_result = wrap_with_account(&ark_key, &space_key, &meta);
		let account_wrap = account_result.expect("wrap account");
		let recovery_result = wrap_with_recovery(recovery.public_key(), &space_key, &meta);
		let recovery_wrap = recovery_result.expect("wrap recovery");
		let from_account_result = unwrap_with_account(&ark_key, &account_wrap, &meta);
		let from_account = from_account_result.expect("unwrap account");
		let secret = recovery.secret();
		let public = recovery.public_key();
		let from_recovery_result = unwrap_with_recovery(secret, public, &recovery_wrap, &meta);
		let from_recovery = from_recovery_result.expect("unwrap recovery");
		assert_eq!(from_account.as_bytes(), from_recovery.as_bytes());
		assert_eq!(from_account.key_id(), meta.space_key_id);
	}
}
