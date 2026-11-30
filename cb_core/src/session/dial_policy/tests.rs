// cb_core/src/session/dial_policy/tests.rs
//
// SIZE-session 阶段 5（纯移动，零行为变更）：从 `session/dial_policy.rs` 原样搬来的
// `#[cfg(test)] mod tests` 模块体；模块路径与用例名完全不变（`session::dial_policy::tests::*`）。

use super::*;

fn policy() -> DialPolicy<u16> {
	DialPolicy::with_params(
		Duration::from_secs(1),
		Duration::from_secs(64),
		0.2,
		3, // 阈值调小：测试里 3 次失败就熔断
	)
}

#[test]
#[allow(clippy::cast_precision_loss)] // 测试里只做区间比较
fn backoff_is_exponential_capped_and_jittered_within_bounds() {
	let mut p = policy();
	p.set_jitter_seed(0x1234_5678_9ABC_DEF0);
	for n in 1..=12u32 {
		let exp = n - 1;
		let raw = (1000u64 << exp.min(63)).min(64_000) as f64;
		let lo = (raw * 0.8).floor() as i64;
		let hi = (raw * 1.2).ceil() as i64;
		for _ in 0..8 {
			let d = p.backoff_delay_ms(n);
			assert!(
				d >= lo.max(1) && d <= hi,
				"fail_count={n} delay={d} 不在 [{lo}, {hi}] 内"
			);
		}
	}
	// 封顶：第 8 次开始原始值就是 cap（64 s）。
	let capped = p.backoff_delay_ms(8);
	assert!(
		(51_200..=76_800).contains(&capped),
		"cap 之后应落在 64s ±20% 区间，实际 {capped}"
	);
}

#[test]
fn jitter_is_not_deterministic_but_stays_in_band() {
	let mut p = policy();
	p.set_jitter_seed(42);
	let samples: Vec<i64> = (0..32).map(|_| p.backoff_delay_ms(1)).collect();
	let min = *samples.iter().min().unwrap();
	let max = *samples.iter().max().unwrap();
	assert!(min >= 800, "抖动下限被击穿: {min}");
	assert!(max <= 1200, "抖动上限被击穿: {max}");
	assert!(min != max, "抖动没有生效：所有样本都相同（{min}）");
}

#[test]
fn discovery_peer_is_dialled_once_and_pending_blocks_double_dial() {
	let mut p = policy();
	assert_eq!(
		p.observe_peer("peer-a", 5001),
		DialDecision::Dial {
			bypass_backoff: true
		}
	);
	p.begin_dial("peer-a", 0);
	assert!(p.is_pending("peer-a"));
	// 双拨防线：还在拨号中时再收到发现信号 → 忽略。
	assert_eq!(p.observe_peer("peer-a", 5001), DialDecision::AlreadyDialing);
	assert_eq!(p.request_dial("peer-a", 10), DialDecision::AlreadyDialing);
}

#[test]
fn online_peer_is_not_dialled_again() {
	let mut p = policy();
	let _ = p.observe_peer("peer-a", 5001);
	p.begin_dial("peer-a", 0);
	p.on_online("peer-a");
	assert!(p.is_online("peer-a"));
	assert_eq!(p.observe_peer("peer-a", 5001), DialDecision::AlreadyOnline);
	assert_eq!(
		p.request_dial("peer-a", 99_999),
		DialDecision::AlreadyOnline
	);
	assert_eq!(p.due_retries(99_999).len(), 0);
}

#[test]
fn failure_backs_off_and_request_dial_waits_until_due() {
	let mut p = policy();
	let _ = p.observe_peer("peer-a", 5001);
	p.begin_dial("peer-a", 1_000);
	let out = p.on_failure("peer-a", 2_000);
	let FailureOutcome::Backoff {
		fail_count,
		next_retry_ts_ms,
	} = out
	else {
		panic!("第 1 次失败不该熔断（阈值 3）: {out:?}");
	};
	assert_eq!(fail_count, 1);
	assert!(next_retry_ts_ms > 2_000, "退避时间没有往后推");
	match p.request_dial("peer-a", 2_000) {
		DialDecision::Wait { wait_ms } => assert_eq!(wait_ms, next_retry_ts_ms - 2_000),
		other => panic!("未到期应该是 Wait，实际 {other:?}"),
	}
	assert_eq!(
		p.request_dial("peer-a", next_retry_ts_ms),
		DialDecision::Dial {
			bypass_backoff: false
		}
	);
}

#[test]
fn consecutive_failures_open_the_circuit_and_stop_auto_retry() {
	let mut p = policy(); // 阈值 3
	let _ = p.observe_peer("peer-a", 5001);
	let mut now = 10_000;
	p.begin_dial("peer-a", now);
	assert!(matches!(
		p.on_failure("peer-a", now),
		FailureOutcome::Backoff { .. }
	));
	now += 60_000;
	p.begin_dial("peer-a", now);
	assert!(matches!(
		p.on_failure("peer-a", now),
		FailureOutcome::Backoff { .. }
	));
	now += 120_000;
	p.begin_dial("peer-a", now);
	let out = p.on_failure("peer-a", now);
	assert_eq!(out, FailureOutcome::CircuitOpen { fail_count: 3 });
	assert!(p.is_circuit_open("peer-a"));
	// 熔断后不再自动重试，也不接受普通拨号请求。
	assert_eq!(p.due_retries(i64::MAX - 1).len(), 0);
	assert_eq!(
		p.request_dial("peer-a", i64::MAX - 1),
		DialDecision::CircuitOpen
	);
	// 新的发现信号视为新时机：清熔断、保留失败计数、放行一次（半开）。
	assert_eq!(
		p.observe_peer("peer-a", 5001),
		DialDecision::Dial {
			bypass_backoff: true
		}
	);
	assert!(!p.is_circuit_open("peer-a"));
	assert_eq!(p.fail_count("peer-a"), 3, "发现信号不该清零失败计数");
}

#[test]
fn online_resets_fail_count_and_circuit() {
	let mut p = policy();
	let _ = p.observe_peer("peer-a", 5001);
	p.begin_dial("peer-a", 1);
	let _ = p.on_failure("peer-a", 2);
	p.begin_dial("peer-a", 3);
	let _ = p.on_failure("peer-a", 4);
	assert_eq!(p.fail_count("peer-a"), 2);
	p.on_online("peer-a");
	assert_eq!(p.fail_count("peer-a"), 0);
	assert!(!p.is_circuit_open("peer-a"));
	assert!(!p.is_pending("peer-a"));
}

#[test]
fn due_retries_only_returns_failed_peers_with_address_that_are_due() {
	let mut p = policy();
	let _ = p.observe_peer("peer-a", 5001);
	// peer-ghost 只有"闻其名"的失败记录（地址未知），永远不会被自动重试。
	let _ = p.on_failure("peer-ghost", 0);
	p.begin_dial("peer-a", 1_000);
	let FailureOutcome::Backoff {
		next_retry_ts_ms, ..
	} = p.on_failure("peer-a", 1_100)
	else {
		panic!("一次失败不该熔断");
	};
	// 未到期：谁都不返回。
	assert_eq!(p.due_retries(next_retry_ts_ms - 1).len(), 0);
	// 到期：只有 peer-a（失败过 + 有地址）。
	assert_eq!(
		p.due_retries(next_retry_ts_ms),
		vec![("peer-a".to_string(), 5001)]
	);
	// 一旦进入拨号中，就不再出现在到期列表里。
	p.begin_dial("peer-a", next_retry_ts_ms);
	assert_eq!(p.due_retries(next_retry_ts_ms).len(), 0);
}

#[test]
fn begin_dial_holds_next_retry_to_avoid_reentry() {
	let mut p = policy();
	let _ = p.observe_peer("peer-a", 5001);
	// 首次拨号没有 hold（历史行为：只有退避重试分支才推后）。
	p.begin_dial("peer-a", 1_000);
	assert_eq!(p.next_retry_ts_ms("peer-a"), Some(0));
	// 失败之后的重试才把重试时间hold 到 now + 5 s。
	let FailureOutcome::Backoff { .. } = p.on_failure("peer-a", 1_100) else {
		panic!("一次失败不该熔断");
	};
	p.begin_dial("peer-a", 90_000);
	assert_eq!(p.next_retry_ts_ms("peer-a"), Some(90_000 + RETRY_HOLD_MS));
}

#[test]
fn unknown_peer_cannot_be_dialled_from_address_book() {
	let mut p = policy();
	assert_eq!(p.request_dial("ghost", 0), DialDecision::NoCandidate);
	assert!(p.candidate("ghost").is_none());
	// 但失败记账仍然会建一条"地址未知"的记录（历史 backoff_map 行为）。
	let out = p.on_failure("ghost", 5);
	assert!(matches!(out, FailureOutcome::Backoff { fail_count: 1, .. }));
	assert_eq!(p.request_dial("ghost", 10_000), DialDecision::NoCandidate);
}
