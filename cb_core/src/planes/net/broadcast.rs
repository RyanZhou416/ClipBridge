// cb_core/src/planes/net/broadcast.rs
//
// t34（G4b）：从 `cb_core/src/net/` 整体迁入 `planes::net`（纯移动，零行为变更）。
//
// t27（G4a）机械拆分：广播路径的非阻塞投递与元数据 / 删除广播。

use tokio::sync::mpsc;

use super::NetManager;

use crate::api::events::CoreEvent;
use crate::api::CoreEventSink;
use crate::logs::LogSink;
use crate::session::{SessionCmd, SessionHandle};
use std::sync::Arc;

/// 控制 lane 的**非阻塞**扇出投递（§4.4.5 ctrl）。
///
/// 返回 `true` 表示命令成功进入该会话的控制队列；`false` 表示被丢弃：
/// - `Full`：控制队列（容量 8）满 —— 说明该 actor 已经严重落后。这里仍然不等待：
///   扇出路径（取消广播、维护回收）对每个会话都试一次，阻塞任一慢会话会拖住整个
///   NetManager 主循环。单目标的可靠投递请用 [`SessionHandle::send_ctrl`]
///   （`send().await`，永不丢）。
/// - `Closed`：actor 已结束，消息无处可去；句柄随后由 `maintain_sessions` 回收。
pub(super) fn try_send_ctrl_to_session(
	session: &SessionHandle,
	cmd: SessionCmd,
	log_sink: &LogSink,
) -> bool {
	if session.try_send_ctrl(cmd) {
		true
	} else {
		let device_id = session.device_id();
		if session.is_closed() {
			log_sink.log_debug(
				"Network",
				&format!("Session already closed; dropping control message: device_id={device_id}"),
				Some(&format!("会话已关闭，丢弃控制消息: 设备ID={device_id}")),
			);
		} else {
			log_sink.log_warn(
				"Network",
				&format!(
						"Session control lane full; dropping control message (fan-out path): device_id={device_id}"
					),
				Some(&format!(
					"会话控制队列已满，丢弃控制消息（扇出路径）: 设备ID={device_id}"
				)),
			);
		}
		false
	}
}

/// 元数据 lane 的**非阻塞**投递（§4.4.5 meta）。
///
/// 元数据/删除广播天生可丢、可重试；队列满时**不阻塞**，而是发一条
/// `BACKPRESSURE` 事件（§4.4.5：静默丢事件是禁止的）。
pub(super) fn try_send_meta_to_session(
	session: &SessionHandle,
	cmd: SessionCmd,
	log_sink: &LogSink,
	event_sink: Option<&Arc<dyn CoreEventSink>>,
) -> bool {
	match session.try_send_meta(cmd) {
		Ok(()) => true,
		Err(mpsc::error::TrySendError::Full(_cmd)) => {
			let device_id = session.device_id();
			log_sink.log_warn(
				"Network",
				&format!(
					"Session metadata lane full; dropping broadcast message: device_id={device_id}"
				),
				Some(&format!(
					"会话元数据队列已满，丢弃广播消息: 设备ID={device_id}"
				)),
			);
			if let Some(sink) = event_sink {
				emit_backpressure(sink, &device_id, "metadata_broadcast");
			}
			false
		}
		Err(mpsc::error::TrySendError::Closed(_cmd)) => {
			let device_id = session.device_id();
			log_sink.log_debug(
				"Network",
				&format!(
					"Session already closed; dropping broadcast message: device_id={device_id}"
				),
				Some(&format!("会话已关闭，丢弃广播消息: 设备ID={device_id}")),
			);
			false
		}
	}
}

/// 发一条 `BACKPRESSURE`（§4.4.5 / §4.5.6）。
///
/// 序列化的是类型化 `CoreEvent`（不是手拼 JSON）；过渡期由 `EventSinkProxy`
/// 补齐 `instance_id/seq/ts_ms` 信封（与 `session/transfer/effects.rs` 同一做法）。
fn emit_backpressure(sink: &Arc<dyn CoreEventSink>, device_id: &str, target: &str) {
	let event = CoreEvent::Backpressure {
		target: target.to_string(),
		dropped: 1,
		reason: format!("session meta lane full: device_id={device_id}"),
	};
	match serde_json::to_string(&event) {
		Ok(json) => sink.emit(json),
		Err(error) => eprintln!("[network] failed to serialize BACKPRESSURE event: {error}"),
	}
}

/// 向所有在线会话非阻塞广播**元数据 lane** 命令，返回 `(成功入队数, 丢弃数)`。
fn broadcast_meta_to_online(
	sessions: &[SessionHandle],
	log_sink: &LogSink,
	event_sink: &Arc<dyn CoreEventSink>,
	mut make_cmd: impl FnMut() -> SessionCmd,
) -> (usize, usize) {
	let mut sent = 0;
	let mut dropped = 0;
	for session in sessions {
		if !session.is_online() {
			continue;
		}
		if try_send_meta_to_session(session, make_cmd(), log_sink, Some(event_sink)) {
			sent += 1;
		} else {
			dropped += 1;
		}
	}
	(sent, dropped)
}

impl NetManager {
	pub(super) fn broadcast_meta(&self, meta: &crate::model::ItemMeta) {
		if self.config.app_config.global_policy == crate::policy::GlobalPolicy::DenyAll {
			self.log_sink.log_warn(
				"Network",
				&format!(
					"Metadata broadcast denied by DenyAll policy: item_id={}",
					meta.item_id
				),
				Some(&format!(
					"元数据广播被 DenyAll 策略拒绝: 项目ID={}",
					meta.item_id
				)),
			);
			return;
		}

		let online_count = self.sessions.iter().filter(|s| s.is_online()).count();
		if online_count == 0 {
			self.log_sink.log_debug(
				"Network",
				&format!(
					"No online peers available for metadata broadcast: item_id={}",
					meta.item_id
				),
				Some(&format!(
					"无在线对等设备可用于元数据广播: 项目ID={}",
					meta.item_id
				)),
			);
			return;
		}

		self.log_sink.log_info(
			"Network",
			&format!(
				"Broadcasting metadata to {} online peers: item_id={}",
				online_count, meta.item_id
			),
			Some(&format!(
				"正在向 {} 个在线对等设备广播元数据: 项目ID={}",
				online_count, meta.item_id
			)),
		);

		// 多会话广播：逐个 try_send，绝不阻塞等待某个会话的队列。
		// 队列满（Full）或 actor 已结束（Closed）时丢弃该条消息并记日志。
		let _ = broadcast_meta_to_online(&self.sessions, &self.log_sink, &self.event_sink, || {
			SessionCmd::SendMeta(Box::new(meta.clone()))
		});
	}

	pub(super) fn broadcast_delete(&self, item_id: &str) {
		let online_count = self.sessions.iter().filter(|s| s.is_online()).count();
		self.log_sink.log_info(
			"Network",
			&format!("Broadcasting delete to {online_count} online peers: item_id={item_id}"),
			Some(&format!(
				"正在向 {online_count} 个在线对等设备广播删除: 项目ID={item_id}",
			)),
		);

		// 多会话广播：同 broadcast_meta，使用非阻塞 try_send。
		let _ = broadcast_meta_to_online(&self.sessions, &self.log_sink, &self.event_sink, || {
			SessionCmd::SendDelete {
				item_id: item_id.to_string(),
			}
		});
	}
}

#[cfg(test)]
mod tests {
	use std::sync::{Arc, Mutex};
	use std::time::Duration;

	use tokio::sync::mpsc;

	use super::broadcast_meta_to_online;

	use crate::api::CoreEventSink;
	use crate::logs::LogSink;
	use crate::session::{SessionCmd, SessionHandle, SessionKind};

	/// 记录事件 JSON 的测试 sink（生产路径是 `EventSinkProxy`）。
	#[derive(Default)]
	struct RecordingSink(Mutex<Vec<String>>);

	impl CoreEventSink for RecordingSink {
		fn emit(&self, event_json: String) {
			self.0.lock().unwrap().push(event_json);
		}
	}

	impl RecordingSink {
		fn backpressure_events(&self) -> Vec<String> {
			self.0
				.lock()
				.unwrap()
				.iter()
				.filter(|json| json.contains("BACKPRESSURE"))
				.cloned()
				.collect()
		}
	}

	/// 构造一个状态为 Online、但**元数据 lane 已满**的会话句柄。
	///
	/// 只把 meta 队列做成容量 1 并预填：广播走 meta lane，因此下一次投递必定 Full。
	/// ctrl lane 保持正常容量（广播/运维不该动它）。
	fn online_session_with_full_meta_lane(
		device_id: &str,
	) -> (SessionHandle, mpsc::Receiver<SessionCmd>) {
		let (meta_tx, meta_rx) = mpsc::channel(1);
		// 容量 1：先填满，之后对该会话的 meta 投递必然返回 Full。
		meta_tx
			.try_send(SessionCmd::Shutdown)
			.expect("prefill session metadata lane");

		let mut handle = SessionHandle::for_test(device_id);
		handle.state = Arc::new(Mutex::new(crate::session::SessionState::Online));
		handle.kind = SessionKind::Control;
		handle.meta_tx = meta_tx;
		(handle, meta_rx)
	}

	/// 广播路径必须是非阻塞的：某个会话的**元数据 lane** 已满时，广播应立即返回并把
	/// 该会话计为 dropped，而不是卡在队列上拖住整个 NetManager 主循环。
	///
	/// 用 multi_thread runtime + 独立 task 执行广播：如果实现退化成阻塞等待，
	/// 计时器仍能在另一个 worker 上推进，测试会以 50 ms 超时失败而不是挂死。
	#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
	async fn broadcast_does_not_block_when_session_queue_is_full() {
		let tmp = tempfile::tempdir().expect("tempdir for logs.db");
		let log_store = Arc::new(Mutex::new(
			crate::logs::LogStore::open(tmp.path()).expect("open log store"),
		));
		let log_sink = LogSink::new(log_store);
		// 预热一次日志入队（writer 线程异步落盘，不参与 50 ms 断言）。
		log_sink.log_warn("Network", "broadcast test warmup", None);

		let (session, mut meta_rx) = online_session_with_full_meta_lane("dev-queue-full");
		let sink: Arc<dyn CoreEventSink> = Arc::new(RecordingSink::default());

		let broadcast = crate::runtime::CoreTasks::new().spawn(async move {
			// 与 broadcast_meta / broadcast_delete 走同一个广播辅助函数。
			broadcast_meta_to_online(&[session], &log_sink, &sink, || SessionCmd::SendDelete {
				item_id: "item-1".to_string(),
			})
		});

		let result = tokio::time::timeout(Duration::from_millis(50), broadcast)
			.await
			.expect("broadcast must return promptly when a session queue is full")
			.expect("broadcast task must not panic");

		assert_eq!(result, (0, 1), "full session must be counted as dropped");
		// 被丢弃的广播没有进入队列：队列里仍只有预填的那条。
		assert!(matches!(meta_rx.try_recv(), Ok(SessionCmd::Shutdown)));
		assert!(
			meta_rx.try_recv().is_err(),
			"dropped message must not be queued"
		);
	}

	/// §4.4.5：元数据 lane 满时**必须**发 `BACKPRESSURE`（静默丢事件是禁止的）。
	#[tokio::test]
	async fn metadata_lane_full_emits_backpressure_event() {
		let tmp = tempfile::tempdir().expect("tempdir for logs.db");
		let log_store = Arc::new(Mutex::new(
			crate::logs::LogStore::open(tmp.path()).expect("open log store"),
		));
		let log_sink = LogSink::new(log_store);

		let (session, _meta_rx) = online_session_with_full_meta_lane("dev-backpressure");
		let sink = Arc::new(RecordingSink::default());
		let as_sink: Arc<dyn CoreEventSink> = sink.clone();

		let (sent, dropped) =
			broadcast_meta_to_online(&[session], &log_sink, &as_sink, || SessionCmd::SendDelete {
				item_id: "item-bp".to_string(),
			});

		assert_eq!((sent, dropped), (0, 1));
		let events = sink.backpressure_events();
		assert_eq!(events.len(), 1, "回压必须恰好上报一次: {events:?}");
		let parsed: serde_json::Value = serde_json::from_str(&events[0]).expect("event json");
		assert_eq!(parsed["type"], serde_json::json!("BACKPRESSURE"));
		assert!(parsed["target"]
			.as_str()
			.is_some_and(|t| t == "metadata_broadcast"));
		assert_eq!(parsed["dropped"], serde_json::json!(1));
	}
}
