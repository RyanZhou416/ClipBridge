// cb_core/src/api/sink.rs
//
// 事件 sink（§4.4.5 背压三层之“事件” + §4.4.6 并发预算 + §4.5.6 信封）。
//
// 资源所有权：本模块只拥有**事件队列**（有界 4096）、序号源与丢弃计数；
// 唯一的回调线程是 `planes/event/` 的 `cb-event-pump`（见 [`crate::planes::event`]）。
//
// 双通道（§4.4.5）：
// - 关键通道：`sync_channel(4096)` + `try_send`。满时允许**短暂等待**（默认 50ms，
//   每 1ms 重试）；仍满则计 `dropped_critical` 并置位，由事件泵合成一条
//   `CORE_ERROR{code: EVENT_BACKPRESSURE, scope: PLANE}` 上报，绝不静默驱逐。
// - 进度通道：按 `transfer_id` 合并（`HashMap<transfer_id, 最新一条>`），
//   同一传输只保留最新状态；被替换的条数计入 `dropped_progress`。
//
// `CoreEventSink` 是公开的事件回调面：它只接收 JSON 字符串（FFI 原样把它交给外壳）。
// [`EventSinkProxy`] 因此是所有内部生产者的入口：把 `{"type": "...", "payload"/扁平
// 字段}` 补成 §4.5.6 信封（`instance_id` / `seq` / `ts_ms` + payload 归一），再由本
// sink 的有界队列交给 `cb-event-pump` 线程。**所有**回调因此都发生在事件泵线程上，
// 线格式对壳统一为信封形状；`type`/`payload` 内容不变。

mod producer;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{
	sync_channel, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::api::events::{CoreEvent, EventChannel, EventEnvelope};
use crate::api::CoreEventSink;
use crate::util::now_ms;

/// 事件队列容量（§4.4.6：事件队列 4096）。
pub const EVENT_QUEUE_CAPACITY: usize = 4096;

/// 事件泵关闭的有界等待上限（§4.4.9 阶段 6 的 deadline 量级）。
pub const EVENT_PUMP_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// 事件泵空闲轮询间隔：决定进度合并通道的最大刷新延迟（进度采样 200ms，50ms 足够）。
pub(crate) const EVENT_PUMP_POLL: Duration = Duration::from_millis(50);

/// 关键通道满时的“短暂等待”上限（§4.4.5）。
const EVENT_CRITICAL_WAIT: Duration = Duration::from_millis(50);

/// 关键通道等待期间的重试步长。
const EVENT_CRITICAL_RETRY_STEP: Duration = Duration::from_millis(1);

/// 实例内单调递增的事件序号源。
///
/// **可注入**：[`EventSeq::from_counter`] 接受外部计数器（测试用来断言共享水位）。
/// 生产路径由 `Core::try_init` 创建一份，事件泵、`status().event_seq` 与事件信封里的
/// `seq` 都读同一个 `current_seq`。
#[derive(Clone, Debug, Default)]
pub struct EventSeq(Arc<AtomicU64>);

impl EventSeq {
	/// 从 0 开始的新序号源（每个 Core 实例一个）。
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// 注入外部计数器（与其它 owner 共享同一序号空间）。
	#[must_use]
	pub fn from_counter(counter: Arc<AtomicU64>) -> Self {
		Self(counter)
	}

	/// 需要与其它 owner 共享时取出底层计数器（不会重新分配）。
	#[must_use]
	pub fn shared_counter(&self) -> Arc<AtomicU64> {
		Arc::clone(&self.0)
	}

	/// 取下一个序号：首个值是 1，实例内严格单调递增。
	pub fn next(&self) -> u64 {
		self.0.fetch_add(1, Ordering::AcqRel).saturating_add(1)
	}

	/// 已分配到的最大序号（= 事件水位，供 `next_seq` 类查询使用）。
	#[must_use]
	pub fn current(&self) -> u64 {
		self.0.load(Ordering::Acquire)
	}
}

/// 事件 sink 的共享状态（生产者与事件泵都能读；写路径只有原子操作）。
struct SinkState {
	instance_id: String,
	seq: EventSeq,
	closed: AtomicBool,
	dropped_critical: AtomicU64,
	dropped_progress: AtomicU64,
	legacy_parse_failures: AtomicU64,
	/// 关键事件被丢弃过：事件泵据此合成一条 `CORE_ERROR`（只发一次/每次置位）。
	critical_drop_pending: AtomicBool,
}

/// 生产者端：Core 内部任何组件都用它发事件（**绝不直接回调壳**）。
#[derive(Clone)]
pub struct EventSink {
	state: Arc<SinkState>,
	tx: Arc<Mutex<Option<SyncSender<String>>>>,
	progress: Arc<Mutex<HashMap<String, String>>>,
}

/// 消费者端：只由 `cb-event-pump` 线程持有。
pub struct EventQueue {
	state: Arc<SinkState>,
	progress: Arc<Mutex<HashMap<String, String>>>,
	/// 与生产者共享的入队互斥：事件泵在**空闲时**合成事件也必须在同一临界区内
	/// 分配 `seq`，否则新序号会插到仍在排队的旧事件前面（见 [`Self::read_or_synth`]）。
	tx: Arc<Mutex<Option<SyncSender<String>>>>,
	rx: Receiver<String>,
}

/// 事件泵在关键队列空闲时的读取结果（[`EventQueue::read_or_synth`] 的返回）。
pub enum QueueRead {
	/// 队列里还有一条已入队事件（本轮不合成，先把它投递出去）。
	Event(String),
	/// 队列确认为空：已在生产者互斥区内分配 `seq` 并序列化本条合成事件。
	Synth(String),
	/// 生产者已关闭且队列已排空（交给关闭路径处理）。
	Disconnected,
	/// 入队互斥区正被生产者持有：本轮不合成（**绝不阻塞消费者**，下轮再试）。
	Busy,
}

impl EventQueue {
	/// 当前实例 ID（事件泵合成 `CORE_ERROR`/`CORE_PHASE` 时使用）。
	#[must_use]
	pub fn instance_id(&self) -> &str {
		&self.state.instance_id
	}

	/// 已分配的最大序号（事件水位）。
	#[must_use]
	pub fn current_seq(&self) -> u64 {
		self.state.seq.current()
	}

	/// 关键通道丢弃计数（事件泵据此合成 `CORE_ERROR`）。
	#[must_use]
	pub fn dropped_critical(&self) -> u64 {
		self.state.dropped_critical.load(Ordering::Acquire)
	}

	/// 取走“发生过关键丢弃”的置位（由事件泵消费）。
	pub fn take_critical_drop_pending(&self) -> bool {
		self.state
			.critical_drop_pending
			.swap(false, Ordering::AcqRel)
	}

	/// 关键队列**空闲时**的合成入口（`cb-event-pump` 专用）。
	///
	/// 不变量（§4.4.5 / §4.5.6）：`seq` 的分配与“确认队列为空”在**同一把生产者
	/// 入队互斥区**内完成，因此合成事件的新序号一定大于所有已入队事件、小于所有
	/// 后续事件 —— 回调侧看到的 `seq` 序列保持严格递增，外壳据此检测缺口时不会
	/// 因背压事件而看到“先跳高再回落”。
	///
	/// 返回 [`QueueRead::Event`] 表示在超时与本临界区之间又有事件入队：调用方应
	/// 先投递它，本轮放弃合成（丢弃上报在下次空闲时进行，绝不会丢）。
	///
	/// 用 `try_lock` 而不是阻塞加锁：生产者在“队列满”的等待循环里会持有该互斥
	/// 区最多 `EVENT_CRITICAL_WAIT`，消费者**绝不能**因此停摆（否则队列更空不出
	/// 来，形成丢弃雪崩）。拿不到锁就返回 [`QueueRead::Busy`]，下轮再试。
	pub fn read_or_synth(&self, build: impl FnOnce() -> CoreEvent) -> QueueRead {
		let _guard = match self.tx.try_lock() {
			Ok(guard) => guard,
			Err(std::sync::TryLockError::WouldBlock) => return QueueRead::Busy,
			Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
		};
		match self.rx.try_recv() {
			Ok(json) => QueueRead::Event(json),
			Err(TryRecvError::Empty) => {
				let envelope = EventEnvelope::new(
					self.state.instance_id.clone(),
					self.state.seq.next(),
					now_ms(),
					build(),
				);
				QueueRead::Synth(envelope.to_json_string())
			}
			Err(TryRecvError::Disconnected) => QueueRead::Disconnected,
		}
	}

	/// 收一条关键事件（`Err(Disconnected)` = 生产者已关闭且队列已排空）。
	pub fn recv_timeout(&self, timeout: Duration) -> Result<String, RecvTimeoutError> {
		self.rx.recv_timeout(timeout)
	}

	/// 非阻塞收一条关键事件。
	pub fn try_recv(&self) -> Result<String, TryRecvError> {
		self.rx.try_recv()
	}

	/// 取走当前所有“每个 transfer_id 的最新进度”（锁内只做移动，回调在锁外）。
	pub fn drain_progress(&self) -> Vec<String> {
		let mut guard = lock(&self.progress);
		guard.drain().map(|(_, value)| value).collect()
	}

	/// 用同一序号源合成一条事件 JSON（事件泵内部用于 `CORE_ERROR`/`CORE_PHASE`）。
	#[must_use]
	pub fn next_event_json(&self, event: CoreEvent) -> String {
		EventEnvelope::new(
			self.state.instance_id.clone(),
			self.state.seq.next(),
			now_ms(),
			event,
		)
		.to_json_string()
	}
}

/// `CoreEventSink` 入口的适配器：把生产者交来的事件 JSON 补成 §4.5.6 信封后入队
/// （见模块头注释）。
pub struct EventSinkProxy {
	sink: EventSink,
}

impl EventSinkProxy {
	/// 用事件 sink 构造代理。
	#[must_use]
	pub fn new(sink: EventSink) -> Self {
		Self { sink }
	}

	/// 取回底层 sink（测试/诊断用）。
	#[must_use]
	pub fn sink(&self) -> &EventSink {
		&self.sink
	}
}

impl CoreEventSink for EventSinkProxy {
	fn emit(&self, event_json: String) {
		self.sink.emit_legacy_json(&event_json);
	}
}

/// 把生产者交来的事件 JSON 补成 §4.5.6 信封；返回 `None` 表示不是可识别的对象。
fn build_legacy_envelope(state: &SinkState, event_json: &str) -> Option<String> {
	let value: serde_json::Value = serde_json::from_str(event_json).ok()?;
	let object = value.as_object()?;
	let ty = object.get("type")?.as_str()?.to_string();
	let ts_ms = object
		.get("ts_ms")
		.and_then(serde_json::Value::as_i64)
		.unwrap_or_else(now_ms);
	let payload = if let Some(payload) = object.get("payload") {
		payload.clone()
	} else {
		// 扁平写法（如 `{"type":"ITEM_DELETED","item_id":"..."}`）
		// 把载荷字段收进 payload，线格式与 §4.5.6 一致。
		let mut flat = object.clone();
		flat.remove("type");
		flat.remove("ts_ms");
		flat.remove("instance_id");
		flat.remove("seq");
		serde_json::Value::Object(flat)
	};
	let envelope = serde_json::json!({
		"instance_id": state.instance_id.as_str(),
		"seq": state.seq.next(),
		"ts_ms": ts_ms,
		"type": ty,
		"payload": payload,
	});
	Some(envelope.to_string())
}

/// 锁中毒不影响事件发送：取回内部值继续用（与 logs sink 的约定一致）。
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
	mutex
		.lock()
		.unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
	use super::{EventSeq, EventSink};
	use crate::api::events::{CoreEvent, CorePhase};
	use serde_json::Value;
	use std::sync::atomic::{AtomicU64, Ordering};
	use std::sync::Arc;
	use std::time::{Duration, Instant};

	/// 从队列读一条事件并解析成 JSON（测试不启动事件泵，直接读消费者端）。
	fn next_json(queue: &super::EventQueue) -> Value {
		let raw = queue
			.recv_timeout(Duration::from_secs(1))
			.expect("event must be queued");
		serde_json::from_str(&raw).expect("queued event must be JSON")
	}

	fn phase_running() -> CoreEvent {
		CoreEvent::CorePhase {
			phase: CorePhase::Running,
			step: None,
		}
	}

	/// §4.5.6：`instance_id`/`seq`/`ts_ms` 由 sink 统一附加，`seq` 单调递增。
	#[test]
	fn sink_stamps_envelope_and_increments_seq() {
		let (sink, queue) = EventSink::open("inst-1", EventSeq::new(), 8);
		sink.emit(phase_running());
		sink.emit(phase_running());

		let first = next_json(&queue);
		let second = next_json(&queue);
		assert_eq!(first["instance_id"], "inst-1");
		assert_eq!(first["seq"], 1);
		assert_eq!(second["seq"], 2);
		assert_eq!(second["type"], "CORE_PHASE");
		assert!(second["ts_ms"].as_i64().unwrap_or_default() > 0);
		assert_eq!(sink.current_seq(), 2);
	}

	/// `seq` 来源可注入：与外部共享同一个计数器（FFI 复用同一序号源的路径）。
	#[test]
	fn seq_source_is_injectable() {
		let counter = Arc::new(AtomicU64::new(100));
		let seq = EventSeq::from_counter(Arc::clone(&counter));
		let (sink, queue) = EventSink::open("inst-1", seq, 8);
		sink.emit(phase_running());
		assert_eq!(next_json(&queue)["seq"], 101);
		// 外部 owner（例如 Core 的权威序号源）继续推进同一个计数器。
		counter.fetch_add(1, Ordering::AcqRel);
		sink.emit(phase_running());
		assert_eq!(next_json(&queue)["seq"], 103);
	}

	/// 旧 JSON（嵌套 payload / 扁平字段）都补成同一个信封形状。
	#[test]
	fn legacy_json_is_wrapped_into_envelope() {
		let (sink, queue) = EventSink::open("inst-9", EventSeq::new(), 8);
		sink.emit_legacy_json(r#"{"type":"PEER_ONLINE","ts_ms":7,"payload":{"device_id":"p"}}"#);
		let nested = next_json(&queue);
		assert_eq!(nested["type"], "PEER_ONLINE");
		assert_eq!(nested["ts_ms"], 7);
		assert_eq!(nested["payload"]["device_id"], "p");

		sink.emit_legacy_json(r#"{"type":"ITEM_DELETED","item_id":"i-1"}"#);
		let flat = next_json(&queue);
		assert_eq!(flat["type"], "ITEM_DELETED");
		assert_eq!(flat["payload"]["item_id"], "i-1");
		assert!(flat.get("item_id").is_none(), "扁平字段必须收进 payload");
		assert_eq!(sink.legacy_parse_failures(), 0);
	}

	/// 非 JSON 的事件按原样透传（不丢事件），并计入解析失败。
	#[test]
	fn unparsable_legacy_json_is_passed_through() {
		let (sink, queue) = EventSink::open("inst-1", EventSeq::new(), 8);
		sink.emit_legacy_json("not-json");
		let raw = queue
			.recv_timeout(Duration::from_secs(1))
			.expect("passthrough must be queued");
		assert_eq!(raw, "not-json");
		assert_eq!(sink.legacy_parse_failures(), 1);
	}

	/// §4.4.5：进度按 `transfer_id` 合并，只保留最新一条。
	#[test]
	fn progress_merges_by_transfer_id() {
		let (sink, queue) = EventSink::open("inst-1", EventSeq::new(), 8);
		for (done, total) in [(10, 100), (40, 100)] {
			sink.emit(CoreEvent::TransferProgress {
				transfer_id: "tr-1".to_string(),
				bytes_done: done,
				bytes_total: total,
			});
		}
		sink.emit(CoreEvent::TransferProgress {
			transfer_id: "tr-2".to_string(),
			bytes_done: 5,
			bytes_total: 9,
		});

		let merged = queue.drain_progress();
		assert_eq!(merged.len(), 2, "两个 transfer_id → 两条（tr-1 已合并）");
		assert_eq!(sink.dropped_progress(), 1);
		let values: Vec<Value> = merged
			.iter()
			.map(|raw| serde_json::from_str(raw).expect("progress JSON"))
			.collect();
		let tr1 = values
			.iter()
			.find(|value| value["payload"]["transfer_id"] == "tr-1")
			.expect("tr-1 progress");
		assert_eq!(tr1["payload"]["bytes_done"], 40, "合并后保留最新进度");
		assert_eq!(queue.drain_progress().len(), 0, "取走后置空");
	}

	/// §4.4.5：关键通道有界；满时短暂等待后计 `dropped_critical`（不阻塞很久、不静默）。
	#[test]
	fn critical_queue_is_bounded_and_counts_drops() {
		// capacity=1 且没有消费者：第一条进队列，第二条等 50ms 后丢弃。
		let (sink, _queue) = EventSink::open("inst-1", EventSeq::new(), 1);
		sink.emit(phase_running());

		let started = Instant::now();
		sink.emit(phase_running());
		let elapsed = started.elapsed();

		assert_eq!(sink.dropped_critical(), 1);
		assert!(
			sink.critical_drop_pending(),
			"关键丢弃必须置位，供事件泵合成 CORE_ERROR"
		);
		assert!(
			elapsed < Duration::from_millis(500),
			"满队列的短暂等待必须有界，实际 {elapsed:?}"
		);
	}

	/// 关闭后不再入队，只计丢弃（且不阻塞）。
	#[test]
	fn closed_sink_drops_without_queueing() {
		let (sink, queue) = EventSink::open("inst-1", EventSeq::new(), 8);
		sink.close();
		assert!(sink.is_closed());
		sink.emit(phase_running());
		sink.emit_legacy_json(r#"{"type":"PEER_ONLINE","payload":{}}"#);
		assert_eq!(sink.dropped_critical(), 2);
		assert!(
			queue.recv_timeout(Duration::from_millis(50)).is_err(),
			"关闭后不得再有可读事件"
		);
	}
}
