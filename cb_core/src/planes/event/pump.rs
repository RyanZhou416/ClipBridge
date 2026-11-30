// cb_core/src/planes/event/pump.rs
//
// 事件执行体（§4.4.2 `cb-event-pump`，1 条线程）：事件队列 → 壳回调的**唯一**
// 调用点（§4.5.2）。本文件只做三件事：
//
// 1. 在专用 `cb-event-pump` 线程上消费 [`EventQueue`]（关键通道 + 合并后的进度通道）；
// 2. **绝不在锁/队列临界区内回调**：所有锁只覆盖「取走一条字符串」，
//    `on_event`/`CoreEventSink::emit` 在锁外调用（§4.4.4 阻塞边界）；
// 3. 关键通道满导致的丢弃在这里合成为一条 `CORE_ERROR{code: EVENT_BACKPRESSURE,
//    scope: PLANE}`（§4.4.5：绝不静默驱逐）；队列关闭后先发 `CORE_PHASE{Stopped}`
//    再永久静默（§4.4.9 阶段 6）。
//
// 同时维护对等体内存投影：[`super::registry::PeerRegistry`] 由本线程写入
// （copy-on-write），`api::queries` 侧只做无锁读。

use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::api::error::ErrorCode;
use crate::api::events::{CoreEvent, CorePhase, EventScope};
use crate::api::sink::{EventQueue, QueueRead, EVENT_PUMP_POLL};
use crate::api::CoreEventSink;

use super::registry::PeerRegistry;

/// `cb-event-pump` 线程句柄。
///
/// `join` 有界等待（§4.4.9：超时即放弃并记录，绝不死等），可重复调用。
///
/// `Clone` 共享同一个 join 槽位（`Arc<Mutex<Option<JoinHandle>>>`）：init 回滚
/// （H3）要在保留宿主所有权的同时，把「关闭队列 + join」登记成回滚动作；任一
/// 克隆先 `join` 后，其余克隆再调用直接返回 `true`（幂等）。
#[derive(Clone)]
pub struct EventPump {
	handle: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl EventPump {
	/// 启动唯一的 `cb-event-pump` 线程。
	///
	/// `sink` 是壳侧真正的回调实现（FFI/测试）；`registry` 用于对等体投影。
	///
	/// # Panics
	/// 操作系统拒绝创建线程时 panic（与 `cb-log-writer` 一致：启动期失败必须可见）。
	#[must_use]
	pub fn spawn(
		queue: EventQueue,
		sink: Arc<dyn CoreEventSink>,
		registry: Arc<PeerRegistry>,
	) -> Self {
		let handle = std::thread::Builder::new()
			.name("cb-event-pump".to_string())
			.spawn(move || pump_loop(&queue, &sink, &registry))
			.expect("failed to spawn cb-event-pump thread");
		Self {
			handle: Arc::new(Mutex::new(Some(handle))),
		}
	}

	/// 有界 join：`true` = 事件泵已在 `timeout` 内退出。
	pub fn join(&self, timeout: Duration) -> bool {
		let handle = {
			let mut guard = self
				.handle
				.lock()
				.unwrap_or_else(std::sync::PoisonError::into_inner);
			guard.take()
		};
		let Some(handle) = handle else {
			return true; // 已经 join 过
		};
		let deadline = Instant::now() + timeout;
		while !handle.is_finished() && Instant::now() < deadline {
			std::thread::sleep(Duration::from_millis(2));
		}
		if handle.is_finished() {
			let _ = handle.join();
			true
		} else {
			eprintln!(
				"[events] cb-event-pump did not exit within {timeout:?}; detaching \
                 (a slow shell callback is the likely cause)"
			);
			false
		}
	}
}

/// 事件泵主循环：只在开始时/关闭时各有一处锁外回调路径。
fn pump_loop(queue: &EventQueue, sink: &Arc<dyn CoreEventSink>, registry: &Arc<PeerRegistry>) {
	let mut reported_dropped = 0u64;
	loop {
		match queue.recv_timeout(EVENT_PUMP_POLL) {
			Ok(json) => deliver(sink, registry, json),
			Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
			Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
				// 生产者已关闭：排空剩余关键事件与合并进度，然后永久静默。
				while let Ok(json) = queue.try_recv() {
					deliver(sink, registry, json);
				}
				for json in queue.drain_progress() {
					deliver(sink, registry, json);
				}
				// 关闭后不会再有新事件入队：此处直接分配序号没有竞争。
				let _ = report_dropped(queue, sink, registry, reported_dropped);
				registry.advance_watermark(queue.current_seq());
				let stopped = queue.next_event_json(CoreEvent::CorePhase {
					phase: CorePhase::Stopped,
					step: None,
				});
				registry.advance_watermark(queue.current_seq());
				sink.emit(stopped);
				return;
			}
		}

		// 进度通道：锁内只 move 出最新值，回调在锁外（§4.4.4）。
		for json in queue.drain_progress() {
			deliver(sink, registry, json);
		}
		// 丢弃上报：每轮投递后都尝试一次 —— `read_or_synth` 只在“确认关键队列
		// 为空”的互斥区内分配新序号，因此持续流量不会把上报无限推迟，也不会
		// 让合成事件插到旧事件前面（详见 `report_dropped_when_idle`）。
		reported_dropped = report_dropped_when_idle(queue, sink, registry, reported_dropped);
		registry.advance_watermark(queue.current_seq());
	}
}

/// 投递一条事件：**先更新对等体投影（短写锁）→ 释放锁 → 再回调壳**。
///
/// 不变量（§4.4.2 / §4.5.2）：
/// 1. `on_event` 里读到的 `PeerRegistry` 快照一定已包含本事件（不会落后一拍）；
/// 2. 回调期间事件泵不持有任何锁（registry 写锁已释放，队列锁只在取字符串时持有）。
fn deliver(sink: &Arc<dyn CoreEventSink>, registry: &Arc<PeerRegistry>, json: String) {
	registry.apply_json(&json);
	sink.emit(json);
}

/// 关键通道丢弃上报：**只在关键队列空闲时调用**。
///
/// 合成事件的新序号必须大于所有已入队事件，否则回调侧 `seq` 会先跳高再回落
/// （外壳据 `seq` 检测缺口时会误判）。`read_or_synth` 在生产者入队互斥区内
/// 确认队列为空后才分配序号；若期间又有事件抢先入队，先投递它、本轮不合成。
fn report_dropped_when_idle(
	queue: &EventQueue,
	sink: &Arc<dyn CoreEventSink>,
	registry: &Arc<PeerRegistry>,
	reported: u64,
) -> u64 {
	let dropped = queue.dropped_critical();
	if dropped <= reported {
		return reported;
	}
	// `dropped` 计数是权威：`critical_drop_pending` 只是给生产者/诊断用的置位，
	// 不作为“是否需要上报”的依据（否则两次丢弃挤在合成窗口内时，第二次的
	// 置位会被 `take` 清掉，导致丢掉一次上报）。
	let message = format!("event critical queue full: {dropped} critical event(s) dropped");
	match queue.read_or_synth(|| CoreEvent::CoreError {
		code: ErrorCode::EventBackpressure,
		scope: EventScope::Plane,
		retryable: true,
		affects_session: false,
		message: Some(message),
	}) {
		QueueRead::Synth(json) => {
			let _ = queue.take_critical_drop_pending();
			registry.advance_watermark(queue.current_seq());
			deliver(sink, registry, json);
			dropped
		}
		QueueRead::Event(json) => {
			// 有事件在“超时”与“加锁”之间入队：先投递它，本轮不合成。
			deliver(sink, registry, json);
			reported
		}
		// 生产者正持有入队互斥区（队列满时的 50ms 等待循环）：本轮跳过，
		// 消费者绝不等这把锁（否则会拖慢排空、放大丢弃）。
		QueueRead::Disconnected | QueueRead::Busy => reported,
	}
}

/// 关闭路径的丢弃上报：生产者已关闭、队列已排空，序号分配没有竞争。
fn report_dropped(
	queue: &EventQueue,
	sink: &Arc<dyn CoreEventSink>,
	registry: &Arc<PeerRegistry>,
	reported: u64,
) -> u64 {
	let dropped = queue.dropped_critical();
	if dropped > reported {
		let _ = queue.take_critical_drop_pending();
		let json = queue.next_event_json(CoreEvent::CoreError {
			code: ErrorCode::EventBackpressure,
			scope: EventScope::Plane,
			retryable: true,
			affects_session: false,
			message: Some(format!(
				"event critical queue full: {dropped} critical event(s) dropped"
			)),
		});
		registry.advance_watermark(queue.current_seq());
		deliver(sink, registry, json);
	}
	dropped
}

#[cfg(test)]
mod tests {
	use super::{EventPump, EventQueue};
	use crate::api::events::CoreEvent;
	use crate::api::sink::{EventSeq, EventSink, EVENT_QUEUE_CAPACITY};
	use crate::api::CoreEventSink;
	use crate::planes::event::registry::PeerRegistry;
	use serde_json::Value;
	use std::sync::{Arc, Condvar, Mutex};
	use std::time::{Duration, Instant};

	/// 记录回调（含回调线程名），并提供带超时的等待。
	struct Recorder {
		events: Mutex<Vec<(Option<String>, String)>>,
		cv: Condvar,
	}

	impl Recorder {
		fn new() -> Arc<Self> {
			Arc::new(Self {
				events: Mutex::new(Vec::new()),
				cv: Condvar::new(),
			})
		}

		fn push(&self, json: String) {
			let mut guard = self.events.lock().unwrap();
			guard.push((std::thread::current().name().map(str::to_string), json));
			self.cv.notify_all();
		}

		fn wait_for(
			&self,
			timeout: Duration,
			pred: impl Fn(&Value) -> bool,
		) -> Option<(Option<String>, String)> {
			let deadline = Instant::now() + timeout;
			let mut guard = self.events.lock().unwrap();
			loop {
				if let Some(found) = guard.iter().find(|(_, raw)| {
					serde_json::from_str::<Value>(raw).is_ok_and(|value| pred(&value))
				}) {
					return Some(found.clone());
				}
				let now = Instant::now();
				if now >= deadline {
					return None;
				}
				let (next, _) = self.cv.wait_timeout(guard, deadline - now).unwrap();
				guard = next;
			}
		}

		fn raw_json(&self) -> Vec<String> {
			self.events
				.lock()
				.unwrap()
				.iter()
				.map(|(_, raw)| raw.clone())
				.collect()
		}
	}

	/// 闭包式回调 sink（测试用）。
	struct ProbeSink<F> {
		on_event: F,
	}

	impl<F> CoreEventSink for ProbeSink<F>
	where
		F: Fn(String) + Send + Sync + 'static,
	{
		fn emit(&self, event_json: String) {
			(self.on_event)(event_json);
		}
	}

	fn recorder_sink(recorder: &Arc<Recorder>) -> Arc<dyn CoreEventSink> {
		let recorder = Arc::clone(recorder);
		Arc::new(ProbeSink {
			on_event: move |json| recorder.push(json),
		})
	}

	fn open(capacity: usize) -> (EventSink, EventQueue, Arc<PeerRegistry>) {
		let (sink, queue) = EventSink::open("inst-1", EventSeq::new(), capacity);
		(sink, queue, Arc::new(PeerRegistry::new()))
	}

	fn predicate_type(expected: &'static str) -> impl Fn(&Value) -> bool {
		move |value| value.get("type").and_then(Value::as_str) == Some(expected)
	}

	/// §4.5.2：所有回调都发生在唯一的 `cb-event-pump` 线程上（不是生产者线程）。
	#[test]
	fn callbacks_run_on_dedicated_event_pump_thread() {
		let recorder = Recorder::new();
		let (sink, queue, registry) = open(8);
		let pump = EventPump::spawn(queue, recorder_sink(&recorder), Arc::clone(&registry));

		sink.emit(CoreEvent::CorePhase {
			phase: crate::api::events::CorePhase::Running,
			step: Some("ready".to_string()),
		});

		let (thread, raw) = recorder
			.wait_for(Duration::from_secs(2), predicate_type("CORE_PHASE"))
			.expect("event must be delivered");
		assert_eq!(
			thread.as_deref(),
			Some("cb-event-pump"),
			"回调必须在 cb-event-pump 线程, got {thread:?}"
		);
		let value: Value = serde_json::from_str(&raw).expect("event JSON");
		assert_eq!(value["instance_id"], "inst-1");
		assert_eq!(value["seq"], 1);
		assert_eq!(value["payload"]["step"], "ready");

		sink.close();
		assert!(pump.join(Duration::from_secs(2)), "事件泵必须可 join");
	}

	/// §4.4.2 / §4.5.2：回调读 `PeerRegistry` 快照不得死锁，且**回调前快照已更新**。
	///
	/// 这是 `deliver` 的投递顺序不变量（本文件：先 `apply_json` 再
	/// `on_event`），不是测试巧合：外壳在回调里读快照必须看到与本条事件一致的状态。
	#[test]
	fn callback_can_read_registry_snapshot_without_deadlock() {
		let recorder = Recorder::new();
		let recorder_for_callback = Arc::clone(&recorder);
		let (sink, queue, registry) = open(8);
		let sink_registry = Arc::clone(&registry);

		let sink_impl = Arc::new(ProbeSink {
			on_event: move |json: String| {
				// 回调里做无锁读：若事件泵在回调期间持写锁 → 死锁；
				// 若事件泵忘记在回调前更新快照 → 这里读到 online=0（落后一拍）。
				let snapshot = sink_registry.snapshot();
				let online = snapshot.peers.iter().filter(|peer| peer.online).count();
				let value = serde_json::json!({ "online": online, "raw": json });
				recorder_for_callback.push(value.to_string());
			},
		});
		let pump = EventPump::spawn(queue, sink_impl, Arc::clone(&registry));

		sink.emit(CoreEvent::PeerOnline {
			device_id: "peer-a".to_string(),
			name: None,
			addr: None,
		});

		let delivered = recorder
			.wait_for(Duration::from_secs(2), |value| {
				value.get("online").and_then(Value::as_u64) == Some(1)
			})
			.expect("回调必须能读到已更新的快照（online=1）");
		let probe: Value = serde_json::from_str(&delivered.1).expect("probe JSON");
		let raw: Value = serde_json::from_str(probe["raw"].as_str().unwrap()).expect("event JSON");
		assert_eq!(raw["type"], "PEER_ONLINE");
		assert_eq!(registry.snapshot().peers.len(), 1, "事件泵必须已写入投影");

		sink.close();
		assert!(pump.join(Duration::from_secs(2)));
	}

	/// 关闭后：排空已入队事件 → 发 `CORE_PHASE{Stopped}` → 永久静默。
	#[test]
	fn shutdown_drains_queue_then_emits_stopped() {
		let recorder = Recorder::new();
		let (sink, queue, registry) = open(8);
		let pump = EventPump::spawn(queue, recorder_sink(&recorder), Arc::clone(&registry));
		sink.emit(CoreEvent::PeerOnline {
			device_id: "peer-a".to_string(),
			name: None,
			addr: None,
		});
		sink.emit(CoreEvent::PeerOffline {
			device_id: "peer-a".to_string(),
			reason: "Normal".to_string(),
		});
		sink.close();
		assert!(pump.join(Duration::from_secs(2)), "关闭后事件泵必须退出");

		let raw = recorder.raw_json();
		let types: Vec<String> = raw
			.iter()
			.map(|raw| {
				serde_json::from_str::<Value>(raw).expect("event JSON")["type"]
					.as_str()
					.expect("type")
					.to_string()
			})
			.collect();
		assert_eq!(types.len(), 3, "两条业务事件 + 一条 Stopped: {types:?}");
		assert_eq!(types[0], "PEER_ONLINE");
		assert_eq!(types[1], "PEER_OFFLINE");
		assert_eq!(types[2], "CORE_PHASE", "最后一条必须是 Stopped");
		let stopped: Value = serde_json::from_str(&raw[2]).expect("stopped JSON");
		assert_eq!(stopped["payload"]["phase"], "STOPPED");
		assert!(pump.join(Duration::from_secs(1)), "重复 join 幂等");
	}

	/// §4.4.5：关键队列满丢弃后，事件泵必须合成 `CORE_ERROR{EVENT_BACKPRESSURE}`。
	#[test]
	fn critical_drop_is_reported_as_core_error() {
		let recorder = Recorder::new();
		let recorder_for_callback = Arc::clone(&recorder);
		// 第一条回调阻塞，制造“事件泵来不及消费”的窗口。
		let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
		let gate = Arc::new(Mutex::new(gate_rx));
		let gate_for_callback = Arc::clone(&gate);
		let blocked_once = Arc::new(std::sync::atomic::AtomicBool::new(false));

		let sink_impl = Arc::new(ProbeSink {
			on_event: move |json: String| {
				if !blocked_once.swap(true, std::sync::atomic::Ordering::AcqRel) {
					let receiver = gate_for_callback.lock().unwrap();
					let _ = receiver.recv_timeout(Duration::from_secs(2));
				}
				recorder_for_callback.push(json);
			},
		});
		let (sink, queue, registry) = open(1);
		let pump = EventPump::spawn(queue, sink_impl, Arc::clone(&registry));

		// ev1 被事件泵取走并在回调里阻塞；ev2 占满容量 1；ev3 短暂等待后丢弃。
		sink.emit(CoreEvent::CorePhase {
			phase: crate::api::events::CorePhase::Initializing,
			step: None,
		});
		std::thread::sleep(Duration::from_millis(50));
		sink.emit(CoreEvent::CorePhase {
			phase: crate::api::events::CorePhase::Running,
			step: None,
		});
		sink.emit(CoreEvent::PeerOnline {
			device_id: "dropped".to_string(),
			name: None,
			addr: None,
		});
		// 至少一次丢弃（调度可能让事件泵比预期更晚取走 ev1，故只断言 >= 1）。
		assert!(
			sink.dropped_critical() >= 1,
			"关键事件必须计入 dropped_critical"
		);

		// 放行事件泵（只发信号，不去抢 gate 锁，避免测试自己死锁）。
		assert!(gate_tx.send(()).is_ok());
		let delivered = recorder
			.wait_for(Duration::from_secs(2), predicate_type("CORE_ERROR"))
			.expect("critical drop must surface as CORE_ERROR");
		let value: Value = serde_json::from_str(&delivered.1).expect("core error JSON");
		assert_eq!(value["payload"]["code"], "EVENT_BACKPRESSURE");
		assert_eq!(value["payload"]["scope"], "PLANE");
		assert_eq!(value["payload"]["retryable"], true);

		sink.close();
		assert!(pump.join(Duration::from_secs(2)));
	}

	/// 容量常量与 §4.4.6 一致（4096）。
	#[test]
	fn event_queue_capacity_matches_budget() {
		assert_eq!(EVENT_QUEUE_CAPACITY, 4096);
	}
}
