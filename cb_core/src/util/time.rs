// cb_core/src/util/time.rs
//! 时间能力（L0）：全仓**唯一时间源**（§4.11.2 #5）。
//!
//! 业务代码只允许通过本模块取时间。G1–G7 门禁会用
//! `clippy.toml: disallowed-methods = [{ path = "std::time::SystemTime::now", ... }]`
//! 机械禁止第二处调用；测试里需要“伪造时间”时由调用方传入显式时间戳，
//! 不要在本模块之外读时钟。

// §4.11.4 G5 白名单（唯一允许的豁免形式）：本文件是 SystemTime::now() 的**唯一**
// 合法调用点；其他模块请调 now_ms() / unix_now()。
#![allow(
	clippy::disallowed_methods,
	reason = "时间唯一来源：std::time::SystemTime::now 只许出现在 util/time.rs（§4.11.2 #5，G5 门禁）"
)]

use std::time::{SystemTime, UNIX_EPOCH};

/// 当前墙上时钟（Unix 毫秒）。
///
/// 这是业务代码唯一应该使用的时间来源；它**不做**单调性保证（墙上时钟可回拨），
/// 需要单调性的地方（超时/退避）请用 `std::time::Instant`。
///
/// # Panics
///
/// 当系统时钟早于 Unix epoch 时 panic（与历史实现一致；这种时钟错乱必须暴露）。
pub fn now_ms() -> i64 {
	let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
	d.as_millis() as i64
}

/// 当前墙上时钟（`SystemTime`）。
///
/// 只有确实需要 `SystemTime` 值的调用方（例如测试里调整文件 mtime）才使用本函数；
/// 其余一律用 [`now_ms`]。本函数是**唯一**允许调用 `SystemTime::now()` 的地方。
pub fn unix_now() -> SystemTime {
	SystemTime::now()
}

/// 把 `SystemTime` 换算成 Unix 毫秒；早于 epoch 时返回 `None`。
///
/// 供“从文件 mtime / 协议时间戳取毫秒”的调用方使用，避免各处重复写
/// `duration_since(UNIX_EPOCH)` + 溢出转换。
pub fn unix_ms_at(time: SystemTime) -> Option<i64> {
	let elapsed = time.duration_since(UNIX_EPOCH).ok()?;
	i64::try_from(elapsed.as_millis()).ok()
}

#[cfg(test)]
mod tests {
	use super::{now_ms, unix_ms_at, unix_now};
	use std::time::{Duration, UNIX_EPOCH};

	#[test]
	fn now_ms_is_a_plausible_unix_millisecond_stamp() {
		let now = now_ms();
		// 2020-01-01T00:00:00Z 之后、2100 年之前：只断言量级，避免测试依赖真实时间。
		assert!(now > 1_577_836_800_000, "now_ms 必须是 Unix 毫秒: {now}");
		assert!(now < 4_102_444_800_000, "now_ms 量级异常: {now}");
	}

	#[test]
	fn unix_ms_at_converts_epoch_and_pre_epoch() {
		assert_eq!(unix_ms_at(UNIX_EPOCH), Some(0));
		assert_eq!(
			unix_ms_at(UNIX_EPOCH + Duration::from_millis(1234)),
			Some(1234)
		);
		assert_eq!(
			unix_ms_at(UNIX_EPOCH - Duration::from_millis(1)),
			None,
			"早于 epoch 必须返回 None，不能回绕成负数"
		);
	}

	#[test]
	fn unix_now_is_close_to_now_ms() {
		let system = unix_now();
		let ms = unix_ms_at(system).expect("unix_now 必须晚于 epoch");
		assert!((ms - now_ms()).abs() < 60_000, "两个入口必须来自同一时钟");
	}
}
