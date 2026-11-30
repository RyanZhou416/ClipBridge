// cb_core/src/session/supervisor/tests.rs
//
// SIZE-session 阶段 3（纯移动，零行为变更）：从 `session/supervisor.rs` 原样搬来的
// `#[cfg(test)] mod tests` 模块体；模块路径与用例名完全不变（`session::supervisor::tests::*`）。

use super::*;
use crate::api::CoreEventSink;
use std::sync::Mutex;

#[derive(Default)]
struct RecordingSink {
	events: Mutex<Vec<String>>,
}

impl RecordingSink {
	fn events(&self) -> Vec<String> {
		self.events.lock().unwrap().clone()
	}
}

impl CoreEventSink for RecordingSink {
	fn emit(&self, event_json: String) {
		self.events.lock().unwrap().push(event_json);
	}
}

fn supervisor() -> (SessionSupervisor<u16>, Arc<RecordingSink>) {
	let sink = Arc::new(RecordingSink::default());
	let mut sup: SessionSupervisor<u16> = SessionSupervisor::new(sink.clone());
	// 阈值 3、固定抖动种子：让熔断与退避都可复现。
	sup.policy = DialPolicy::with_params(
		std::time::Duration::from_secs(1),
		std::time::Duration::from_secs(64),
		0.2,
		3,
	);
	sup.set_jitter_seed(7);
	(sup, sink)
}

/// 一个不启动 actor 的最小句柄（`for_test` 保留接收端存活）。
fn handle(device_id: &str) -> SessionHandle {
	SessionHandle::for_test(device_id)
}

fn tracker() -> DialTracker {
	let rt = tokio::runtime::Builder::new_current_thread()
		.build()
		.unwrap();
	let jh = rt.spawn(async {});
	DialTracker {
		generation: 0,
		abort: jh.abort_handle(),
	}
}

#[test]
fn observe_peer_issues_a_ticket_and_second_observe_is_rejected() {
	let (mut sup, _sink) = supervisor();
	let DialDirective::Dial { ticket, candidate } = sup.observe_peer("peer-a", 5001) else {
		panic!("首次发现应允许拨号");
	};
	assert_eq!(ticket.device_id, "peer-a");
	assert_eq!(candidate, 5001);
	assert!(sup.is_pending("peer-a"));
	assert_eq!(
		sup.observe_peer("peer-a", 5001),
		DialDirective::AlreadyDialing
	);
}

#[test]
fn stale_ticket_cannot_install_a_second_session() {
	let (mut sup, _sink) = supervisor();
	let DialDirective::Dial { ticket: first, .. } = sup.observe_peer("peer-a", 5001) else {
		panic!("首次发现应允许拨号");
	};
	// 第一次装上了。
	let installed = sup.install_session(&first, handle("peer-a"), tracker());
	let SlotInstall::Installed { generation } = installed else {
		panic!("第一代应装上");
	};
	assert_eq!(sup.generation_of("peer-a"), Some(generation));
	// 迟到的第二条会话（同一张 ticket 再来一次）：必须被判为 Stale。
	let stale = sup.install_session(&first, handle("peer-a"), tracker());
	let SlotInstall::Stale {
		handle: stale_handle,
	} = stale
	else {
		panic!("重复装会话必须被拒绝（双拨防线）");
	};
	// 被拒的句柄交回调用方 shutdown；这里只断言它确实还是那个 peer 的句柄。
	assert_eq!(stale_handle.device_id(), "peer-a");
}

#[test]
fn late_online_notification_from_old_generation_is_dropped() {
	let (mut sup, _sink) = supervisor();
	let DialDirective::Dial { ticket: t1, .. } = sup.observe_peer("peer-a", 5001) else {
		panic!();
	};
	let SlotInstall::Installed { generation: g1 } =
		sup.install_session(&t1, handle("peer-a"), tracker())
	else {
		panic!("第一代应装上");
	};
	// 第一代死亡 → 槽位释放、记一次失败。
	let loss = sup.on_session_lost("peer-a", g1, 1_000);
	assert!(matches!(
		loss,
		Some(SessionLoss::Backoff { fail_count: 1, .. })
	));
	assert_eq!(sup.generation_of("peer-a"), None);
	// 旧代的迟到 Online 必须被丢弃。
	assert!(!sup.notify_online("peer-a", g1));
	assert!(!sup.policy.is_online("peer-a"));
	// 新一代装上后，旧代的迟到 Offline 也不能碰新会话。
	let DialDirective::Dial { ticket: t2, .. } = sup.observe_peer("peer-a", 5001) else {
		panic!("发现信号应给新时机");
	};
	let SlotInstall::Installed { generation: g2 } =
		sup.install_session(&t2, handle("peer-a"), tracker())
	else {
		panic!("第二代应装上");
	};
	assert!(g2 > g1);
	assert!(sup.notify_online("peer-a", g2));
	assert!(
		sup.on_session_lost("peer-a", g1, 2_000).is_none(),
		"旧代 Offline 必须丢弃"
	);
	assert_eq!(sup.generation_of("peer-a"), Some(g2));
}

#[test]
fn consecutive_failures_emit_peer_requires_attention_once() {
	let (mut sup, sink) = supervisor();
	let mut now = 1_000;
	for round in 1..=3u32 {
		let DialDirective::Dial { ticket, .. } = sup.observe_peer("peer-a", 5001) else {
			panic!("round {round}: 发现信号应允许拨号");
		};
		let loss = sup.on_dial_failed(&ticket, now);
		if round < 3 {
			assert!(
				matches!(loss, Some(SessionLoss::Backoff { fail_count, .. }) if fail_count == round),
				"round {round}: 未到阈值应是退避，实际 {loss:?}"
			);
		} else {
			assert_eq!(
				loss,
				Some(SessionLoss::CircuitOpen { fail_count: 3 }),
				"第 3 次连续失败必须熔断"
			);
		}
		now += 100_000;
	}
	let events = sink.events();
	assert_eq!(events.len(), 1, "熔断只发一次事件: {events:?}");
	let evt: serde_json::Value = serde_json::from_str(&events[0]).unwrap();
	assert_eq!(evt["type"], "PEER_REQUIRES_ATTENTION");
	// 测试 sink 是**裸 sink**（不经 `EventSinkProxy`），看到的是 `CoreEvent`
	// 的扁平序列化；生产链路由代理把字段归一进 `payload`。
	assert_eq!(evt["device_id"], "peer-a");
	// C-1（t38）：类型化事件只保留 `reason`（含本地退避计数），不再是扁平
	// `state`/`fail_count` 字段；断言仍然锁住"熔断原因 + 第 3 次失败"两件事。
	let reason = evt["reason"].as_str().unwrap_or_default();
	assert!(reason.contains("circuit_open"), "reason={reason}");
	assert!(reason.contains("fail_count=3"), "reason={reason}");
	// 熔断后自动重试列表为空。
	assert_eq!(sup.due_retries(i64::MAX - 1).len(), 0);
}

#[test]
fn online_resets_backoff_and_events_stay_silent() {
	let (mut sup, sink) = supervisor();
	let DialDirective::Dial { ticket, .. } = sup.observe_peer("peer-a", 5001) else {
		panic!();
	};
	let _ = sup.on_dial_failed(&ticket, 10);
	assert_eq!(sup.fail_count("peer-a"), 1);
	let DialDirective::Dial { ticket: t2, .. } = sup.observe_peer("peer-a", 5001) else {
		panic!("发现信号应给新时机");
	};
	let SlotInstall::Installed { generation } =
		sup.install_session(&t2, handle("peer-a"), tracker())
	else {
		panic!("应装上");
	};
	assert!(sup.notify_online("peer-a", generation));
	assert_eq!(sup.fail_count("peer-a"), 0, "Online 必须清零失败计数");
	assert!(sink.events().is_empty(), "没有熔断就不该发事件");
}

#[test]
fn due_retries_hands_out_tickets_so_callers_cannot_skip_the_guard() {
	let (mut sup, _sink) = supervisor();
	// 只调一次 observe_peer：第二次会正确返回 AlreadyDialing（防重复拨号），
	// 与 `due_retries` 的 ticket 语义无关，所以不重复调用。
	let DialDirective::Dial { ticket, .. } = sup.observe_peer("peer-a", 5001) else {
		panic!();
	};
	let _ = sup.on_dial_failed(&ticket, 1_000);
	// 未到期：没有 ticket。
	assert_eq!(sup.due_retries(1_001).len(), 0);
	// 到期：返回 ticket + 候选地址，并且内部已标成"拨号中"。
	let now = 1_000 + 64_000;
	let due = sup.due_retries(now);
	assert_eq!(due.len(), 1);
	let (ticket, candidate) = due.into_iter().next().unwrap();
	assert_eq!(ticket.device_id, "peer-a");
	assert_eq!(candidate, 5001);
	assert!(sup.is_pending("peer-a"));
	// 同一个未装上的 ticket 可以让失败再次记账（拨号任务失败路径）。
	assert!(matches!(
		sup.on_dial_failed(&ticket, now),
		Some(SessionLoss::Backoff { fail_count: 2, .. })
	));
}

#[test]
fn stale_dial_failure_does_not_touch_the_new_generation() {
	let (mut sup, _sink) = supervisor();
	let DialDirective::Dial { ticket: t1, .. } = sup.observe_peer("peer-a", 5001) else {
		panic!();
	};
	// t1 失败 → 许可被撤销，进入退避。
	assert!(matches!(
		sup.on_dial_failed(&t1, 5),
		Some(SessionLoss::Backoff { fail_count: 1, .. })
	));
	// 新一次发现领到 t2。
	let DialDirective::Dial { ticket: t2, .. } = sup.observe_peer("peer-a", 5001) else {
		panic!("发现信号应给新时机");
	};
	assert_ne!(t1.generation, t2.generation);
	// t1 的迟到失败通知：世代已退役，不能再记一次账。
	assert!(sup.on_dial_failed(&t1, 6).is_none());
	assert_eq!(sup.fail_count("peer-a"), 1, "旧票的失败不能记账");
}

#[test]
fn display_state_prefers_backoff_then_connecting_then_discovered() {
	let (mut sup, _sink) = supervisor();
	assert_eq!(
		sup.display_state("ghost", 0),
		crate::api::PeerConnectionState::Discovered
	);
	let DialDirective::Dial { ticket, .. } = sup.observe_peer("peer-a", 5001) else {
		panic!();
	};
	// 首次拨号（无失败记录）：展示 Connecting。
	assert_eq!(
		sup.display_state("peer-a", 0),
		crate::api::PeerConnectionState::Connecting
	);
	let _ = sup.on_dial_failed(&ticket, 1_000);
	// 退避窗口内 → Backoff。
	assert_eq!(
		sup.display_state("peer-a", 1_001),
		crate::api::PeerConnectionState::Backoff
	);
}
