// cb_core/src/api/sink.rs 的生产者端：`EventSink` 的 `impl` 块。
//
// 从 `api/sink.rs` 原样搬来（纯移动，零行为变更）：入队/丢弃/关闭/信封由同一批
// 方法实现；`EventSink` 的字段仍是 `api::sink` 的私有项，子模块可直接访问。
//
// 为什么不把 `EventQueue`（消费者端）一起搬：事件泵在 `planes/event::pump` 里
// 只用 `EventQueue` 的固有方法，path 不受 impl 位置影响；本文件只承担生产者端，
// 让 `api/sink.rs` 保持在 §4.3.4 的 600 行预算内。

use super::*;
impl EventSink {
	/// 创建有界事件队列，返回（生产者，消费者）。
	///
	/// 消费者必须交给 [`crate::planes::event::pump::EventPump`]；本模块不启动线程。
	#[must_use]
	pub fn open(
		instance_id: impl Into<String>,
		seq: EventSeq,
		capacity: usize,
	) -> (Self, EventQueue) {
		let state = Arc::new(SinkState {
			instance_id: instance_id.into(),
			seq,
			closed: AtomicBool::new(false),
			dropped_critical: AtomicU64::new(0),
			dropped_progress: AtomicU64::new(0),
			legacy_parse_failures: AtomicU64::new(0),
			critical_drop_pending: AtomicBool::new(false),
		});
		let (tx, rx) = sync_channel(capacity.max(1));
		let progress = Arc::new(Mutex::new(HashMap::new()));
		let tx = Arc::new(Mutex::new(Some(tx)));
		(
			Self {
				state: Arc::clone(&state),
				tx: Arc::clone(&tx),
				progress: Arc::clone(&progress),
			},
			EventQueue {
				state,
				progress,
				tx,
				rx,
			},
		)
	}

	/// 当前 `cb_init` 的实例 ID（§4.5.6：变化即代表 Core 重建）。
	#[must_use]
	pub fn instance_id(&self) -> &str {
		&self.state.instance_id
	}

	/// 已分配的最大序号（事件水位）。
	#[must_use]
	pub fn current_seq(&self) -> u64 {
		self.state.seq.current()
	}

	/// 关键通道因队列满/已关闭而丢弃的事件数（§4.4.5：`dropped_critical`）。
	#[must_use]
	pub fn dropped_critical(&self) -> u64 {
		self.state.dropped_critical.load(Ordering::Relaxed)
	}

	/// 进度通道因同一 `transfer_id` 合并而替换掉的条数。
	#[must_use]
	pub fn dropped_progress(&self) -> u64 {
		self.state.dropped_progress.load(Ordering::Relaxed)
	}

	/// 事件 JSON 解析失败、按原样透传的事件数（解析失败观测指标）。
	#[must_use]
	pub fn legacy_parse_failures(&self) -> u64 {
		self.state.legacy_parse_failures.load(Ordering::Relaxed)
	}

	/// 是否已关闭（关闭后所有事件只计丢弃，不再入队）。
	#[must_use]
	pub fn is_closed(&self) -> bool {
		self.state.closed.load(Ordering::Acquire)
	}

	/// 是否发生过“关键事件被丢弃、尚未上报”的置位（诊断/测试用）。
	#[must_use]
	pub fn critical_drop_pending(&self) -> bool {
		self.state.critical_drop_pending.load(Ordering::Acquire)
	}

	/// 发一条类型化事件：按通道自动分流并由 sink 附加 `instance_id`/`seq`/`ts_ms`。
	///
	/// 关键事件的 `seq` 在入队互斥区内分配（见 [`Self::enqueue_with`]），因此
	/// **入队 FIFO 顺序 == 序号顺序**：多个生产者并发发事件时，回调侧仍能看到
	/// 严格递增的 `seq`（外壳据此检测缺口）。
	pub fn emit(&self, event: CoreEvent) {
		match event.channel() {
			EventChannel::Critical => {
				self.enqueue_with(|| self.stamp(event).to_json_string());
			}
			EventChannel::Progress => self.merge_progress(event),
		}
	}

	/// `CoreEventSink` 的 JSON 入口：把生产者交来的事件 JSON 补成 §4.5.6 信封后走
	/// 关键通道。
	///
	/// `{"type":"X","ts_ms":?,"payload":{..}}` 与扁平写法 `{"type":"X", ...}` 都接受；
	/// 解析失败时按原样透传（计入 [`Self::legacy_parse_failures`]）——不丢事件。
	pub fn emit_legacy_json(&self, event_json: &str) {
		self.enqueue_with(|| {
			if let Some(json) = build_legacy_envelope(&self.state, event_json) {
				json
			} else {
				self.state
					.legacy_parse_failures
					.fetch_add(1, Ordering::Relaxed);
				event_json.to_string()
			}
		});
	}

	/// 关闭队列：此后不再入队；已入队事件由事件泵排空后退出。
	pub fn close(&self) {
		self.state.closed.store(true, Ordering::Release);
		let sender = {
			let mut guard = lock(&self.tx);
			guard.take()
		};
		drop(sender);
	}

	fn stamp(&self, event: CoreEvent) -> EventEnvelope {
		EventEnvelope::new(
			self.state.instance_id.clone(),
			self.state.seq.next(),
			now_ms(),
			event,
		)
	}

	fn merge_progress(&self, event: CoreEvent) {
		let Some(key) = event.progress_key().map(str::to_string) else {
			// 非标准进度事件（不应发生）：按关键事件处理，绝不静默丢。
			self.enqueue_with(|| self.stamp(event).to_json_string());
			return;
		};
		let json = self.stamp(event).to_json_string();
		let mut map = lock(&self.progress);
		if map.insert(key, json).is_some() {
			self.state.dropped_progress.fetch_add(1, Ordering::Relaxed);
		}
	}

	/// 入队；队列满时短暂等待后计 `dropped_critical`（绝不静默丢弃关键事件）。
	///
	/// `build` 在**tx 互斥区内**执行：`seq` 的分配与 `try_send` 因此是一个原子
	/// 临界区，多个生产者并发时也不会出现“后分配的序号先入队”。
	fn enqueue_with(&self, build: impl FnOnce() -> String) {
		if self.state.closed.load(Ordering::Acquire) {
			self.state.dropped_critical.fetch_add(1, Ordering::Relaxed);
			return;
		}
		let guard = lock(&self.tx);
		let Some(sender) = guard.as_ref() else {
			self.state.dropped_critical.fetch_add(1, Ordering::Relaxed);
			return;
		};

		let mut pending = build();
		let deadline = Instant::now() + EVENT_CRITICAL_WAIT;
		loop {
			match sender.try_send(pending) {
				Ok(()) => return,
				Err(TrySendError::Full(returned)) => pending = returned,
				Err(TrySendError::Disconnected(_)) => {
					self.state.dropped_critical.fetch_add(1, Ordering::Relaxed);
					return;
				}
			}
			if Instant::now() >= deadline {
				self.state.dropped_critical.fetch_add(1, Ordering::Relaxed);
				self.state
					.critical_drop_pending
					.store(true, Ordering::Release);
				eprintln!(
					"[events] critical event queue full for {EVENT_CRITICAL_WAIT:?}; \
                     dropped_critical={}",
					self.dropped_critical()
				);
				return;
			}
			std::thread::sleep(EVENT_CRITICAL_RETRY_STEP);
		}
	}
}
