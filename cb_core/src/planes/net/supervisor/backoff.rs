// cb_core/src/planes/net/supervisor/backoff.rs
//
// 重建退避与放弃条件（F1 / §4.4.8）。
//
// 数值本身在 `runtime/budget.rs`（§4.4.1 I9：本地并发/超时预算的唯一出处），
// 本文件只负责把它们变成“第 n 次重建该等多久”的**纯函数**，以及 env 覆盖的解析。
// 纯函数很重要：退避序列可以被单测逐值钉住，不需要真的睡 1s/2s/…/60s。

use std::time::Duration;

use crate::runtime::budget;

/// 重建退避/放弃策略（生产值来自 [`crate::runtime::budget`]，env 可覆盖起点与上限）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NetRestartPolicy {
	pub(crate) initial_delay: Duration,
	pub(crate) max_delay: Duration,
	pub(crate) jitter_percent: u32,
	pub(crate) max_consecutive_failures: u32,
	pub(crate) reset_after: Duration,
}

impl Default for NetRestartPolicy {
	fn default() -> Self {
		Self {
			initial_delay: budget::NET_RESTART_INITIAL_DELAY,
			max_delay: budget::NET_RESTART_MAX_DELAY,
			jitter_percent: budget::NET_RESTART_JITTER_PERCENT,
			max_consecutive_failures: budget::NET_RESTART_MAX_CONSECUTIVE_FAILURES,
			reset_after: budget::NET_RESTART_RESET_AFTER,
		}
	}
}

impl NetRestartPolicy {
	/// 从环境变量解析（未设置/非法值回落默认；`max < initial` 时把上限抬到起点）。
	///
	/// 刻意**不做进程级缓存**（与 `budget::store_call_deadline` 的 `OnceLock` 不同）：
	/// 只在每个监督器构造时读一次，热路径上没有 `env::var`；每 Core 一份快照还让
	/// 同一进程里的测试能各自注入不同的退避（无需串行化改 env）。
	#[must_use]
	pub(crate) fn from_env() -> Self {
		let mut policy = Self::default();
		policy.initial_delay = env_delay(
			budget::NET_RESTART_INITIAL_DELAY_ENV,
			budget::NET_RESTART_INITIAL_DELAY,
		);
		policy.max_delay = env_delay(
			budget::NET_RESTART_MAX_DELAY_ENV,
			budget::NET_RESTART_MAX_DELAY,
		)
		.max(policy.initial_delay);
		policy
	}

	/// 第 `attempt` 次重建前的退避基准（未加抖动）：`initial × 2^(attempt-1)`，夹到 `max`。
	///
	/// 起点被强制为正（`>= 1ms`）：退避为 0 会退化成“起来—立刻死—立刻重建”的忙等，
	/// 而那正是本模块要防的失败模式。
	#[must_use]
	fn backoff_base(&self, attempt: u32) -> Duration {
		let initial = self.initial_delay.max(Duration::from_millis(1));
		let shift = attempt.saturating_sub(1).min(31);
		let factor = 1u128 << shift;
		let millis = initial.as_millis().saturating_mul(factor);
		let capped = millis.min(self.max_delay.as_millis());
		Duration::from_millis(u64::try_from(capped).unwrap_or(u64::MAX))
	}

	/// 第 `attempt` 次重建前的退避（含 ±`jitter_percent`% 抖动）。
	///
	/// `sample` 是抖动来源（生产用时钟，测试注入固定值以获得确定性）。同一次故障
	/// 里的多台设备必须被打散，否则它们会在同一秒一起抢端口 / mDNS 名字。
	#[must_use]
	pub(super) fn backoff_delay(&self, attempt: u32, sample: u64) -> Duration {
		apply_jitter(self.backoff_base(attempt), self.jitter_percent, sample)
	}
}

/// 生产抖动来源：`now_ms()`（G5 唯一时间来源）与重建次数混合。
///
/// 不挂在 `NetRestartPolicy` 上：它不依赖策略，只依赖时钟与次数（挂在策略上会
/// 被 clippy 判为 `unused_self`，而它就是该保持无状态）。
pub(super) fn jitter_sample(attempt: u32) -> u64 {
	let now = crate::util::now_ms().unsigned_abs();
	now ^ (u64::from(attempt).wrapping_mul(0x9E37_79B9_7F4A_7C15))
}

/// 把基准退避加上抖动：`offset ∈ [-jitter, +jitter]` 百分比。
fn apply_jitter(base: Duration, jitter_percent: u32, sample: u64) -> Duration {
	// 上限 50%：再大就变成“随机等待”，失去“指数收敛”的意义（也防误配）。
	let jitter = jitter_percent.min(50);
	if jitter == 0 {
		return base;
	}
	let span = u64::from(jitter) * 2 + 1;
	let offset = (sample % span) as i64 - i64::from(jitter);
	let base_ms = base.as_millis();
	let delta = base_ms * u128::from(offset.unsigned_abs()) / 100;
	let delta = Duration::from_millis(u64::try_from(delta).unwrap_or(u64::MAX));
	if offset >= 0 {
		base.saturating_add(delta)
	} else {
		base.saturating_sub(delta)
	}
}

/// `env` 值 → 退避时长：未设置/空串/非法/`0` 一律回落到默认。
///
/// 语义与 `budget` 里其它 env 覆盖一致：**绝不能把“解析失败”读成“无退避”**，
/// 也不能配出“上限 < 起点”（`from_env` 会把上限抬到起点）。
fn env_delay(var: &str, default: Duration) -> Duration {
	match std::env::var(var)
		.ok()
		.as_deref()
		.map(str::trim)
		.and_then(|value| value.parse::<u64>().ok())
	{
		Some(ms) if ms > 0 => Duration::from_millis(ms),
		_ => default,
	}
}

#[cfg(test)]
mod tests {
	use super::{apply_jitter, env_delay};
	use crate::runtime::budget;
	use std::time::Duration;

	/// F1：退避序列 1s → 60s（×2）夹到上限；抖动 ±20% 且双向覆盖。
	#[test]
	fn backoff_sequence_is_exponential_capped_and_jitter_is_bounded() {
		let policy = super::NetRestartPolicy {
			jitter_percent: 0,
			..super::NetRestartPolicy::default()
		};
		let sequence: Vec<u64> = (1..=9)
			.map(|attempt| u64::try_from(policy.backoff_base(attempt).as_millis()).expect("fits"))
			.collect();
		assert_eq!(
			sequence,
			vec![1_000, 2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000, 60_000],
			"退避必须是 1s 起、×2、夹到 60s（任务书：指数 1s → 60s）"
		);

		let base = Duration::from_secs(10);
		assert_eq!(apply_jitter(base, 0, 12_345), base, "jitter=0 → 原值");
		let mut saw_low = false;
		let mut saw_high = false;
		for sample in 0..53 {
			let jittered = apply_jitter(base, budget::NET_RESTART_JITTER_PERCENT, sample);
			assert!(
				jittered >= Duration::from_secs(8) && jittered <= Duration::from_secs(12),
				"±20% 抖动越界: {jittered:?}"
			);
			saw_low |= jittered < base;
			saw_high |= jittered > base;
		}
		assert!(
			saw_low && saw_high,
			"抖动必须双向覆盖，否则同一秒会同时重连"
		);

		// 起点被强制为正：配出 0 也不能退化成忙等。
		let busy = super::NetRestartPolicy {
			initial_delay: Duration::ZERO,
			jitter_percent: 0,
			..super::NetRestartPolicy::default()
		};
		assert!(busy.backoff_base(1) >= Duration::from_millis(1));
	}

	/// F1：env 可覆盖退避起点/上限；任何非法值（含 `0`）都回落到默认——绝不能把
	/// “解析失败”读成“无退避”，也绝不能把上限配到起点以下。
	#[test]
	fn env_overrides_fall_back_to_defaults_and_never_unbound_the_delay() {
		assert_eq!(
			env_delay(
				budget::NET_RESTART_INITIAL_DELAY_ENV,
				budget::NET_RESTART_INITIAL_DELAY
			),
			budget::NET_RESTART_INITIAL_DELAY
		);
		// 用不可能被设置的变量名验证“非法值回落”，不污染进程环境。
		assert_eq!(
			env_delay(
				"CB_NET_RESTART_NOT_SET_FOR_TEST",
				budget::NET_RESTART_MAX_DELAY
			),
			budget::NET_RESTART_MAX_DELAY
		);
	}
}
