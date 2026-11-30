// cb_core/src/util/size.rs
//! 尺寸能力（L0）：字节数换算、文本截断、人类可读格式的**唯一实现**（§4.11.2）。

/// 把 `usize` 字节数换算成 DTO 使用的 `i64`（饱和到 `i64::MAX`，绝不 panic/回绕）。
///
/// 用饱和而不是 `as i64`：超长内容在 32/64 位平台上不能因为一次强制转换变成负数。
pub fn bytes_to_i64(len: usize) -> i64 {
	i64::try_from(len).unwrap_or(i64::MAX)
}

/// 截断到最多 `max_chars` 个**字符**（不是字节），不会截断 UTF-8 序列。
///
/// 用于 `ItemPreview.text` 这类“给壳展示的短预览”。
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
	s.chars().take(max_chars).collect()
}

/// 人类可读的字节数（1024 进制，保留 1 位小数），用于日志/诊断展示。
///
/// 程序逻辑**不得**依赖本函数的输出格式（它只面向人类阅读）。实现只用整数运算，
/// 避免 `u64 as f64` 的精度损失告警（`clippy::cast_precision_loss`）。
pub fn human_bytes(bytes: u64) -> String {
	const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
	if bytes < 1024 {
		return format!("{bytes} B");
	}
	let mut unit = 0_usize;
	let mut divisor = 1_u64;
	while unit + 1 < UNITS.len() && bytes / divisor >= 1024 {
		divisor *= 1024;
		unit += 1;
	}
	let whole = bytes / divisor;
	let tenth = ((bytes % divisor) * 10) / divisor;
	format!("{whole}.{tenth} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
	use super::{bytes_to_i64, human_bytes, truncate_chars};

	#[test]
	fn bytes_to_i64_is_total() {
		assert_eq!(bytes_to_i64(0), 0);
		assert_eq!(bytes_to_i64(1024), 1024);
		assert_eq!(bytes_to_i64(usize::MAX), i64::MAX, "溢出必须饱和");
	}

	#[test]
	fn truncate_chars_counts_characters_not_bytes() {
		assert_eq!(truncate_chars("abcdef", 3), "abc");
		assert_eq!(truncate_chars("abc", 10), "abc");
		// 中文按字符计：3 个字符不能截成半个 UTF-8 序列。
		assert_eq!(truncate_chars("中文截断测试", 3), "中文截");
		assert_eq!(truncate_chars("", 8), "");
	}

	#[test]
	fn human_bytes_uses_binary_units() {
		assert_eq!(human_bytes(0), "0 B");
		assert_eq!(human_bytes(512), "512 B");
		assert_eq!(human_bytes(1024), "1.0 KiB");
		assert_eq!(human_bytes(1536), "1.5 KiB");
		assert_eq!(human_bytes(1024 * 1024), "1.0 MiB");
		assert_eq!(human_bytes(3 * 1024 * 1024 * 1024), "3.0 GiB");
	}
}
