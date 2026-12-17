//! Cryptography helpers for encrypted data backups and `CBID` identity bundles (§4.5.8).

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::Path;

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use zeroize::Zeroizing;

use crate::api::error::CoreError;
use crate::domain::maintenance::io_err;
use crate::identity::account::{canonicalize_password, validate_new_password};
use crate::store::TempFileGuard;
use crate::util::id::new_uuid_v7;
use crate::util::rng;

/// Argon2id memory cost in KiB (64 MiB).
pub const KDF_MEM_KIB: u32 = 65536;
/// Argon2id iteration count.
pub const KDF_TIME: u32 = 3;
/// Argon2id parallelism factor.
pub const KDF_PARALLELISM: u32 = 1;

const KEY_LEN: usize = 32;
const SALT_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;

const BACKUP_FILE_VERSION: u8 = 0x01;
const BACKUP_FILE_AAD_PREFIX: &[u8] = b"cb-backup-file";

const CBID_MAGIC: &[u8; 4] = b"CBID";
const CBID_VERSION: u32 = 1;
const CBID_KDF_ARGON2ID: u8 = 1;
const CBID_NONCE_PREFIX_LEN: usize = 16;
const CBID_CHUNK_SIZE: u32 = 1_048_576;
const CBID_HEADER_LEN: usize = 4 + 4 + 1 + 4 + 4 + 4 + SALT_LEN + CBID_NONCE_PREFIX_LEN + 4;
const CBID_FRAME_HEADER_LEN: usize = 1 + 4;
const CBID_FLAG_DATA: u8 = 0;
const CBID_FLAG_FINAL: u8 = 1;

/// Canonicalize a bundle passphrase and enforce creation-time strength rules.
pub(crate) fn validate_bundle_passphrase(raw: &str) -> Result<Zeroizing<String>, CoreError> {
	let canonical = canonicalize_password(raw).map_err(|error| match error {
		CoreError::InvalidArgument { reason } => CoreError::WeakPassword { reason },
		other => other,
	})?;
	validate_new_password(&canonical, "")?;
	Ok(canonical)
}

/// Derive a 32-byte key from a passphrase using Argon2id `v0x13` (`m=65536, t=3, p=1`).
pub fn derive_passphrase_key(
	passphrase_raw: &str,
	salt: &[u8; 32],
	enforce_strength: bool,
) -> Result<Zeroizing<[u8; 32]>, CoreError> {
	let canonical = if enforce_strength {
		validate_bundle_passphrase(passphrase_raw)?
	} else {
		canonicalize_password(passphrase_raw)?
	};
	let params = Params::new(KDF_MEM_KIB, KDF_TIME, KDF_PARALLELISM, Some(KEY_LEN))
		.map_err(|_| internal("invalid argon2id parameters"))?;
	let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
	let mut key = Zeroizing::new([0u8; KEY_LEN]);
	argon2
		.hash_password_into(canonical.as_bytes(), salt, key.as_mut_slice())
		.map_err(|_| internal("argon2id key derivation failed"))?;
	Ok(key)
}

/// Encrypt one backup file payload (`0x01 || nonce[24] || ct || tag[16]`).
pub fn encrypt_backup_bytes(
	key: &[u8; 32],
	rel_path: &str,
	plaintext: &[u8],
) -> Result<Vec<u8>, CoreError> {
	let aad = build_backup_aad(rel_path)?;
	let cipher = xchacha(key)?;
	let mut nonce = [0u8; NONCE_LEN];
	rng::fill_bytes(&mut nonce);
	let ct = cipher
		.encrypt(
			XNonce::from_slice(&nonce),
			Payload {
				msg: plaintext,
				aad: &aad,
			},
		)
		.map_err(|_| internal("backup file encryption failed"))?;
	let mut out = Vec::with_capacity(1 + NONCE_LEN + ct.len());
	out.push(BACKUP_FILE_VERSION);
	out.extend_from_slice(&nonce);
	out.extend_from_slice(&ct);
	Ok(out)
}

/// Decrypt and authenticate one backup file payload (`0x01 || nonce[24] || ct || tag[16]`).
pub fn decrypt_backup_bytes(
	key: &[u8; 32],
	rel_path: &str,
	ciphertext: &[u8],
) -> Result<Vec<u8>, CoreError> {
	if ciphertext.len() < 1 + NONCE_LEN + TAG_LEN || ciphertext[0] != BACKUP_FILE_VERSION {
		return Err(backup_invalid("encrypted backup file header is invalid"));
	}
	let aad = build_backup_aad(rel_path)
		.map_err(|_| backup_invalid("backup relative path exceeds u16 length limit"))?;
	let cipher = xchacha(key)?;
	cipher
		.decrypt(
			XNonce::from_slice(&ciphertext[1..1 + NONCE_LEN]),
			Payload {
				msg: &ciphertext[1 + NONCE_LEN..],
				aad: &aad,
			},
		)
		.map_err(|_| backup_invalid("backup file authentication failed"))
}

/// Write a streaming `CBID` container to `dest_path` via sibling `.tmp`, `sync_all`, and rename.
pub fn write_cbid_container(
	dest_path: &Path,
	passphrase: &str,
	plaintext_tar: &[u8],
) -> Result<u64, CoreError> {
	let parent = dest_path
		.parent()
		.ok_or_else(|| CoreError::InvalidArgument {
			reason: "identity bundle destination has no parent directory".to_owned(),
		})?;
	let mut salt = [0u8; SALT_LEN];
	let mut nonce_prefix = [0u8; CBID_NONCE_PREFIX_LEN];
	rng::fill_bytes(&mut salt);
	rng::fill_bytes(&mut nonce_prefix);

	let key = derive_passphrase_key(passphrase, &salt, true)?;
	let cipher = xchacha(&key)?;
	let header = encode_cbid_header(&salt, &nonce_prefix);

	let temp_path = parent.join(format!(".cbid-{}.tmp", new_uuid_v7()));
	let mut temp_guard = TempFileGuard::new(temp_path.clone());
	let mut file = OpenOptions::new()
		.write(true)
		.create_new(true)
		.open(&temp_path)
		.map_err(|e| io_err("create temp bundle", &temp_path, e))?;

	let mut written = write_counted(&mut file, &header, &temp_path)?;
	let mut frame_index = 0u64;
	for chunk in plaintext_tar.chunks(CBID_CHUNK_SIZE as usize) {
		written += write_cbid_frame(
			&cipher,
			&header,
			&nonce_prefix,
			frame_index,
			CBID_FLAG_DATA,
			chunk,
			&mut file,
			&temp_path,
		)?;
		frame_index = frame_index
			.checked_add(1)
			.ok_or_else(|| internal("cbid frame index overflow"))?;
	}
	written += write_cbid_frame(
		&cipher,
		&header,
		&nonce_prefix,
		frame_index,
		CBID_FLAG_FINAL,
		&[],
		&mut file,
		&temp_path,
	)?;

	file.sync_all()
		.map_err(|e| io_err("sync temp bundle", &temp_path, e))?;
	drop(file);
	fs::rename(&temp_path, dest_path).map_err(|e| io_err("publish bundle", dest_path, e))?;
	temp_guard.disarm();
	Ok(written)
}

/// Read, decrypt, and authenticate a streaming `CBID` container.
/// Any header, KDF, passphrase, AEAD, truncation, or trailing-byte error returns
/// [`CoreError::IdentityBundleInvalid`].
pub fn read_cbid_container(
	source_path: &Path,
	passphrase: &str,
) -> Result<Zeroizing<Vec<u8>>, CoreError> {
	let meta = fs::symlink_metadata(source_path)
		.map_err(|_| identity_invalid("identity bundle file cannot be inspected"))?;
	if meta.file_type().is_symlink() || !meta.is_file() {
		return Err(identity_invalid("identity bundle must be a regular file"));
	}
	let mut file = File::open(source_path)
		.map_err(|_| identity_invalid("identity bundle cannot be opened"))?;
	let mut header = [0u8; CBID_HEADER_LEN];
	file.read_exact(&mut header)
		.map_err(|_| identity_invalid("identity bundle header is truncated"))?;
	let (salt, nonce_prefix, chunk_size) = parse_cbid_header(&header)?;

	let key = derive_passphrase_key(passphrase, &salt, false)
		.map_err(|_| identity_invalid("identity bundle passphrase is invalid"))?;
	let cipher = xchacha(&key)
		.map_err(|_| identity_invalid("failed to initialize identity bundle cipher"))?;

	let max_data_ct = chunk_size
		.checked_add(TAG_LEN as u32)
		.ok_or_else(|| identity_invalid("cbid chunk size overflow"))?;
	let mut plaintext = Zeroizing::new(Vec::new());
	let mut frame_index = 0u64;
	let mut frame_hdr = [0u8; CBID_FRAME_HEADER_LEN];
	let mut ct_buf = Vec::new();

	loop {
		file.read_exact(&mut frame_hdr)
			.map_err(|_| identity_invalid("identity bundle ended before final frame"))?;
		let flags = frame_hdr[0];
		let ct_len = u32_be(&frame_hdr[1..5]);
		match flags {
			CBID_FLAG_DATA if ct_len > TAG_LEN as u32 && ct_len <= max_data_ct => {}
			CBID_FLAG_FINAL if ct_len == TAG_LEN as u32 => {}
			_ => return Err(identity_invalid("cbid frame flags or length invalid")),
		}
		ct_buf.resize(ct_len as usize, 0);
		file.read_exact(&mut ct_buf)
			.map_err(|_| identity_invalid("cbid frame payload is truncated"))?;

		let (nonce, aad) = cbid_nonce_aad(&header, &nonce_prefix, frame_index, flags);
		let decrypted = Zeroizing::new(
			cipher
				.decrypt(
					XNonce::from_slice(&nonce),
					Payload {
						msg: &ct_buf,
						aad: &aad,
					},
				)
				.map_err(|_| identity_invalid("identity bundle frame authentication failed"))?,
		);
		if flags == CBID_FLAG_FINAL {
			if !decrypted.is_empty() {
				return Err(identity_invalid("cbid final frame is non-empty"));
			}
			let mut trailing = [0u8; 1];
			loop {
				match file.read(&mut trailing) {
					Ok(0) => return Ok(plaintext),
					Ok(_) => return Err(identity_invalid("trailing bytes after cbid final frame")),
					Err(e) if e.kind() == ErrorKind::Interrupted => continue,
					Err(_) => return Err(identity_invalid("failed to verify cbid EOF")),
				}
			}
		}
		plaintext.extend_from_slice(&decrypted);
		frame_index = frame_index
			.checked_add(1)
			.ok_or_else(|| identity_invalid("cbid frame index overflow"))?;
	}
}

#[allow(clippy::too_many_arguments)]
fn write_cbid_frame(
	cipher: &XChaCha20Poly1305,
	header: &[u8; CBID_HEADER_LEN],
	nonce_prefix: &[u8; CBID_NONCE_PREFIX_LEN],
	frame_index: u64,
	flags: u8,
	plaintext: &[u8],
	file: &mut File,
	path: &Path,
) -> Result<u64, CoreError> {
	let (nonce, aad) = cbid_nonce_aad(header, nonce_prefix, frame_index, flags);
	let ct = cipher
		.encrypt(
			XNonce::from_slice(&nonce),
			Payload {
				msg: plaintext,
				aad: &aad,
			},
		)
		.map_err(|_| internal("cbid frame encryption failed"))?;
	let ct_len = u32::try_from(ct.len()).map_err(|_| internal("cbid frame exceeds u32"))?;
	let mut prefix = [0u8; CBID_FRAME_HEADER_LEN];
	prefix[0] = flags;
	prefix[1..5].copy_from_slice(&ct_len.to_be_bytes());
	Ok(write_counted(file, &prefix, path)? + write_counted(file, &ct, path)?)
}

fn cbid_nonce_aad(
	header: &[u8; CBID_HEADER_LEN],
	nonce_prefix: &[u8; CBID_NONCE_PREFIX_LEN],
	frame_index: u64,
	flags: u8,
) -> ([u8; NONCE_LEN], [u8; CBID_HEADER_LEN + 9]) {
	let idx_be = frame_index.to_be_bytes();
	let mut nonce = [0u8; NONCE_LEN];
	nonce[0..CBID_NONCE_PREFIX_LEN].copy_from_slice(nonce_prefix);
	nonce[CBID_NONCE_PREFIX_LEN..NONCE_LEN].copy_from_slice(&idx_be);
	let mut aad = [0u8; CBID_HEADER_LEN + 9];
	aad[0..CBID_HEADER_LEN].copy_from_slice(header);
	aad[CBID_HEADER_LEN..CBID_HEADER_LEN + 8].copy_from_slice(&idx_be);
	aad[CBID_HEADER_LEN + 8] = flags;
	(nonce, aad)
}

fn encode_cbid_header(salt: &[u8; SALT_LEN], nonce_prefix: &[u8; 16]) -> [u8; CBID_HEADER_LEN] {
	let mut h = [0u8; CBID_HEADER_LEN];
	h[0..4].copy_from_slice(CBID_MAGIC);
	h[4..8].copy_from_slice(&CBID_VERSION.to_be_bytes());
	h[8] = CBID_KDF_ARGON2ID;
	h[9..13].copy_from_slice(&KDF_MEM_KIB.to_be_bytes());
	h[13..17].copy_from_slice(&KDF_TIME.to_be_bytes());
	h[17..21].copy_from_slice(&KDF_PARALLELISM.to_be_bytes());
	h[21..53].copy_from_slice(salt);
	h[53..69].copy_from_slice(nonce_prefix);
	h[69..73].copy_from_slice(&CBID_CHUNK_SIZE.to_be_bytes());
	h
}

fn parse_cbid_header(h: &[u8; CBID_HEADER_LEN]) -> Result<([u8; 32], [u8; 16], u32), CoreError> {
	let chunk_size = u32_be(&h[69..73]);
	if &h[0..4] != CBID_MAGIC
		|| u32_be(&h[4..8]) != CBID_VERSION
		|| h[8] != CBID_KDF_ARGON2ID
		|| u32_be(&h[9..13]) != KDF_MEM_KIB
		|| u32_be(&h[13..17]) != KDF_TIME
		|| u32_be(&h[17..21]) != KDF_PARALLELISM
		|| chunk_size != CBID_CHUNK_SIZE
	{
		return Err(identity_invalid("invalid or unsupported cbid header"));
	}
	let mut salt = [0u8; SALT_LEN];
	let mut nonce_prefix = [0u8; CBID_NONCE_PREFIX_LEN];
	salt.copy_from_slice(&h[21..53]);
	nonce_prefix.copy_from_slice(&h[53..69]);
	Ok((salt, nonce_prefix, chunk_size))
}

fn build_backup_aad(rel_path: &str) -> Result<Vec<u8>, CoreError> {
	let path_bytes = rel_path.as_bytes();
	let path_len = u16::try_from(path_bytes.len()).map_err(|_| CoreError::InvalidArgument {
		reason: "backup relative path exceeds 65535 UTF-8 bytes".to_owned(),
	})?;
	let mut aad = Vec::with_capacity(BACKUP_FILE_AAD_PREFIX.len() + 2 + path_bytes.len());
	aad.extend_from_slice(BACKUP_FILE_AAD_PREFIX);
	aad.extend_from_slice(&path_len.to_be_bytes());
	aad.extend_from_slice(path_bytes);
	Ok(aad)
}

fn xchacha(key: &[u8; KEY_LEN]) -> Result<XChaCha20Poly1305, CoreError> {
	XChaCha20Poly1305::new_from_slice(key).map_err(|_| internal("aead key must be 32 bytes"))
}
fn u32_be(b: &[u8]) -> u32 {
	u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
fn write_counted(file: &mut File, bytes: &[u8], path: &Path) -> Result<u64, CoreError> {
	file.write_all(bytes)
		.map_err(|e| io_err("write", path, e))?;
	Ok(bytes.len() as u64)
}
fn internal(reason: &str) -> CoreError {
	CoreError::Internal {
		reason: reason.to_owned(),
	}
}
fn backup_invalid(reason: &str) -> CoreError {
	CoreError::BackupInvalid {
		reason: reason.to_owned(),
	}
}
fn identity_invalid(reason: &str) -> CoreError {
	CoreError::IdentityBundleInvalid {
		reason: reason.to_owned(),
	}
}
