// cb_core/src/util/id.rs
//! 标识能力（L0）：item_id / transfer_id / uuid 的**唯一生成入口**（§4.11.2）。
//!
//! 为什么要有这一层：`Uuid::new_v4()` 曾直接散落在 `clipboard.rs`（item_id /
//! file_id）、`cas.rs`（tmp 名）与 FFI 层（`RandomState` 熵自建 UUIDv4，因为
//! FFI crate 加不了 `uuid` 依赖）——同一“生成 v4 UUID”的能力有 3+ 份实现，属
//! §4.11.1 的重复能力。收敛后，全仓只允许通过 [`new_uuid_v4`] 生成 UUID。

/// 生成一个 RFC 4122 v4 UUID（小写、带连字符的 36 字符形式）。
///
/// 内部使用 `uuid::Uuid::new_v4()`（`fast-rng` 特性，workspace 已有依赖）；
/// 调用方不要自己拼 UUID 格式。
pub fn new_uuid_v4() -> String {
	uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
	use super::new_uuid_v4;
	use std::collections::HashSet;

	#[test]
	fn uuid_v4_shape() {
		let id = new_uuid_v4();
		assert_eq!(id.len(), 36, "UUID 必须是 36 字符: {id}");
		assert_eq!(id.as_bytes()[8], b'-');
		assert_eq!(id.as_bytes()[13], b'-');
		assert_eq!(id.as_bytes()[18], b'-');
		assert_eq!(id.as_bytes()[23], b'-');
		assert!(
			id.chars().all(|c| c == '-' || c.is_ascii_hexdigit()),
			"UUID 只能是 hex 与连字符: {id}"
		);
		assert!(
			id.chars().all(|c| !c.is_ascii_uppercase()),
			"必须小写: {id}"
		);
		assert_eq!(id.as_bytes()[14], b'4', "版本位必须是 4: {id}");
		let variant = id.as_bytes()[19];
		assert!(
			matches!(variant, b'8' | b'9' | b'a' | b'b'),
			"variant 位必须是 8/9/a/b: {id}"
		);
	}

	#[test]
	fn uuid_v4_is_not_repeating() {
		let ids: HashSet<String> = (0..64).map(|_| new_uuid_v4()).collect();
		assert_eq!(ids.len(), 64, "随机源退化会立刻被这个断言抓到");
	}
}
