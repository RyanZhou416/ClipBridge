// cb_core/src/model/hash.rs
//! 内容哈希的领域类型（§4.11.2 #3）：`Sha256Hex` newtype，**构造即校验**。
//!
//! 目的：让“已校验的 sha256 hex”与任意 `String` 在类型上不可互换。远端
//! `ItemMeta` / `ContentBegin` 里的 sha 是**不可信输入**，会被拼进文件系统路径；
//! 只有通过 [`Sha256Hex::try_from`] 的值才能进入落盘/落库路径。
//!
//! serde 形状与旧字符串字段**逐字一致**（JSON 里就是一个 string），因此 DTO 字段
//! 换成 `Sha256Hex` 不会改变线格式；构造校验使用 [`crate::util::hash::is_sha256_hex`]，
//! 保证“唯一校验实现”。

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

use crate::util::hash::{is_sha256_hex, SHA256_HEX_LEN};

/// `Sha256Hex` 构造失败的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidSha256Hex {
	len: usize,
}

impl InvalidSha256Hex {
	/// 实际长度（字节数），便于错误上下文定位。
	pub const fn len(self) -> usize {
		self.len
	}

	/// 长度是否为 0（与 `len` 成对的惯用法，满足 `len_without_is_empty`）。
	#[must_use]
	pub const fn is_empty(self) -> bool {
		self.len == 0
	}
}

impl fmt::Display for InvalidSha256Hex {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(
			f,
			"invalid sha256: expected {SHA256_HEX_LEN} lowercase hex chars, got {}",
			self.len
		)
	}
}

impl std::error::Error for InvalidSha256Hex {}

/// 已校验的 SHA-256 hex（64 个小写 hex 字符）。
///
/// 构造只能经 `TryFrom`（`String` / `&str`）或 `FromStr`，因此持有该类型的代码
/// 不需要再校验一次；序列化为普通字符串。
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Sha256Hex(String);

impl Sha256Hex {
	/// 小写 hex 字符串视图。
	pub fn as_str(&self) -> &str {
		&self.0
	}

	/// 取出内部 `String`（不再校验）。
	pub fn into_string(self) -> String {
		self.0
	}

	/// 前 2 个字符：CAS 的 `blobs/sha256/<prefix>/<hash>` 分桶键。
	pub fn prefix(&self) -> &str {
		&self.0[..2]
	}
}

impl fmt::Display for Sha256Hex {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0)
	}
}

impl fmt::Debug for Sha256Hex {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_tuple("Sha256Hex").field(&self.0).finish()
	}
}

impl AsRef<str> for Sha256Hex {
	fn as_ref(&self) -> &str {
		self.as_str()
	}
}

impl FromStr for Sha256Hex {
	type Err = InvalidSha256Hex;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		Self::try_from(s)
	}
}

impl TryFrom<String> for Sha256Hex {
	type Error = InvalidSha256Hex;

	fn try_from(value: String) -> Result<Self, Self::Error> {
		if is_sha256_hex(&value) {
			Ok(Self(value))
		} else {
			Err(InvalidSha256Hex { len: value.len() })
		}
	}
}

impl TryFrom<&str> for Sha256Hex {
	type Error = InvalidSha256Hex;

	fn try_from(value: &str) -> Result<Self, Self::Error> {
		if is_sha256_hex(value) {
			Ok(Self(value.to_owned()))
		} else {
			Err(InvalidSha256Hex { len: value.len() })
		}
	}
}

impl From<Sha256Hex> for String {
	fn from(value: Sha256Hex) -> Self {
		value.0
	}
}

#[cfg(test)]
mod tests {
	use super::Sha256Hex;

	fn valid_hash() -> String {
		"0123456789abcdef".repeat(4)
	}

	#[test]
	fn accept_normal_hash() {
		assert!(Sha256Hex::try_from(valid_hash()).is_ok());
		assert!(Sha256Hex::try_from("0".repeat(64)).is_ok());
		assert!(Sha256Hex::try_from(valid_hash().as_str()).is_ok());
	}

	#[test]
	fn reject_bad_hash() {
		let cases = vec![
			String::new(),
			"abc".to_string(),
			valid_hash().to_uppercase(),
			"g".repeat(64),
			format!("{}{}", "a".repeat(62), "é"), // 非 ASCII（字节长度仍是 64）
			format!("{}/..", "a".repeat(61)),     // 含 ../ 的 64 字符值
			"../x".to_string(),
		];
		for bad in cases {
			assert!(
				Sha256Hex::try_from(bad.as_str()).is_err(),
				"expected hash rejection: {bad:?}"
			);
			assert!(
				Sha256Hex::try_from(bad.clone()).is_err(),
				"expected hash rejection (owned): {bad:?}"
			);
		}
	}

	#[test]
	fn prefix_is_first_two_chars() {
		let hash = Sha256Hex::try_from(valid_hash()).unwrap();
		assert_eq!(hash.prefix(), "01");
		assert_eq!(hash.as_str(), valid_hash());
		assert_eq!(hash.clone().into_string(), valid_hash());
	}

	#[test]
	fn display_and_from_str_roundtrip() {
		use std::str::FromStr;
		let raw = valid_hash();
		let hash = Sha256Hex::from_str(&raw).unwrap();
		assert_eq!(hash.to_string(), raw);
		assert_eq!(String::from(hash.clone()), raw);
	}

	#[test]
	fn serde_shape_is_a_plain_string() {
		let raw = valid_hash();
		let hash = Sha256Hex::try_from(raw.clone()).unwrap();
		let json = serde_json::to_string(&hash).unwrap();
		assert_eq!(json, format!("\"{raw}\""), "线格式必须与旧字符串字段一致");

		let back: Sha256Hex = serde_json::from_str(&json).unwrap();
		assert_eq!(back, hash);

		assert!(
			serde_json::from_str::<Sha256Hex>("\"not-a-hash\"").is_err(),
			"反序列化必须走构造校验"
		);
	}
}
