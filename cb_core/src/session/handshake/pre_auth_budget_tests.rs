// cb_core/src/session/handshake/pre_auth_budget_tests.rs
//
// SIZE-session 阶段 2（纯移动，零行为变更）：从 `session/handshake.rs` 原样搬来的
// `#[cfg(test)] mod pre_auth_budget_tests` 模块体；模块路径与用例名完全不变。

use super::{pre_auth_deadline_decision, PreAuthDeadline, DEFAULT_HANDSHAKE_TIMEOUT};

/// 默认预算 10 s 的毫秒表示。
fn timeout_ms() -> i64 {
	i64::try_from(DEFAULT_HANDSHAKE_TIMEOUT.as_millis()).expect("10s 能放进 i64")
}

#[test]
fn deadline_starts_at_pre_auth_and_is_not_reset_by_authenticating() {
	let t0 = 1_000_000; // 会话创建时刻（PreAuth）
	let timeout = timeout_ms();
	// PreAuth：刚开始，还活着。
	assert_eq!(
		pre_auth_deadline_decision(t0, t0, t0, timeout, false),
		PreAuthDeadline::Alive
	);
	// 进入 Authenticating 的中途（例如 OpaqueStart/Response/Finish 各阶段）：
	// 只要总耗时还在预算内就是 Alive —— 步进本身不产生新的预算。
	for spent in [1, timeout / 2, timeout - 1] {
		assert_eq!(
			pre_auth_deadline_decision(t0 + spent, t0, t0 + spent, timeout, false),
			PreAuthDeadline::Alive,
			"spent={spent}ms 仍在预算内"
		);
	}
	// 超过预算 1 ms：即使刚好走完 OPAQUE 最后一步，也必须 Expired。
	assert_eq!(
		pre_auth_deadline_decision(t0 + timeout + 1, t0, t0 + timeout + 1, timeout, false),
		PreAuthDeadline::Expired
	);
}

#[test]
fn pake_queueing_time_counts_against_the_same_budget() {
	let t0 = 5_000;
	let timeout = timeout_ms();
	// 模拟：OpaqueStart 在 t0+200 发出，服务端 PAKE（Argon2id）排队 9 s 才开跑，
	// 计算到 t0+9_900 完成。整个区间都还在预算内。
	assert_eq!(
		pre_auth_deadline_decision(t0 + 200, t0, t0 + 200, timeout, false),
		PreAuthDeadline::Alive
	);
	assert_eq!(
		pre_auth_deadline_decision(t0 + 9_900, t0, t0 + 9_900, timeout, false),
		PreAuthDeadline::Alive,
		"PAKE 排队 9.7s 仍在 10s 预算内"
	);
	// 排队再加计算一起超过预算：Expired（排队时间不会被"豁免"）。
	assert_eq!(
		pre_auth_deadline_decision(t0 + 10_500, t0, t0 + 10_500, timeout, false),
		PreAuthDeadline::Expired
	);
}

#[test]
fn pre_auth_ping_cannot_extend_the_budget() {
	let t0 = 0;
	let timeout = timeout_ms();
	// 恶意对端每 2 s 发一个 Ping：活动时间一直是"刚刚"，但预算照旧耗尽。
	for spent in [2_000, 4_000, 6_000, 8_000] {
		assert_eq!(
			pre_auth_deadline_decision(spent, t0, spent, timeout, false),
			PreAuthDeadline::Alive
		);
	}
	assert_eq!(
		pre_auth_deadline_decision(10_001, t0, 10_001, timeout, false),
		PreAuthDeadline::Expired,
		"Ping 刷新活动时间不能延长预认证预算（F4.2）"
	);
}

#[test]
fn online_retires_the_pre_auth_clock() {
	let t0 = 0;
	let timeout = timeout_ms();
	// 已 Online：预算不再适用，由普通空闲超时接管（与预算无关）。
	assert_eq!(
		pre_auth_deadline_decision(99_999_999, t0, 99_999_999, timeout, true),
		PreAuthDeadline::Online
	);
}
