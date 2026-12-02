//! §4.4.5 / §4.5.6：事件背压的集成回归。
//!
//! 三条契约：
//! 1. **关键通道有界**（`EVENT_QUEUE_CAPACITY`）：泵被慢回调按住时，队列灌满后
//!    新事件计入 `dropped_critical`，**绝不静默丢弃**；
//! 2. 丢弃后事件泵**必须合成** `CORE_ERROR{code=EVENT_BACKPRESSURE, scope=PLANE}`；
//! 3. **进度通道按 `transfer_id` 合并**（只投递最新一条，替换次数计入 `dropped_progress`）。
//!
//! 用「门闸 sink」把泵按在第一次回调上，从而确定性地灌满队列（不靠 sleep 赌博）。

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use cb_core::api::events::CoreEvent;
use cb_core::api::sink::EVENT_QUEUE_CAPACITY;
use cb_core::api::{AppConfig, Core, CoreConfig, CoreEventSink};

/// 可开关的收集型 sink：`blocking()` 时第一条回调就把事件泵按住。
struct GateSink {
	open: Mutex<bool>,
	cv: Condvar,
	events: Mutex<Vec<Value>>,
	entered: AtomicUsize,
}

impl GateSink {
	fn new(open: bool) -> Self {
		Self {
			open: Mutex::new(open),
			cv: Condvar::new(),
			events: Mutex::new(Vec::new()),
			entered: AtomicUsize::new(0),
		}
	}

	fn blocking() -> Self {
		Self::new(false)
	}

	fn release(&self) {
		*self.open.lock().unwrap() = true;
		self.cv.notify_all();
	}

	fn events(&self) -> Vec<Value> {
		self.events.lock().unwrap().clone()
	}

	fn entered(&self) -> usize {
		self.entered.load(Ordering::Acquire)
	}
}

impl CoreEventSink for GateSink {
	fn emit(&self, event_json: String) {
		self.entered.fetch_add(1, Ordering::AcqRel);
		{
			let mut open = self.open.lock().unwrap();
			while !*open {
				open = self.cv.wait(open).unwrap();
			}
		}
		if let Ok(value) = serde_json::from_str::<Value>(&event_json) {
			self.events.lock().unwrap().push(value);
		}
	}
}

fn core_in(dir: &Path, sink: Arc<GateSink>) -> Core {
	let cfg = CoreConfig {
		device_id: "dev-backpressure".to_string(),
		device_name: "probe".to_string(),
		account_uid: "acct-probe".to_string(),
		account_password: "probe-password".to_string(),
		data_dir: dir.join("data").to_string_lossy().into_owned(),
		cache_dir: dir.join("cache").to_string_lossy().into_owned(),
		app_config: AppConfig::default(),
		disable_network: true,
	};
	Core::try_init(cfg, sink).expect("Core must initialize")
}

fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
	let deadline = Instant::now() + timeout;
	while Instant::now() < deadline {
		if predicate() {
			return true;
		}
		std::thread::sleep(Duration::from_millis(5));
	}
	predicate()
}

/// 关键事件的「已投递」计数（只数本用例打的 `probe-N` 标记）。
fn delivered_probe_events(events: &[Value]) -> usize {
	events
		.iter()
		.filter(|event| {
			event["payload"]["device_id"]
				.as_str()
				.is_some_and(|id| id.starts_with("probe-"))
		})
		.count()
}

/// §4.4.5：队列有界，满了计入 `dropped_critical`，并合成 `CORE_ERROR(BACKPRESSURE)`。
#[test]
fn critical_queue_is_bounded_and_drops_are_reported_not_silent() {
	assert_eq!(EVENT_QUEUE_CAPACITY, 4096, "§4.4.5 的关键事件队列容量");

	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(GateSink::blocking());
	let core = core_in(dir.path(), sink.clone());

	// 让泵先拿到第一条事件并卡在回调里：此后队列只进不出。
	assert!(
		wait_until(Duration::from_secs(10), || sink.entered() >= 1),
		"事件泵必须在 init 后开始回调（10s 超时）"
	);

	let mut sent = 0_usize;
	while core.probe_event_sink().dropped_critical() == 0 && sent < EVENT_QUEUE_CAPACITY * 2 + 16 {
		core.emit_event(CoreEvent::PeerOffline {
			device_id: format!("probe-{sent}"),
			reason: "backpressure-probe".to_string(),
		});
		sent += 1;
	}
	let dropped = core.probe_event_sink().dropped_critical();
	assert!(
		dropped >= 1,
		"灌入 {sent} 条关键事件后必须有丢弃计数（队列容量 {EVENT_QUEUE_CAPACITY}）"
	);
	// 丢弃发生时 sink 会置位 critical_drop_pending，事件泵消费它并合成 CORE_ERROR
	//（下面在放行后断言那条 CORE_ERROR 确实到达）。

	// 放行：泵排空全部已入队事件 + 合成 CORE_ERROR。
	sink.release();
	assert!(
		wait_until(Duration::from_secs(30), || {
			let events = sink.events();
			let received = delivered_probe_events(&events);
			let synthesized = events.iter().any(|event| {
				event["type"] == "CORE_ERROR" && event["payload"]["code"] == "EVENT_BACKPRESSURE"
			});
			received as u64 + dropped >= sent as u64 && synthesized
		}),
		"事件泵必须在 30s 内排空队列并合成 CORE_ERROR（received+dropped 应达到 {sent}）"
	);

	let events = sink.events();
	let received = delivered_probe_events(&events);
	assert_eq!(
		received as u64 + dropped,
		sent as u64,
		"关键事件只能「已投递」或「计入 dropped_critical」，不得静默丢失（sent={sent}, received={received}, dropped={dropped}）"
	);

	let backpressure = events
		.iter()
		.find(|event| {
			event["type"] == "CORE_ERROR" && event["payload"]["code"] == "EVENT_BACKPRESSURE"
		})
		.expect("关键事件被丢弃后，事件泵必须合成 CORE_ERROR{EVENT_BACKPRESSURE}");
	assert_eq!(backpressure["payload"]["scope"], "PLANE");
	assert_eq!(backpressure["payload"]["retryable"].as_bool(), Some(true));
	assert_eq!(
		backpressure["payload"]["affects_session"].as_bool(),
		Some(false)
	);

	let seqs: Vec<u64> = events.iter().filter_map(|e| e["seq"].as_u64()).collect();
	assert!(
		seqs.windows(2).all(|pair| pair[0] < pair[1]),
		"信封 seq 必须严格递增（外壳据此检测缺口）: {seqs:?}"
	);
}

/// §4.4.5：进度通道按 `transfer_id` 合并——同一 id 只投递最新一条。
#[test]
fn progress_is_merged_per_transfer_id() {
	const EMITS: u64 = 5_000;

	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(GateSink::blocking());
	let core = core_in(dir.path(), sink.clone());
	assert!(
		wait_until(Duration::from_secs(10), || sink.entered() >= 1),
		"事件泵必须开始回调"
	);

	// 泵被按住期间连发进度：进合并表，不会占关键通道。
	for done in 0..EMITS {
		core.emit_event(CoreEvent::TransferProgress {
			transfer_id: "tr-merge".to_string(),
			bytes_done: done + 1,
			bytes_total: EMITS,
		});
	}
	let dropped_progress = core.probe_event_sink().dropped_progress();
	assert!(
		dropped_progress >= EMITS - 2,
		"同一 transfer_id 的进度必须合并（替换 {dropped_progress} 条，期望约 {} 条）",
		EMITS - 1
	);

	sink.release();
	assert!(
		wait_until(Duration::from_secs(10), || sink
			.events()
			.iter()
			.any(|event| event["type"] == "TRANSFER_PROGRESS")),
		"合并后的进度必须至少投递一条"
	);
	// 再等一小会，确认后续 drain 不会把中间态补投出来。
	std::thread::sleep(Duration::from_millis(100));

	let events = sink.events();
	let progress: Vec<&Value> = events
		.iter()
		.filter(|event| event["type"] == "TRANSFER_PROGRESS")
		.collect();
	assert_eq!(
		progress.len(),
		1,
		"同一 transfer_id 只应投递最新一条进度（实际 {} 条）",
		progress.len()
	);
	assert_eq!(progress[0]["payload"]["transfer_id"], "tr-merge");
	assert_eq!(progress[0]["payload"]["bytes_done"], EMITS);
	assert_eq!(progress[0]["payload"]["bytes_total"], EMITS);

	let probe_critical = core.probe_event_sink().dropped_critical();
	assert_eq!(
		probe_critical, 0,
		"进度合并不占用关键通道，不应产生关键事件丢弃"
	);
}
