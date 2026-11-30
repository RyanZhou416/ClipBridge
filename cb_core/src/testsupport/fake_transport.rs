// cb_core/src/testsupport/fake_transport.rs
//
// G5（§4.10.1）：inproc 假链路 + **可注入故障**（断线 / 延迟 / 半包 / 黑洞）。
//
// 用途（§4.4.4 / §4.4.5 / §4.4.10 的不变量测试）：
// - **取消安全**：`frame_delay` 把“投递中”拉长，可在投递期间调用 `disconnect()`；
// - **背压**：`blackhole_after_frames` 让对端不再“消费”，观察有界队列的行为；
// - **半包**：`half_frame_at` 只投递前 N 字节，剩余进 `pending_tail`，模拟
//   “帧已开始但未收全”，用于验证接收侧组装/超时；
// - **断线**：`disconnect_after_frames` 或显式 `disconnect()`，双方收到**类型化**
//   的 `PEER_OFFLINE`（`Core::emit_event(CoreEvent)`，不再拼 JSON 字符串）。
//
// 三个层次，便于单独测试：
// - [`FaultProfile`]：纯配置（默认 = 无故障）；
// - [`FaultLink`]：只有状态机的链路（不依赖 `Core`，可独立单测）；
// - [`LinkHandle`]：把链路状态接到两个 `Core` 的事件出口上。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use crate::api::error::ErrorCode;
use crate::api::events::{CoreEvent, EventScope};
use crate::api::Core;

use super::core::TestCore;

/// 注入到假链路上的故障（`Default` = 无故障）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FaultProfile {
	/// 建链前的延迟（模拟发现/握手慢）。
	pub connect_delay: Option<Duration>,
	/// 每一帧投递前的延迟（模拟高延迟链路）。
	pub frame_delay: Option<Duration>,
	/// 建链直接失败：A 侧收到 `CORE_ERROR(CONN_CLOSED)`。
	pub fail_connect: bool,
	/// 第 N 帧投递完成后断线（N 从 1 开始）。
	pub disconnect_after_frames: Option<usize>,
	/// 第 N 帧起全部丢弃（不触发断线）。
	pub blackhole_after_frames: Option<usize>,
	/// 第 `index` 帧（从 0 开始）只投递前 `keep` 字节，其余进 `pending_tail`。
	pub half_frame_at: Option<(usize, usize)>,
}

impl FaultProfile {
	#[must_use]
	pub fn none() -> Self {
		Self::default()
	}

	#[must_use]
	pub fn with_connect_delay(delay: Duration) -> Self {
		Self {
			connect_delay: Some(delay),
			..Self::default()
		}
	}

	#[must_use]
	pub fn with_frame_delay(delay: Duration) -> Self {
		Self {
			frame_delay: Some(delay),
			..Self::default()
		}
	}

	#[must_use]
	pub fn with_fail_connect() -> Self {
		Self {
			fail_connect: true,
			..Self::default()
		}
	}

	#[must_use]
	pub fn with_disconnect_after(frames: usize) -> Self {
		Self {
			disconnect_after_frames: Some(frames),
			..Self::default()
		}
	}

	#[must_use]
	pub fn with_blackhole_after(frames: usize) -> Self {
		Self {
			blackhole_after_frames: Some(frames),
			..Self::default()
		}
	}

	#[must_use]
	pub fn with_half_frame(index: usize, keep: usize) -> Self {
		Self {
			half_frame_at: Some((index, keep)),
			..Self::default()
		}
	}
}

/// 一帧在假链路上的投递结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
	/// 整帧投递完成。
	Delivered { frame: usize, bytes: usize },
	/// 半包：只投递了 `delivered` 字节，`buffered` 字节留在 `pending_tail()`。
	Half {
		frame: usize,
		delivered: usize,
		buffered: usize,
	},
	/// 被黑洞丢弃（链路仍在）。
	Dropped { frame: usize, reason: DropReason },
	/// 链路已断（或投递前就已断开）。
	Disconnected,
}

/// 丢弃原因（用于断言“丢”和“断”是两种不同故障）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
	Blackholed,
}

#[derive(Debug, Default)]
struct LinkState {
	frames: usize,
	delivered_bytes: usize,
	tail: Vec<u8>,
	down: bool,
}

/// 只有状态机的假链路（不依赖 `Core`，可单独单测）。
pub struct FaultLink {
	profile: FaultProfile,
	state: Mutex<LinkState>,
	/// “刚刚进入 down”的一次性标记：`LinkHandle` 据此发 `PEER_OFFLINE`。
	down_transition: AtomicBool,
}

impl FaultLink {
	#[must_use]
	pub fn new(profile: FaultProfile) -> Self {
		Self {
			profile,
			state: Mutex::new(LinkState::default()),
			down_transition: AtomicBool::new(false),
		}
	}

	#[must_use]
	pub fn profile(&self) -> FaultProfile {
		self.profile
	}

	/// 投递一帧（`payload` 是这一帧的完整字节）。
	pub fn send(&self, payload: &[u8]) -> Delivery {
		if let Some(delay) = self.profile.frame_delay {
			std::thread::sleep(delay);
		}

		let mut state = self.state.lock().unwrap();
		if state.down {
			return Delivery::Disconnected;
		}

		let frame = state.frames + 1;
		state.frames = frame;

		if let Some(limit) = self.profile.blackhole_after_frames {
			if frame > limit {
				return Delivery::Dropped {
					frame,
					reason: DropReason::Blackholed,
				};
			}
		}

		if let Some((index, keep)) = self.profile.half_frame_at {
			if index + 1 == frame && keep < payload.len() {
				state.tail.extend_from_slice(&payload[keep..]);
				return Delivery::Half {
					frame,
					delivered: keep,
					buffered: payload.len() - keep,
				};
			}
		}

		state.delivered_bytes += payload.len();
		if let Some(limit) = self.profile.disconnect_after_frames {
			if frame >= limit {
				state.down = true;
				self.down_transition.store(true, Ordering::Release);
			}
		}
		Delivery::Delivered {
			frame,
			bytes: payload.len(),
		}
	}

	/// 主动断线；返回 true 表示这次调用真的把链路从“通”变成“断”。
	pub fn disconnect(&self) -> bool {
		let mut state = self.state.lock().unwrap();
		if state.down {
			return false;
		}
		state.down = true;
		true
	}

	#[must_use]
	pub fn is_down(&self) -> bool {
		self.state.lock().unwrap().down
	}

	#[must_use]
	pub fn frames_sent(&self) -> usize {
		self.state.lock().unwrap().frames
	}

	#[must_use]
	pub fn delivered_bytes(&self) -> usize {
		self.state.lock().unwrap().delivered_bytes
	}

	/// 半包剩下的字节（尚未被“接收方”读走）。
	#[must_use]
	pub fn pending_tail(&self) -> Vec<u8> {
		self.state.lock().unwrap().tail.clone()
	}

	/// 取走半包剩下的字节（模拟接收方继续读取）。
	pub fn take_tail(&self) -> Vec<u8> {
		let mut state = self.state.lock().unwrap();
		std::mem::take(&mut state.tail)
	}

	/// 取出并清除“刚刚断线”标记（每次断线只应上报一次）。
	pub fn take_down_transition(&self) -> bool {
		self.down_transition.swap(false, Ordering::AcqRel)
	}
}

/// inproc "假网络"：连接两个 `TestCore`，并可注入故障。
///
/// 事件语义（与既有 M1 测试一致）：
/// - `account_uid` 相同：双方收到 `PEER_ONLINE`；
/// - `account_uid` 不同：A 侧收到 `CORE_ERROR(AUTH_ACCOUNT_MISMATCH, affects_session=true)`；
/// - 断线：双方收到 `PEER_OFFLINE`。
pub struct FakeTransport {
	profile: FaultProfile,
}

impl Default for FakeTransport {
	fn default() -> Self {
		Self::new()
	}
}

impl FakeTransport {
	#[must_use]
	pub fn new() -> Self {
		Self {
			profile: FaultProfile::none(),
		}
	}

	#[must_use]
	pub fn with_faults(profile: FaultProfile) -> Self {
		Self { profile }
	}

	#[must_use]
	pub fn profile(&self) -> FaultProfile {
		self.profile
	}

	/// 连接两个 `TestCore`，返回可断线/可注入帧的句柄。
	pub fn connect_pair(&self, a: &TestCore, b: &TestCore) -> LinkHandle {
		let a_id = a.core.inner.config().device_id.clone();
		let b_id = b.core.inner.config().device_id.clone();
		let a_name = a.core.inner.config().device_name.clone();
		let b_name = b.core.inner.config().device_name.clone();
		let a_account = a.core.inner.config().account_uid.clone();
		let b_account = b.core.inner.config().account_uid.clone();

		if let Some(delay) = self.profile.connect_delay {
			std::thread::sleep(delay);
		}

		let handle = LinkHandle {
			a: a.core.clone(),
			b: b.core.clone(),
			a_device_id: a_id,
			b_device_id: b_id,
			link: FaultLink::new(self.profile),
		};

		if self.profile.fail_connect {
			handle.down();
			handle.a.emit_event(CoreEvent::CoreError {
				code: ErrorCode::ConnClosed,
				scope: EventScope::Session,
				retryable: false,
				affects_session: true,
				message: Some("FakeTransport: fail_connect".to_string()),
			});
			return handle;
		}

		if a_account != b_account {
			handle.down();
			handle.a.emit_event(CoreEvent::CoreError {
				code: ErrorCode::AuthAccountMismatch,
				scope: EventScope::Session,
				retryable: false,
				affects_session: true,
				message: Some("FakeTransport: account_uid mismatch".to_string()),
			});
			return handle;
		}

		handle.a.emit_event(CoreEvent::PeerOnline {
			device_id: handle.b_device_id.clone(),
			name: Some(b_name),
			addr: None,
		});
		handle.b.emit_event(CoreEvent::PeerOnline {
			device_id: handle.a_device_id.clone(),
			name: Some(a_name),
			addr: None,
		});
		handle
	}
}

/// 一条假链路 + 两端的事件出口。
pub struct LinkHandle {
	a: Core,
	b: Core,
	a_device_id: String,
	b_device_id: String,
	link: FaultLink,
}

impl LinkHandle {
	/// 投递一帧；若这一帧导致断线，会顺带上报双方 `PEER_OFFLINE`。
	pub fn send(&self, payload: &[u8]) -> Delivery {
		let delivery = self.link.send(payload);
		if self.link.take_down_transition() {
			self.emit_offline();
		}
		delivery
	}

	/// 主动断线（幂等）；只有第一次真正断开时才上报事件。
	pub fn disconnect(&self) {
		if self.link.disconnect() {
			self.emit_offline();
		}
	}

	#[must_use]
	pub fn is_connected(&self) -> bool {
		!self.link.is_down()
	}

	#[must_use]
	pub fn frames_sent(&self) -> usize {
		self.link.frames_sent()
	}

	#[must_use]
	pub fn pending_tail(&self) -> Vec<u8> {
		self.link.pending_tail()
	}

	pub fn take_tail(&self) -> Vec<u8> {
		self.link.take_tail()
	}

	#[must_use]
	pub fn a_device_id(&self) -> &str {
		&self.a_device_id
	}

	#[must_use]
	pub fn b_device_id(&self) -> &str {
		&self.b_device_id
	}

	/// 先把链路标记为断开，再发事件（`connect_pair` 的失败路径用）。
	fn down(&self) {
		let _ = self.link.disconnect();
	}

	fn emit_offline(&self) {
		self.a.emit_event(CoreEvent::PeerOffline {
			device_id: self.b_device_id.clone(),
			reason: "FakeTransportDisconnect".to_string(),
		});
		self.b.emit_event(CoreEvent::PeerOffline {
			device_id: self.a_device_id.clone(),
			reason: "FakeTransportDisconnect".to_string(),
		});
	}
}

#[cfg(test)]
mod tests {
	use std::time::{Duration, Instant};

	use super::{Delivery, DropReason, FaultLink, FaultProfile};

	/// 半包：只投递前 N 字节，其余可被接收方取走；重复调用不会丢数据。
	#[test]
	fn half_frame_buffers_the_remainder() {
		let link = FaultLink::new(FaultProfile::with_half_frame(0, 3));
		assert_eq!(
			link.send(b"abcdef"),
			Delivery::Half {
				frame: 1,
				delivered: 3,
				buffered: 3
			}
		);
		assert_eq!(link.pending_tail(), b"def".to_vec());
		assert_eq!(link.take_tail(), b"def".to_vec());
		assert!(link.pending_tail().is_empty(), "取走后不得残留");
		assert_eq!(link.delivered_bytes(), 0, "半包不计入已完整投递字节");
	}

	/// 延迟：投递前确实等待（用于“投递期间断线”的取消安全用例）。
	#[test]
	fn frame_delay_is_applied_before_delivery() {
		let link = FaultLink::new(FaultProfile::with_frame_delay(Duration::from_millis(30)));
		let started = Instant::now();
		let delivery = link.send(b"payload");
		assert_eq!(delivery, Delivery::Delivered { frame: 1, bytes: 7 });
		assert!(
			started.elapsed() >= Duration::from_millis(25),
			"延迟必须真的发生：{:?}",
			started.elapsed()
		);
	}

	/// 黑洞：丢弃帧但链路仍通，并且**不是**断线事件。
	#[test]
	fn blackhole_after_n_frames_drops_without_disconnect() {
		let link = FaultLink::new(FaultProfile::with_blackhole_after(1));
		assert_eq!(link.send(b"a"), Delivery::Delivered { frame: 1, bytes: 1 });
		assert_eq!(
			link.send(b"b"),
			Delivery::Dropped {
				frame: 2,
				reason: DropReason::Blackholed
			}
		);
		assert!(!link.is_down(), "黑洞不是断线");
		assert!(!link.take_down_transition(), "黑洞不得上报断线");
	}

	/// 断线：第 N 帧投递完成后链路断开，断线标记只上报一次。
	#[test]
	fn disconnect_after_n_frames_closes_once() {
		let link = FaultLink::new(FaultProfile::with_disconnect_after(2));
		assert_eq!(link.send(b"a"), Delivery::Delivered { frame: 1, bytes: 1 });
		assert!(!link.take_down_transition(), "第 1 帧不应断线");
		assert_eq!(link.send(b"b"), Delivery::Delivered { frame: 2, bytes: 1 });
		assert!(link.is_down());
		assert!(link.take_down_transition(), "断线必须上报一次");
		assert!(!link.take_down_transition(), "只能上报一次");
		assert_eq!(link.send(b"c"), Delivery::Disconnected);
	}

	/// 主动断线幂等：第二次调用不再产生事件。
	#[test]
	fn explicit_disconnect_is_idempotent() {
		let link = FaultLink::new(FaultProfile::none());
		assert!(!link.is_down());
		assert!(link.disconnect());
		assert!(!link.disconnect());
		assert!(link.is_down());
	}

	/// 端到端：断线必须变成**类型化** `PEER_OFFLINE`（不靠字符串断言）。
	///
	/// 这条同时验证三件夹具能组合使用：`TestCore`（真实 Core + 收集器）→
	/// `FakeTransport`（建链）→ `EventCollector::assert_event`（枚举 + seq）。
	#[test]
	fn disconnect_emits_typed_peer_offline() {
		use crate::api::events::CoreEvent;
		use crate::testsupport::core::TestCore;
		use crate::testsupport::fake_transport::FakeTransport;

		let a = TestCore::new("cb_core", "fake_link_a", "dev-a", "A", "acct", "pw");
		let b = TestCore::new("cb_core", "fake_link_b", "dev-b", "B", "acct", "pw");
		let link = FakeTransport::new().connect_pair(&a, &b);

		a.assert_event(Duration::from_secs(5), |event| {
			matches!(event, CoreEvent::PeerOnline { device_id, .. } if device_id.as_str() == "dev-b")
		});

		link.disconnect();
		let offline = a.assert_event(Duration::from_secs(5), |event| {
			matches!(event, CoreEvent::PeerOffline { device_id, .. } if device_id.as_str() == "dev-b")
		});
		assert!(offline.seq > 0, "PEER_OFFLINE 必须带 sink 分配的 seq");
		assert_eq!(
			offline.name(),
			"PEER_OFFLINE",
			"类型化事件的 type 投影必须与 §4.5.6 一致"
		);
	}
}
