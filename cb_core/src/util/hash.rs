// cb_core/src/util/hash.rs
//! 哈希能力（L0）：SHA-256 的**唯一实现入口**（§4.11.2 #1/#2）。
//!
//! 五条实现约束（§4.11.2；约束 2 由 `arch.rs::g10c_hex_only_in_util_hash` 机械检查）：
//! 1. 一次性（[`sha256_hex`]）、流式（[`sha256_reader`]）、文件（[`sha256_file`]）
//!    共用同一段分块驱动（`drive_sha256`），不存在第二份字节驱动序列；
//! 2. `hex::encode` / `hex::decode` 只允许出现在本文件（`arch.rs::g10c_hex_only_in_util_hash`
//!    守着）；其它模块需要 hex 时调 [`hex_lower`]；
//! 3. 文件版返回 `(hex, bytes_read)`，让 finalize 一次遍历同时得到 hash 与大小；
//! 4. 本模块**不做 I/O 策略**（进度/取消由调用方包装 reader 注入），保持纯、
//!    可并行、可单测；
//! 5. SHA-256 的触发者白名单只有 4 个——ingest（`clipboard.rs`）、CAS 自校验
//!    （`content/blob.rs`）、transfer finalize（`session/transfer/recv/begin.rs`）、
//!    cert fingerprint（`session/handshake/hello.rs`）；出现第 5 处即缺陷。
//!
//! `sha256 hex` 的**校验**不在本文件：唯一校验入口是
//! [`crate::model::hash::Sha256Hex`]（构造即校验）。

// §4.11.4 G1/G2 白名单（唯一允许的豁免形式）：本文件是 `sha2::Sha256` 的**唯一**
// 合法使用者，也是全仓唯一的分块驱动实现。其他模块请调 `sha256_*` 函数。
#![allow(
	clippy::disallowed_methods,
	clippy::disallowed_types,
	reason = "哈希唯一实现：sha2::Sha256 只许出现在 util/hash.rs（§4.11.2 #1/#2，G1/G2 门禁）"
)]

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

/// SHA-256 hex 的长度：64 个小写 hex 字符。
pub const SHA256_HEX_LEN: usize = 64;

/// 分块驱动使用的缓冲区大小（64 KiB）。
///
/// 取 64 KiB 是为了让一次 `read` 覆盖典型页缓存批量，同时不让栈/堆占用失控；
/// 它只影响 syscall 次数，不影响结果（同一驱动序列）。
const READ_CHUNK_BYTES: usize = 64 * 1024;

/// 唯一的分块驱动：把 reader 读空，返回 `(小写 hex, 读到的字节数)`。
///
/// 一次性/流式/文件三个入口都必须经过这里（约束 ①）：任何“再写一遍 update 循环”
/// 的改动都会让两个实现有机会算出不同的 hash。
fn drive_sha256<R: Read + ?Sized>(reader: &mut R) -> std::io::Result<(String, u64)> {
	let mut hasher = Sha256::new();
	let mut buf = vec![0_u8; READ_CHUNK_BYTES];
	let mut bytes_read = 0_u64;
	loop {
		let read = reader.read(&mut buf)?;
		if read == 0 {
			break;
		}
		hasher.update(&buf[..read]);
		bytes_read = bytes_read.saturating_add(read as u64);
	}
	// 约束 ②：`hex::encode` 全仓只允许出现在本文件（`arch.rs::g10c_hex_only_in_util_hash`）。
	let hex = hex_lower(hasher.finalize().as_slice());
	Ok((hex, bytes_read))
}

/// 小写 hex 编码：**唯一**的 hex 编码入口（约束 ②）。
///
/// `hex::encode` / `hex::decode` 只允许出现在本文件；crate 内其它模块（例如 OPAQUE 的
/// SHA-512 缓存键）需要 hex 时调用本函数，而不是各自再引 `hex`。
pub(crate) fn hex_lower(bytes: &[u8]) -> String {
	hex::encode(bytes)
}

/// 一次性哈希内存字节，返回 64 个小写 hex 字符。
///
/// 内存读取不会失败；内部仍走同一段分块驱动，保证与流式版本逐字节一致。
///
/// # Panics
///
/// 只会在 `std::io::Cursor` 不再可能失败的前提下 panic（即 `Read` 契约被破坏）。
pub fn sha256_hex(bytes: &[u8]) -> String {
	let mut cursor = std::io::Cursor::new(bytes);
	let (hex, _) = drive_sha256(&mut cursor).expect("in-memory SHA-256 cannot fail");
	hex
}

/// 流式哈希：读空 `reader`，返回 `(hex, bytes_read)`。
///
/// 调用方可以在 `reader` 外面包一层做进度上报/取消（约束 ④：本模块不持有策略）。
pub fn sha256_reader<R: Read + ?Sized>(reader: &mut R) -> std::io::Result<(String, u64)> {
	drive_sha256(reader)
}

/// 文件哈希：返回 `(hex, bytes_read)`；内部**只**调用 [`sha256_reader`]。
///
/// `bytes_read` 与 hash 来自同一次遍历（约束 ③），调用方无需再 `stat` 一次即可
/// 校验“声明的 total_bytes 是否与真实内容一致”。
pub fn sha256_file(path: &Path) -> std::io::Result<(String, u64)> {
	let mut file = std::fs::File::open(path)?;
	sha256_reader(&mut file)
}

/// 唯一校验入口：正好 [`SHA256_HEX_LEN`] 个字符，且全部为小写 hex。
///
/// 该值可能来自对端（`ContentBegin.sha256`）并被拼进文件系统路径，因此必须是
/// 严格白名单；类型级保证见 [`crate::model::hash::Sha256Hex`]。
pub fn is_sha256_hex(s: &str) -> bool {
	s.len() == SHA256_HEX_LEN && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
	use super::{hex_lower, is_sha256_hex, sha256_file, sha256_hex, sha256_reader, SHA256_HEX_LEN};
	use std::io::Cursor;

	/// NIST 向量：空输入。
	const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
	/// NIST 向量：`abc`。
	const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

	#[test]
	fn known_vectors() {
		assert_eq!(sha256_hex(b""), EMPTY_SHA256);
		assert_eq!(sha256_hex(b"abc"), ABC_SHA256);
	}

	#[test]
	fn reader_matches_one_shot_and_reports_bytes() {
		let payload = vec![0x5a_u8; 200 * 1024]; // 跨多个 64 KiB 分块
		let mut cursor = Cursor::new(payload.as_slice());
		let (reader_hex, bytes_read) = sha256_reader(&mut cursor).unwrap();
		assert_eq!(reader_hex, sha256_hex(&payload));
		assert_eq!(bytes_read, payload.len() as u64);
		assert_eq!(reader_hex.len(), SHA256_HEX_LEN);
	}

	#[test]
	fn empty_reader_is_ok() {
		let mut cursor = Cursor::new(Vec::<u8>::new());
		let (hex, bytes_read) = sha256_reader(&mut cursor).unwrap();
		assert_eq!(hex, EMPTY_SHA256);
		assert_eq!(bytes_read, 0);
	}

	#[test]
	fn file_version_returns_hash_and_size_in_one_pass() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("payload.bin");
		let payload = b"file hashing must match in-memory hashing";
		std::fs::write(&path, payload).unwrap();

		let (file_hex, bytes_read) = sha256_file(&path).unwrap();
		assert_eq!(file_hex, sha256_hex(payload));
		assert_eq!(bytes_read, payload.len() as u64);
	}

	#[test]
	fn missing_file_is_an_io_error_not_a_panic() {
		let dir = tempfile::tempdir().unwrap();
		let err = sha256_file(&dir.path().join("does-not-exist")).unwrap_err();
		assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
	}

	#[test]
	fn hex_lower_is_the_single_hex_entry() {
		assert_eq!(hex_lower(&[]), "");
		assert_eq!(hex_lower(&[0x00, 0x0f, 0xff]), "000fff");
		assert_eq!(hex_lower(&[0xde, 0xad, 0xbe, 0xef]), "deadbeef");
	}

	#[test]
	fn hash_validation_is_strict() {
		let valid = "0123456789abcdef".repeat(4);
		assert!(is_sha256_hex(&valid));
		assert!(is_sha256_hex(&"0".repeat(64)));

		let bad = [
			String::new(),
			"abc".to_string(),
			valid.to_uppercase(),
			"g".repeat(64),
			format!("{}{}", "a".repeat(62), "é"), // 非 ASCII（字节长度仍是 64）
			format!("{}/..", "a".repeat(61)),     // 含 ../ 的 64 字符值
			"../x".to_string(),
			format!("{} ", "a".repeat(63)), // 结尾空格
		];
		for case in bad {
			assert!(!is_sha256_hex(&case), "expected rejection: {case:?}");
		}
	}
}
