// cb_core/src/api/events.rs
//
// 类型化事件模型（§4.5.6 / §4.5.3）：`CoreEvent` 是事件 `type` 的**唯一出处**，
// 业务代码只构造枚举变体，禁止再手写 `{"type": "..."}` 字符串（G10 门禁）。
//
// - 线格式：`CoreEvent` 用 `#[serde(tag = "type")]` 内部标记；`EventEnvelope`
//   再把它包成 §4.5.6 的统一信封 `{instance_id, seq, ts_ms, type, payload}`。
//   注意：内部标记的枚举单独序列化时字段是平铺的，所以信封的 `payload` 嵌套由
//   [`EventEnvelope`] 的 `Serialize` 手工完成（type/payload 必须分开，见 §4.5.6）。
// - `instance_id`/`seq` **只能由 sink 附加**（`api/sink.rs`）：每个 `cb_init`
//   生成一个新 `instance_id`；`seq` 在实例内单调递增，外壳据此检测缺口。
// - 通道分级（§4.4.5）：15 个关键事件不可丢；`TRANSFER_PROGRESS` 走可合并的进度通道。
// - F1（网络自愈）：`NET_RECOVERING` / `NET_UNRECOVERABLE` 是新增的两条关键事件
//   （端点死亡后重建 Transport 的逐次可见性 + 放弃条件），与 `CORE_PHASE` 的
//   `Running ⇄ Degraded` 配套，见 `planes/net/supervisor/`。

use serde::{Deserialize, Serialize};

use crate::api::error::ErrorCode;
use crate::model::ItemMeta;

/// 事件通道（§4.4.5 的“事件”层背压）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventChannel {
	/// 关键通道：不可丢。队列满时允许短暂等待，仍满则计 `dropped_critical` 并发
	/// `CORE_ERROR`（见 [`crate::api::sink`]）。
	Critical,
	/// 进度通道：可合并/可丢，同一 `transfer_id` 只保留最新一条。
	Progress,
}

/// 生命周期阶段（`CORE_PHASE.phase`，§4.4.8）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
pub enum CorePhase {
	Initializing,
	Running,
	Degraded,
	ShuttingDown,
	Stopped,
}

/// `ITEM_META_ADDED` / `ITEM_DELETED` 的来源（§4.5.6：`origin = local | remote`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventOrigin {
	Local,
	Remote,
}

/// `CORE_ERROR.scope`：出错的层/执行体（§4.7.2 `"Core|Session|Transfer|Store|Cas|Ffi|Plane"`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
pub enum EventScope {
	Core,
	Session,
	Transfer,
	Store,
	Cas,
	Ffi,
	/// 执行体降级（§4.4.7）：例如某平面 panic 后 `health = Unhealthy`。
	Plane,
}

/// Core → 壳 的类型化事件（§4.5.6 的 15 个关键变体 + 1 个进度变体）。
///
/// `type` 由 `#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]` 生成，
/// 与文档里的 `CORE_PHASE` / `PEER_ONLINE` / … 逐字一致。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
// 事件按 §4.5.6 的 wire 形状保持扁平：**不**为省内存把大载荷装箱，
// 否则序列化/反序列化与 C ABI 阅读代码都要多一层 Box。队列容量 4096，
// 单条最大约 1 KiB，峰值内存约 4 MiB，可接受。
#[allow(clippy::large_enum_variant)]
pub enum CoreEvent {
	/// 关键：启动/关闭进度（§4.4.8；`step` 用于启动步骤，`Running` 之后可为 `None`）。
	CorePhase {
		phase: CorePhase,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		step: Option<String>,
	},
	/// 关键：设备上线。
	PeerOnline {
		device_id: String,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		name: Option<String>,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		addr: Option<String>,
	},
	/// 关键：设备离线（`reason` 直接来自会话关闭原因，见 §4.4.10）。
	PeerOffline { device_id: String, reason: String },
	/// 关键：对端分享策略变化（§4.5.6：字段命名统一大写）。
	PeerChanged {
		device_id: String,
		share_to_peer: bool,
		accept_from_peer: bool,
	},
	/// 关键：熔断（连续失败超阈值，已停止自动重连，等用户处置，§4.4.7）。
	PeerRequiresAttention { device_id: String, reason: String },
	/// 关键：网络执行体正在**重建**（端点死亡后的自愈；§4.4.8 / F1）。
	///
	/// - `attempt` 从 1 开始，是“第几次重建尝试”（不是总失败次数）；
	/// - 每次退出 `TransportUnusable` 后、退避等待结束**即将重建前**发一条；
	/// - 与 `CORE_PHASE{Degraded}` 的分工：`CORE_PHASE` 只在**阶段真的变化**时发，
	///   本事件负责“第几次、为什么”的逐次可见性（避免每次重建都刷一条阶段事件）。
	NetRecovering { attempt: u32, reason: String },
	/// 关键：连续重建失败达上限，**已放弃**自动重建（§4.4.8 / F1）。
	///
	/// 发出后不再重试（`attempts` = 放弃时的连续失败次数），Core 保持 `Degraded`；
	/// 网络命令面仍然可用（返回“网络不可用”而不是假装成功），等用户处置。
	NetUnrecoverable { attempts: u32, reason: String },
	/// 关键：新元数据到达/本地摄入成功（Lazy Fetch 只同步 meta）。
	ItemMetaAdded {
		meta: ItemMeta,
		origin: EventOrigin,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		policy: Option<serde_json::Value>,
	},
	/// 关键：条目标记删除。
	ItemDeleted {
		item_id: String,
		origin: EventOrigin,
	},
	/// 关键：ingest 全异步后的失败出口（§4.5.1）。
	IngestRejected {
		request_id: String,
		code: ErrorCode,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		message: Option<String>,
	},
	/// 关键：内容已缓存到本地（lazy fetch 完成）。
	ContentCached {
		request_id: String,
		transfer_id: String,
		local_ref: serde_json::Value,
	},
	/// 关键：传输失败（`code` 走 §4.7.1 的统一错误码）。
	TransferFailed {
		transfer_id: String,
		code: ErrorCode,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		message: Option<String>,
	},
	/// 关键：传输被取消。
	TransferCancelled { transfer_id: String },
	/// 关键：可见错误（同时覆盖执行体降级：`scope = Plane`，§4.4.7）。
	CoreError {
		code: ErrorCode,
		scope: EventScope,
		retryable: bool,
		affects_session: bool,
		#[serde(default, skip_serializing_if = "Option::is_none")]
		message: Option<String>,
	},
	/// 关键：背压显式上报（§4.4.5；静默丢事件是禁止的）。
	Backpressure {
		target: String,
		dropped: u64,
		reason: String,
	},
	/// 进度：传输进度（采样产生，200ms 一条；同一 `transfer_id` 可合并）。
	TransferProgress {
		transfer_id: String,
		bytes_done: u64,
		bytes_total: u64,
	},
}

impl CoreEvent {
	/// 该事件走哪条通道（§4.4.5：只有进度通道可合并/可丢）。
	#[must_use]
	pub fn channel(&self) -> EventChannel {
		match self {
			Self::TransferProgress { .. } => EventChannel::Progress,
			_ => EventChannel::Critical,
		}
	}

	/// 进度合并键：`TRANSFER_PROGRESS` 返回 `transfer_id`，其余为 `None`。
	#[must_use]
	pub fn progress_key(&self) -> Option<&str> {
		match self {
			Self::TransferProgress { transfer_id, .. } => Some(transfer_id.as_str()),
			_ => None,
		}
	}
}

/// 统一事件信封（§4.5.6）：固定 5 个字段 `{instance_id, seq, ts_ms, type, payload}`。
///
/// `type` 与 `payload` 是 [`CoreEvent`] 的 `Serialize` 投影：`type` 取枚举 tag，
/// `payload` 取其余字段。业务代码**不得**自己拼这个 JSON（G10）。
#[derive(Debug, Clone)]
pub struct EventEnvelope {
	/// 每个 `cb_init` 一个新值；变化即代表 Core 重建，外壳必须全量对齐。
	pub instance_id: String,
	/// 实例内单调递增（由 sink 的 [`crate::api::sink::EventSeq`] 分配）。
	pub seq: u64,
	/// Unix epoch 毫秒。
	pub ts_ms: i64,
	/// 类型化事件。
	pub event: CoreEvent,
}

impl EventEnvelope {
	/// 构造信封（`seq` 由调用方从唯一序号源取得）。
	#[must_use]
	pub fn new(instance_id: impl Into<String>, seq: u64, ts_ms: i64, event: CoreEvent) -> Self {
		Self {
			instance_id: instance_id.into(),
			seq,
			ts_ms,
			event,
		}
	}

	/// 序列化成 §4.5.6 的线格式（`EventEnvelope: Serialize` 不会失败）。
	#[must_use]
	pub fn to_json_string(&self) -> String {
		serde_json::to_string(self).expect("event envelope serialization cannot fail")
	}
}

impl Serialize for EventEnvelope {
	fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
	where
		S: serde::Serializer,
	{
		use serde::ser::{Error as _, SerializeMap as _};

		let value = serde_json::to_value(&self.event).map_err(S::Error::custom)?;
		let serde_json::Value::Object(mut payload) = value else {
			return Err(S::Error::custom(
				"CoreEvent must serialize to a JSON object (internally tagged enum)",
			));
		};
		let ty = payload
			.remove("type")
			.ok_or_else(|| S::Error::custom("CoreEvent is missing the `type` tag"))?;

		let mut map = serializer.serialize_map(Some(5))?;
		map.serialize_entry("instance_id", &self.instance_id)?;
		map.serialize_entry("seq", &self.seq)?;
		map.serialize_entry("ts_ms", &self.ts_ms)?;
		map.serialize_entry("type", &ty)?;
		map.serialize_entry("payload", &serde_json::Value::Object(payload))?;
		map.end()
	}
}

#[cfg(test)]
mod tests {
	use super::{CoreEvent, CorePhase, EventChannel, EventEnvelope, EventOrigin, EventScope};
	use crate::api::error::ErrorCode;
	use serde_json::{json, Value};

	fn dummy_meta() -> crate::model::ItemMeta {
		serde_json::from_value(json!({
			"type": "ItemMeta",
			"item_id": "11111111-1111-4111-8111-111111111111",
			"kind": "text",
			"created_ts_ms": 1,
			"source_device_id": "dev-a",
			"size_bytes": 1,
			"preview": {},
			"content": { "mime": "text/plain", "sha256": "00", "total_bytes": 1 }
		}))
		.expect("dummy ItemMeta")
	}

	fn envelope_value(seq: u64, event: CoreEvent) -> Value {
		let envelope = EventEnvelope::new("inst-1", seq, 1_730_000_000_000, event);
		serde_json::from_str(&envelope.to_json_string()).expect("envelope JSON")
	}

	fn all_variants() -> Vec<CoreEvent> {
		vec![
			CoreEvent::CorePhase {
				phase: CorePhase::Running,
				step: None,
			},
			CoreEvent::PeerOnline {
				device_id: "peer-a".to_string(),
				name: None,
				addr: None,
			},
			CoreEvent::PeerOffline {
				device_id: "peer-a".to_string(),
				reason: "HeartbeatTimeout".to_string(),
			},
			CoreEvent::PeerChanged {
				device_id: "peer-a".to_string(),
				share_to_peer: true,
				accept_from_peer: false,
			},
			CoreEvent::PeerRequiresAttention {
				device_id: "peer-a".to_string(),
				reason: "connect storm".to_string(),
			},
			CoreEvent::NetRecovering {
				attempt: 2,
				reason: "endpoint accept stream ended".to_string(),
			},
			CoreEvent::NetUnrecoverable {
				attempts: 10,
				reason: "transport init failed: address in use".to_string(),
			},
			CoreEvent::ItemMetaAdded {
				meta: dummy_meta(),
				origin: EventOrigin::Remote,
				policy: None,
			},
			CoreEvent::ItemDeleted {
				item_id: "item-1".to_string(),
				origin: EventOrigin::Local,
			},
			CoreEvent::IngestRejected {
				request_id: "req-1".to_string(),
				code: ErrorCode::ContentTooLarge,
				message: None,
			},
			CoreEvent::ContentCached {
				request_id: "req-1".to_string(),
				transfer_id: "tr-1".to_string(),
				local_ref: json!({ "item_id": "item-1" }),
			},
			CoreEvent::TransferFailed {
				transfer_id: "tr-1".to_string(),
				code: ErrorCode::ConnTimeout,
				message: Some("timeout".to_string()),
			},
			CoreEvent::TransferCancelled {
				transfer_id: "tr-1".to_string(),
			},
			CoreEvent::CoreError {
				code: ErrorCode::EventBackpressure,
				scope: EventScope::Plane,
				retryable: true,
				affects_session: false,
				message: None,
			},
			CoreEvent::Backpressure {
				target: "event-critical".to_string(),
				dropped: 3,
				reason: "queue full".to_string(),
			},
			CoreEvent::TransferProgress {
				transfer_id: "tr-1".to_string(),
				bytes_done: 10,
				bytes_total: 100,
			},
		]
	}

	/// §4.5.6 的 15 关键 + 1 进度：类型名逐字、通道分类正确。
	#[test]
	fn core_event_covers_contract_variants_and_channels() {
		let expected = [
			"CORE_PHASE",
			"PEER_ONLINE",
			"PEER_OFFLINE",
			"PEER_CHANGED",
			"PEER_REQUIRES_ATTENTION",
			"NET_RECOVERING",
			"NET_UNRECOVERABLE",
			"ITEM_META_ADDED",
			"ITEM_DELETED",
			"INGEST_REJECTED",
			"CONTENT_CACHED",
			"TRANSFER_FAILED",
			"TRANSFER_CANCELLED",
			"CORE_ERROR",
			"BACKPRESSURE",
			"TRANSFER_PROGRESS",
		];
		let variants = all_variants();
		assert_eq!(variants.len(), expected.len(), "16 个变体");
		for (index, event) in variants.iter().enumerate() {
			let value = serde_json::to_value(event).expect("serialize event");
			assert_eq!(
				value.get("type").and_then(Value::as_str),
				Some(expected[index]),
				"variant #{index} 的 type 必须与 §4.5.6 逐字一致"
			);
		}
		let progress = variants
			.iter()
			.filter(|event| event.channel() == EventChannel::Progress)
			.count();
		assert_eq!(progress, 1, "只有 TRANSFER_PROGRESS 走进度通道");
		assert_eq!(variants.len() - progress, 15, "15 个关键事件");
		assert_eq!(
			variants[15].progress_key(),
			Some("tr-1"),
			"进度按 transfer_id 合并"
		);
	}

	/// F1：两条网络自愈事件是**关键**通道（不可丢），且字段形状与文档一致。
	#[test]
	fn network_self_heal_events_are_critical_and_typed() {
		let recovering = envelope_value(
			11,
			CoreEvent::NetRecovering {
				attempt: 3,
				reason: "control endpoint (accept returned None)".to_string(),
			},
		);
		assert_eq!(recovering["type"], "NET_RECOVERING");
		assert_eq!(recovering["payload"]["attempt"], 3);
		assert_eq!(
			recovering["payload"]["reason"],
			"control endpoint (accept returned None)"
		);

		let unrecoverable = envelope_value(
			12,
			CoreEvent::NetUnrecoverable {
				attempts: 10,
				reason: "transport init failed".to_string(),
			},
		);
		assert_eq!(unrecoverable["type"], "NET_UNRECOVERABLE");
		assert_eq!(unrecoverable["payload"]["attempts"], 10);
		for event in [
			CoreEvent::NetRecovering {
				attempt: 1,
				reason: "r".to_string(),
			},
			CoreEvent::NetUnrecoverable {
				attempts: 1,
				reason: "r".to_string(),
			},
		] {
			assert_eq!(
				event.channel(),
				EventChannel::Critical,
				"网络自愈事件不可丢：外壳要据此提示“正在恢复/需要处置”"
			);
			assert_eq!(event.progress_key(), None);
		}
	}

	/// 信封固定 5 个字段，且 payload 是嵌套对象（不是平铺）。
	#[test]
	fn envelope_shape_is_fixed() {
		let value = envelope_value(
			7,
			CoreEvent::PeerOnline {
				device_id: "peer-a".to_string(),
				name: Some("Laptop".to_string()),
				addr: Some("192.0.2.1:9000".to_string()),
			},
		);
		let object = value.as_object().expect("envelope object");
		assert_eq!(object.len(), 5, "信封只能有 5 个字段: {value}");
		assert_eq!(value["instance_id"], "inst-1");
		assert_eq!(value["seq"], 7);
		assert_eq!(value["ts_ms"], 1_730_000_000_000i64);
		assert_eq!(value["type"], "PEER_ONLINE");
		assert_eq!(value["payload"]["device_id"], "peer-a");
		assert_eq!(value["payload"]["name"], "Laptop");
		assert!(
			value.get("device_id").is_none(),
			"payload 必须嵌套，不能平铺: {value}"
		);
	}

	/// `code`/`scope`/`phase`/`origin` 的线格式与 §4.7.1 / §4.5.6 一致。
	#[test]
	fn wire_values_match_error_code_and_enums() {
		let value = envelope_value(
			1,
			CoreEvent::CoreError {
				code: ErrorCode::ItemNotFound,
				scope: EventScope::Session,
				retryable: false,
				affects_session: true,
				message: Some("gone".to_string()),
			},
		);
		assert_eq!(value["payload"]["code"], "ITEM_NOT_FOUND");
		assert_eq!(value["payload"]["scope"], "SESSION");
		assert_eq!(value["payload"]["affects_session"], true);

		let value = envelope_value(
			2,
			CoreEvent::CorePhase {
				phase: CorePhase::ShuttingDown,
				step: Some("drain-store".to_string()),
			},
		);
		assert_eq!(value["payload"]["phase"], "SHUTTING_DOWN");
		assert_eq!(value["payload"]["step"], "drain-store");

		let value = envelope_value(
			3,
			CoreEvent::ItemDeleted {
				item_id: "item-1".to_string(),
				origin: EventOrigin::Remote,
			},
		);
		assert_eq!(value["payload"]["origin"], "remote", "origin 用小写");
	}

	/// 可选字段缺省时不得出现在 payload 里（外壳按“未识别字段忽略”实现）。
	#[test]
	fn optional_fields_are_omitted_when_none() {
		let value = envelope_value(
			1,
			CoreEvent::TransferProgress {
				transfer_id: "tr-1".to_string(),
				bytes_done: 1,
				bytes_total: 2,
			},
		);
		let payload = value["payload"].as_object().expect("payload object");
		assert_eq!(payload.len(), 3, "只有 transfer_id/bytes_done/bytes_total");
	}
}
