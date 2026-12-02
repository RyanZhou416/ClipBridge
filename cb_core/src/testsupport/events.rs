// cb_core/src/testsupport/events.rs
//
// G5（§4.10.1）：事件收集器 + **类型化**断言。
//
// 分层原则（§4.11.2 #13）：
// - 线格式仍然是 §4.5.6 的 JSON 信封，字符串解析只发生在 `parse_envelope` 一处；
// - 断言只碰 `CoreEvent` 枚举与 `seq`，不再拼/比 `{"type": "..."}` 字面量；
// - 旧接口（`wait_type(&str)` / `Value` 断言）保留：既有用例与手工排查仍可用，
//   但新用例应走 `assert_event` / `assert_no_event` / `wait_event`。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::api::events::{CoreEvent, EventEnvelope};

/// 一条已到达壳的事件：信封头 + 类型化负载。
///
/// `seq` 是 sink 分配的实例内单调序号（§4.5.6），因此“按 seq 断言”可以同时
/// 验证“事件到了”和“信封没有乱序/丢关键事件”。
#[derive(Debug, Clone)]
pub struct CollectedEvent {
	pub instance_id: String,
	pub seq: u64,
	pub ts_ms: i64,
	pub event: CoreEvent,
}

impl CollectedEvent {
	/// 还原成 §4.5.6 的线格式信封（打印/排查用，不参与断言）。
	pub fn envelope(&self) -> EventEnvelope {
		EventEnvelope::new(
			self.instance_id.clone(),
			self.seq,
			self.ts_ms,
			self.event.clone(),
		)
	}

	/// 事件名（`PEER_ONLINE` 等）。**只用于失败信息**，断言不比较字符串。
	pub fn name(&self) -> String {
		serde_json::to_value(&self.event)
			.ok()
			.and_then(|value| {
				value
					.get("type")
					.and_then(Value::as_str)
					.map(ToString::to_string)
			})
			.unwrap_or_else(|| "<unparsed>".to_string())
	}
}

/// 收集器内部记录：原始 JSON（旧接口用）+ 解析后的事件（新接口用）。
struct Recorded {
	value: Value,
	typed: Option<CollectedEvent>,
}

/// 收集 Core 发出的事件（JSON 信封），并提供“等待/断言”能力。
pub struct EventCollector {
	buf: Mutex<Vec<Recorded>>,
	cv: Condvar,
	/// 不是 §4.5.6 信封（或枚举不认识）的投递条数：夹具自检用。
	unparsed: AtomicU64,
}

impl Default for EventCollector {
	fn default() -> Self {
		Self::new()
	}
}

impl EventCollector {
	pub fn new() -> Self {
		Self {
			buf: Mutex::new(Vec::new()),
			cv: Condvar::new(),
			unparsed: AtomicU64::new(0),
		}
	}

	/// 取走所有原始事件（旧接口）。
	pub fn drain(&self) -> Vec<Value> {
		let mut guard = self.buf.lock().unwrap();
		std::mem::take(&mut *guard)
			.into_iter()
			.map(|recorded| recorded.value)
			.collect()
	}

	/// 取走所有类型化事件（新接口）。
	pub fn drain_typed(&self) -> Vec<CollectedEvent> {
		let mut guard = self.buf.lock().unwrap();
		std::mem::take(&mut *guard)
			.into_iter()
			.filter_map(|recorded| recorded.typed)
			.collect()
	}

	/// 已收到的类型化事件快照（不移除）。
	pub fn recorded(&self) -> Vec<CollectedEvent> {
		let guard = self.buf.lock().unwrap();
		guard
			.iter()
			.filter_map(|recorded| recorded.typed.clone())
			.collect()
	}

	/// 等待并取走第一个满足谓词的事件（旧接口：按 JSON 断言）。
	pub fn wait_where<F>(&self, timeout: Duration, pred: F) -> Option<Value>
	where
		F: Fn(&Value) -> bool,
	{
		let deadline = Instant::now() + timeout;
		let mut guard = self.buf.lock().unwrap();

		loop {
			if let Some(index) = guard.iter().position(|recorded| pred(&recorded.value)) {
				return Some(guard.remove(index).value);
			}

			let now = Instant::now();
			if now >= deadline {
				return None;
			}

			let (next, _) = self.cv.wait_timeout(guard, deadline - now).unwrap();
			guard = next;
		}
	}

	/// 等待并取走第一个类型为 `typ` 的事件（旧接口：字符串类型名）。
	pub fn wait_type(&self, timeout: Duration, typ: &str) -> Option<Value> {
		self.wait_where(timeout, |value| {
			value.get("type").and_then(Value::as_str) == Some(typ)
		})
	}

	/// 等待并取走第一个满足谓词的 `CoreEvent`（新接口；按枚举 + seq 断言）。
	pub fn wait_event<F>(&self, timeout: Duration, pred: F) -> Option<CollectedEvent>
	where
		F: Fn(&CoreEvent) -> bool,
	{
		let deadline = Instant::now() + timeout;
		let mut guard = self.buf.lock().unwrap();

		loop {
			if let Some(index) = guard.iter().position(|recorded| {
				recorded
					.typed
					.as_ref()
					.is_some_and(|typed| pred(&typed.event))
			}) {
				return guard.remove(index).typed;
			}

			let now = Instant::now();
			if now >= deadline {
				return None;
			}

			let (next, _) = self.cv.wait_timeout(guard, deadline - now).unwrap();
			guard = next;
		}
	}

	/// 断言在 `timeout` 内收到满足谓词的事件；超时的失败信息会列出“已看到什么”。
	pub fn assert_event<F>(&self, timeout: Duration, pred: F) -> CollectedEvent
	where
		F: Fn(&CoreEvent) -> bool,
	{
		self.wait_event(timeout, pred).unwrap_or_else(|| {
			let seen = self.recorded();
			let names: Vec<String> = seen.iter().map(CollectedEvent::name).collect();
			panic!(
				"timeout ({timeout:?}) 等待事件；已收到 {} 条（{}），另有 {} 条无法解析成 CoreEvent",
				seen.len(),
				names.join(", "),
				self.unparsed()
			);
		})
	}

	/// 断言 `within_ms` 内**没有**满足谓词的事件（“不应该发生”的场景）。
	pub fn assert_no_event<F>(&self, within_ms: u64, pred: F)
	where
		F: Fn(&CoreEvent) -> bool,
	{
		if let Some(event) = self.wait_event(Duration::from_millis(within_ms), pred) {
			panic!(
				"不应出现的事件在 {within_ms} ms 内到达：seq={} type={} payload={:?}",
				event.seq,
				event.name(),
				event.event
			);
		}
	}

	/// 已收到事件的 `seq` 序列（收包顺序，用于单调性/缺口断言）。
	pub fn seqs(&self) -> Vec<u64> {
		self.recorded().iter().map(|event| event.seq).collect()
	}

	/// 断言已收到事件的 `seq` 严格递增（§4.5.6 的顺序契约）。
	pub fn assert_seq_monotonic(&self) -> Vec<u64> {
		let seqs = self.seqs();
		for pair in seqs.windows(2) {
			assert!(
				pair[0] < pair[1],
				"事件 seq 必须严格递增：{seqs:?}（{} -> {}）",
				pair[0],
				pair[1]
			);
		}
		seqs
	}

	/// 无法解析成 `CoreEvent` 的投递条数（>0 说明有 producer 在绕开类型化事件）。
	pub fn unparsed(&self) -> u64 {
		self.unparsed.load(Ordering::Relaxed)
	}
}

/// 轻量断言器（旧接口）：基于同一个 `EventCollector` 做更直观的 `Value` 断言。
pub struct EventAsserter<'a> {
	c: &'a EventCollector,
}

impl<'a> EventAsserter<'a> {
	pub fn new(c: &'a EventCollector) -> Self {
		Self { c }
	}

	pub fn wait_type(&self, timeout: Duration, typ: &str) -> Value {
		self.c
			.wait_type(timeout, typ)
			.unwrap_or_else(|| panic!("timeout waiting event type={typ}"))
	}

	pub fn wait_where<F>(&self, timeout: Duration, pred: F) -> Value
	where
		F: Fn(&Value) -> bool,
	{
		self.c
			.wait_where(timeout, pred)
			.unwrap_or_else(|| panic!("timeout waiting event predicate"))
	}

	pub fn try_wait_where<F>(&self, timeout: Duration, pred: F) -> Option<Value>
	where
		F: Fn(&Value) -> bool,
	{
		self.c.wait_where(timeout, pred)
	}

	pub fn assert_no_where<F>(&self, duration: Duration, pred: F)
	where
		F: Fn(&Value) -> bool,
	{
		if let Some(value) = self.c.wait_where(duration, pred) {
			panic!("unexpected event: {value}");
		}
	}
}

/// 把 §4.5.6 的信封（`{instance_id, seq, ts_ms, type, payload}`）还原成
/// `CoreEvent`：`type` 与 `payload` 重新拼成内部标记枚举的形状。
fn parse_envelope(value: &Value) -> Option<CollectedEvent> {
	let instance_id = value.get("instance_id")?.as_str()?.to_string();
	let seq = value.get("seq")?.as_u64()?;
	let ts_ms = value.get("ts_ms")?.as_i64()?;
	let ty = value.get("type")?.as_str()?;
	let Value::Object(payload) = value.get("payload")? else {
		return None;
	};

	let mut object = serde_json::Map::with_capacity(payload.len() + 1);
	object.insert("type".to_string(), Value::String(ty.to_string()));
	for (key, item) in payload {
		object.insert(key.clone(), item.clone());
	}
	let event: CoreEvent = serde_json::from_value(Value::Object(object)).ok()?;
	Some(CollectedEvent {
		instance_id,
		seq,
		ts_ms,
		event,
	})
}

// 实现 CoreEventSink：把字符串 JSON 解析成 Value 存起来（并顺带解析成 CoreEvent）
impl crate::api::CoreEventSink for EventCollector {
	fn emit(&self, event_json: String) {
		let Ok(value) = serde_json::from_str::<Value>(&event_json) else {
			self.unparsed.fetch_add(1, Ordering::Relaxed);
			return;
		};
		let typed = parse_envelope(&value);
		if typed.is_none() {
			self.unparsed.fetch_add(1, Ordering::Relaxed);
		}
		let mut guard = self.buf.lock().unwrap();
		guard.push(Recorded { value, typed });
		self.cv.notify_all();
	}
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use super::EventCollector;
	use crate::api::error::ErrorCode;
	use crate::api::events::{CoreEvent, CorePhase, EventEnvelope};
	use crate::api::CoreEventSink;

	fn deliver(collector: &EventCollector, seq: u64, event: CoreEvent) {
		let envelope = EventEnvelope::new("inst-test", seq, 1_730_000_000_000, event);
		collector.emit(envelope.to_json_string());
	}

	/// 类型化断言靠枚举变体而不是字符串：同样的 `PEER_ONLINE` 只匹配到谓词。
	#[test]
	fn typed_assertions_match_the_enum_variant() {
		let collector = EventCollector::new();
		deliver(
			&collector,
			1,
			CoreEvent::CorePhase {
				phase: CorePhase::Running,
				step: None,
			},
		);
		deliver(
			&collector,
			2,
			CoreEvent::PeerOnline {
				device_id: "dev-b".to_string(),
				name: None,
				addr: None,
			},
		);

		let event = collector.assert_event(Duration::from_secs(1), |event| {
			matches!(
				event,
				CoreEvent::PeerOnline { device_id, .. } if device_id.as_str() == "dev-b"
			)
		});
		assert_eq!(event.seq, 2, "断言返回的事件必须带 sink 分配的 seq");
		assert_eq!(event.instance_id, "inst-test");
		assert_eq!(event.name(), "PEER_ONLINE");
	}

	/// `assert_no_event` 必须按“窗口内没有匹配”判定，而不是永远成功/失败。
	#[test]
	fn assert_no_event_only_fails_on_a_match() {
		let collector = EventCollector::new();
		deliver(
			&collector,
			1,
			CoreEvent::CoreError {
				code: ErrorCode::EventBackpressure,
				scope: crate::api::events::EventScope::Plane,
				retryable: true,
				affects_session: false,
				message: None,
			},
		);

		// 不匹配 → 通过（窗口很短，避免拖慢测试）。
		collector.assert_no_event(5, |event| matches!(event, CoreEvent::PeerOffline { .. }));
		// 匹配 → 必须 panic（用 catch_unwind 断言它真的失败了）。
		let matched = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
			collector.assert_no_event(5, |event| matches!(event, CoreEvent::CoreError { .. }));
		}));
		assert!(matched.is_err(), "出现匹配事件时 assert_no_event 必须失败");
	}

	/// drain/seq/单调性：类型化视图与旧 JSON 视图共享同一份缓冲。
	#[test]
	fn typed_and_legacy_views_stay_consistent() {
		let collector = EventCollector::new();
		deliver(
			&collector,
			7,
			CoreEvent::TransferCancelled {
				transfer_id: "tr-1".to_string(),
			},
		);
		deliver(
			&collector,
			9,
			CoreEvent::TransferCancelled {
				transfer_id: "tr-2".to_string(),
			},
		);
		assert_eq!(collector.seqs(), vec![7, 9]);
		assert_eq!(collector.assert_seq_monotonic(), vec![7, 9]);
		assert_eq!(collector.unparsed(), 0);

		let typed = collector.drain_typed();
		assert_eq!(typed.len(), 2);
		assert_eq!(typed[1].seq, 9);
		assert!(collector.drain().is_empty(), "drain_typed 之后缓冲必须为空");
	}

	/// 旧接口（按线格式 type 字符串）保持可用：既有用例与排查脚本按 type 断言。
	#[test]
	fn legacy_wait_type_still_works() {
		let collector = EventCollector::new();
		deliver(
			&collector,
			1,
			CoreEvent::PeerOffline {
				device_id: "dev-b".to_string(),
				reason: "HeartbeatTimeout".to_string(),
			},
		);
		let value = collector
			.wait_type(Duration::from_secs(1), "PEER_OFFLINE")
			.expect("legacy wait_type 必须还能命中");
		assert_eq!(value["payload"]["device_id"], "dev-b");
	}

	/// 非信封投递（例如绕过 proxy 的旧 JSON）必须被计数，而不是静默当成事件。
	#[test]
	fn non_envelope_payloads_are_counted_as_unparsed() {
		let collector = EventCollector::new();
		collector.emit(r#"{"type":"PEER_ONLINE","device_id":"dev-b"}"#.to_string());
		assert_eq!(collector.unparsed(), 1);
		assert!(collector.drain_typed().is_empty());
		assert_eq!(collector.seqs(), Vec::<u64>::new());
	}
}
