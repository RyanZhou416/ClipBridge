//! Account-layer identity: account-uid canonicalization, the creation-time
//! password gate, and the Argon2id-derived `AccountRootKey` (核心文档 §4.3.3).
//!
//! 规范化约定：
//! - `account_uid` 走 Unicode NFKC → `trim` → `to_lowercase`，再校验 1–254
//!   UTF-8 字节且不含控制字符。
//! - 口令只走 Unicode NFKC，不 trim、不大小写折叠；长度上限 1024 UTF-8 字节。
//!   `canonicalize_password` 的结构性失败返回 `InvalidArgument`：创建/改密调用方
//!   必须转成 `WeakPassword`，解锁调用方必须转成 `InvalidCredentials`。
//! - 任何错误文案都只描述规则，绝不包含口令、`account_uid` 原文或派生出的密钥。
//!
//! `AccountRootKey` 只在内存存活（`Zeroizing`），不落盘；其 `Debug` 输出固定为
//! `AccountRootKey([REDACTED])`。

use std::fmt;

use argon2::{Algorithm, Argon2, Params, Version};
use unicode_normalization::UnicodeNormalization;
use zeroize::Zeroizing;

use crate::api::error::CoreError;
use crate::util::hash::hash_slices;

/// Argon2id 内存成本（KiB）。
pub const ARK_ARGON2_MEM_KIB: u32 = 64 * 1024;
/// Argon2id 迭代次数。
pub const ARK_ARGON2_TIME: u32 = 3;
/// Argon2id 并行度。
pub const ARK_ARGON2_PARALLELISM: u32 = 1;
/// `AccountRootKey` 输出长度（字节）。
pub const ARK_LEN: usize = 32;
/// `AccountRootKey` 派生参数版本（对应 `account.ark_version`）。
pub const ARK_VERSION: u32 = 1;

const ARK_SALT_PREFIX: &[u8] = b"cb-ark-salt";
const MAX_ACCOUNT_UID_BYTES: usize = 254;
const MAX_CANONICAL_PASSWORD_BYTES: usize = 1024;
const MAX_NEW_PASSWORD_BYTES: usize = 256;
const MIN_NEW_PASSWORD_CHARS: usize = 12;
const MIN_UID_SUBSTRING_CHARS: usize = 4;
const MIN_REPEAT_RUN: usize = 6;
const MIN_SEQUENCE_RUN: usize = 6;
const MIN_ENTROPY_BITS: f64 = 60.0;

/// Normalize a raw account identifier per §4.0.3: NFKC, trim, lowercase.
pub fn canonicalize_account_uid(raw: &str) -> Result<String, CoreError> {
	let normalized: String = raw.nfkc().collect();
	let canonical = normalized.trim().to_lowercase();
	if canonical.chars().any(char::is_control) {
		return Err(invalid("account uid must not contain control characters"));
	}
	if canonical.is_empty() {
		return Err(invalid("account uid must not be empty"));
	}
	if canonical.len() > MAX_ACCOUNT_UID_BYTES {
		let reason = format!("account uid exceeds {MAX_ACCOUNT_UID_BYTES} UTF-8 bytes");
		return Err(invalid(&reason));
	}
	Ok(canonical)
}

/// 32-byte account identifier hash (`BLAKE3("cb-acct" || canonical_account_uid)`),
/// transmitted only inside authenticated TLS (`Hello` / `HelloAck`).
pub fn account_id_hash(canonical_account_uid: &str) -> [u8; 32] {
	hash_slices(&[b"cb-acct", canonical_account_uid.as_bytes()])
}

/// Canonicalize a raw account password: Unicode NFKC only (no trim, no case
/// folding). Structural failures return `InvalidArgument`; callers map them to
/// `WeakPassword` (create/rotate) or `InvalidCredentials` (unlock).
pub fn canonicalize_password(raw: &str) -> Result<Zeroizing<String>, CoreError> {
	let canonical = Zeroizing::new(raw.nfkc().collect::<String>());
	if canonical.is_empty() {
		return Err(invalid("account password must not be empty"));
	}
	if canonical.chars().any(char::is_control) {
		return Err(invalid(
			"account password must not contain control characters",
		));
	}
	if canonical.len() > MAX_CANONICAL_PASSWORD_BYTES {
		let reason = format!("account password exceeds {MAX_CANONICAL_PASSWORD_BYTES} bytes");
		return Err(invalid(&reason));
	}
	Ok(canonical)
}

/// Enforce the creation-time password gate (§4.3.3) on canonical text.
pub fn validate_new_password(
	canonical_password: &str,
	canonical_account_uid: &str,
) -> Result<(), CoreError> {
	let chars: Vec<char> = canonical_password.chars().collect();
	if chars.len() < MIN_NEW_PASSWORD_CHARS {
		let reason = format!("password needs at least {MIN_NEW_PASSWORD_CHARS} characters");
		return Err(weak_password(&reason));
	}
	if canonical_password.len() > MAX_NEW_PASSWORD_BYTES {
		let reason = format!("password must be at most {MAX_NEW_PASSWORD_BYTES} UTF-8 bytes");
		return Err(weak_password(&reason));
	}
	if chars.iter().any(|character| character.is_control()) {
		return Err(weak_password(
			"password must not contain control characters",
		));
	}
	if canonical_account_uid.chars().count() >= MIN_UID_SUBSTRING_CHARS {
		let password_lower = Zeroizing::new(canonical_password.to_lowercase());
		if password_lower.contains(canonical_account_uid)
			|| canonical_account_uid.contains(password_lower.as_str())
		{
			return Err(weak_password(
				"password is too closely tied to the account uid",
			));
		}
	}
	if has_repeated_run(&chars) {
		return Err(weak_password(
			"password repeats one character too many times in a row",
		));
	}
	if has_sequential_run(&chars) {
		return Err(weak_password(
			"password contains a long ascending or descending run",
		));
	}
	if estimate_entropy_bits(&chars) < MIN_ENTROPY_BITS {
		return Err(weak_password("password entropy estimate is below 60 bits"));
	}
	Ok(())
}

/// `AccountRootKey`: Argon2id output, zeroized on drop, never printed.
pub struct AccountRootKey(Zeroizing<[u8; ARK_LEN]>);

impl AccountRootKey {
	/// Derive the key from canonical account inputs: salt is the 32-byte
	/// `BLAKE3("cb-ark-salt" || canonical_account_uid)` and the KDF is Argon2id
	/// (v0x13). Callers must pass canonicalized inputs.
	pub fn derive(
		canonical_account_uid: &str,
		canonical_password: &str,
	) -> Result<Self, CoreError> {
		let salt = hash_slices(&[ARK_SALT_PREFIX, canonical_account_uid.as_bytes()]);
		let params = argon2_params()?;
		let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
		let mut key = Zeroizing::new([0u8; ARK_LEN]);
		let password = canonical_password.as_bytes();
		match argon2.hash_password_into(password, &salt, key.as_mut_slice()) {
			Ok(()) => {}
			Err(_) => return Err(internal("argon2id key derivation failed")),
		}
		Ok(Self(key))
	}

	/// Borrow the raw ARK bytes for wrapping operations.
	pub fn as_bytes(&self) -> &[u8; ARK_LEN] {
		&self.0
	}
}

impl fmt::Debug for AccountRootKey {
	fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
		formatter.write_str("AccountRootKey([REDACTED])")
	}
}

fn argon2_params() -> Result<Params, CoreError> {
	match Params::new(
		ARK_ARGON2_MEM_KIB,
		ARK_ARGON2_TIME,
		ARK_ARGON2_PARALLELISM,
		Some(ARK_LEN),
	) {
		Ok(params) => Ok(params),
		Err(_) => Err(internal("invalid argon2id parameters")),
	}
}

fn internal(reason: &str) -> CoreError {
	CoreError::Internal {
		reason: reason.to_owned(),
	}
}

fn weak_password(reason: &str) -> CoreError {
	CoreError::WeakPassword {
		reason: reason.to_owned(),
	}
}

fn invalid(reason: &str) -> CoreError {
	CoreError::InvalidArgument {
		reason: reason.to_owned(),
	}
}

fn has_repeated_run(chars: &[char]) -> bool {
	let mut run = 1usize;
	for pair in chars.windows(2) {
		if pair[0] == pair[1] {
			run += 1;
			if run >= MIN_REPEAT_RUN {
				return true;
			}
		} else {
			run = 1;
		}
	}
	false
}

fn has_sequential_run(chars: &[char]) -> bool {
	let mut ascending = 1usize;
	let mut descending = 1usize;
	for pair in chars.windows(2) {
		let previous = pair[0];
		let current = pair[1];
		let adjacent = previous.is_ascii_alphanumeric() && current.is_ascii_alphanumeric();
		if adjacent && u32::from(current) == u32::from(previous) + 1 {
			ascending += 1;
			descending = 1;
		} else if adjacent && u32::from(previous) == u32::from(current) + 1 {
			descending += 1;
			ascending = 1;
		} else {
			ascending = 1;
			descending = 1;
		}
		if ascending >= MIN_SEQUENCE_RUN || descending >= MIN_SEQUENCE_RUN {
			return true;
		}
	}
	false
}

fn estimate_entropy_bits(chars: &[char]) -> f64 {
	let mut has_lower = false;
	let mut has_upper = false;
	let mut has_digits = false;
	let mut has_symbols = false;
	let mut has_unicode = false;
	for &character in chars {
		if character.is_ascii_lowercase() {
			has_lower = true;
		} else if character.is_ascii_uppercase() {
			has_upper = true;
		} else if character.is_ascii_digit() {
			has_digits = true;
		} else if character.is_ascii() {
			has_symbols = true;
		} else {
			has_unicode = true;
		}
	}
	let mut pool: u32 = 0;
	if has_lower {
		pool += 26;
	}
	if has_upper {
		pool += 26;
	}
	if has_digits {
		pool += 10;
	}
	if has_symbols {
		pool += 32;
	}
	if has_unicode {
		pool += 100;
	}
	(chars.len() as f64) * f64::from(pool).log2()
}

#[cfg(test)]
mod tests {
	use super::*;

	const ACCOUNT_UID: &str = "alice@example.com";
	const STRONG_PASSWORD: &str = "correct horse battery staple";

	fn uid(raw: &str) -> String {
		match canonicalize_account_uid(raw) {
			Ok(canonical) => canonical,
			Err(error) => panic!("canonical uid: {error}"),
		}
	}

	fn password(raw: &str) -> Zeroizing<String> {
		match canonicalize_password(raw) {
			Ok(canonical) => canonical,
			Err(error) => panic!("canonical password: {error}"),
		}
	}

	fn ark(uid: &str, password: &str) -> AccountRootKey {
		match AccountRootKey::derive(uid, password) {
			Ok(key) => key,
			Err(error) => panic!("derive account root key: {error}"),
		}
	}

	fn weak_reason(password: &str) -> String {
		let result = validate_new_password(password, ACCOUNT_UID);
		let CoreError::WeakPassword { reason } = result.expect_err("weak password") else {
			panic!("expected WeakPassword");
		};
		assert!(!reason.contains(password), "reason leaked the password");
		reason
	}

	#[test]
	fn account_uid_is_nfkc_trimmed_and_lowercased() {
		let fullwidth = uid("  Ａlice  ");
		assert_eq!(fullwidth, "alice");
		let mixed = uid(" Alice@Example.COM ");
		assert_eq!(mixed, "alice@example.com");
		let max = "a".repeat(254);
		assert!(canonicalize_account_uid(&max).is_ok());
	}

	#[test]
	fn account_uid_rejects_empty_control_and_overlong_input() {
		let empty = canonicalize_account_uid("   ");
		assert!(matches!(empty, Err(CoreError::InvalidArgument { .. })));
		let control = canonicalize_account_uid("bad\u{0000}uid");
		assert!(matches!(control, Err(CoreError::InvalidArgument { .. })));
		let long = "a".repeat(255);
		let overlong = canonicalize_account_uid(&long);
		assert!(matches!(overlong, Err(CoreError::InvalidArgument { .. })));
	}

	#[test]
	fn canonicalize_password_normalizes_without_trim_or_case_fold() {
		let canonical = password("  Ａ b ");
		assert_eq!(canonical.as_str(), "  A b ");
	}

	#[test]
	fn canonicalize_password_rejects_structural_failures() {
		let empty = canonicalize_password("");
		assert!(matches!(empty, Err(CoreError::InvalidArgument { .. })));
		let control = canonicalize_password("secret\u{0007}value");
		assert!(matches!(control, Err(CoreError::InvalidArgument { .. })));
		let long = "a".repeat(1025);
		let too_long = canonicalize_password(&long);
		assert!(matches!(too_long, Err(CoreError::InvalidArgument { .. })));
	}

	#[test]
	fn strong_passwords_pass_the_creation_gate() {
		assert!(validate_new_password(STRONG_PASSWORD, ACCOUNT_UID).is_ok());
		assert!(validate_new_password("Kp9!mQ2#vX7@", ACCOUNT_UID).is_ok());
		let short_uid = validate_new_password("validPassw0rd!ali", "ali");
		assert!(short_uid.is_ok());
	}

	#[test]
	fn weak_passwords_are_rejected_without_leaking_the_password() {
		assert!(weak_reason("short pass").contains("12 characters"));
		assert!(weak_reason(&"aA1!".repeat(65)).contains("bytes"));
		assert!(weak_reason("Correct Horse\u{0007}Battery").contains("control"));
		assert!(weak_reason("my alice@example.com pass").contains("account uid"));
		assert!(weak_reason("MY ALICE@EXAMPLE.COM PASS").contains("account uid"));
		assert!(weak_reason("alice@example").contains("account uid"));
		assert!(weak_reason("Abcdef!aaaaaa").contains("repeats"));
		assert!(weak_reason("Qwerty!123456").contains("ascending"));
		assert!(weak_reason("Qwerty!654321").contains("ascending"));
		assert!(weak_reason("mjqtnvzxkpbr").contains("entropy"));
		let eleven = validate_new_password("Kp9!mQ2#vX7", ACCOUNT_UID);
		assert!(matches!(eleven, Err(CoreError::WeakPassword { .. })));
	}

	#[test]
	fn account_root_key_is_deterministic_and_hides_secret() {
		let first = ark(ACCOUNT_UID, STRONG_PASSWORD);
		let second = ark(ACCOUNT_UID, STRONG_PASSWORD);
		assert_eq!(first.as_bytes(), second.as_bytes());
		assert_ne!(*first.as_bytes(), [0u8; ARK_LEN]);
		let other_password = ark(ACCOUNT_UID, "other passphrase 42!");
		assert_ne!(first.as_bytes(), other_password.as_bytes());
		let other_uid = ark("bob@example.com", STRONG_PASSWORD);
		assert_ne!(first.as_bytes(), other_uid.as_bytes());
		assert_eq!(format!("{first:?}"), "AccountRootKey([REDACTED])");
	}
}
