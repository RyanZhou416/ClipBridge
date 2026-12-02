// cb_core/src/planes/event/registry.rs
//
// 对等体内存投影（§4.5.1“查询只读内存快照，不跨执行体往返”）。
//
// 归属：
// - **写**：`cb-event-pump` 线程（唯一消费者）。每投递一条事件前先调用
//   [`PeerRegistry::apply_json`]：只有 `PEER_ONLINE` / `PEER_OFFLINE` /
//   `PEER_CHANGED` / `PEER_REQUIRES_ATTENTION` 会改快照；`next_seq` 由事件泵用
//   Core 事件水位（`EventQueue::current_seq`）推进。
// - **读**：`api/queries.rs` 的 `list_peers`（`list_peers_page(after_seq)`）：
//   调 [`PeerRegistry::snapshot`]，只拿一次读锁复制 `Arc`，随后在锁外遍历。
//   不使用 `Mutex`（写侧是 copy-on-write：读永不阻塞事件泵的短写）。
//
// 事件名大小写：`PEER_ONLINE` / `PEER_OFFLINE` / `PEER_CHANGED` /
// `PEER_REQUIRES_ATTENTION` 按大写匹配；`api/commands.rs` 发的 `peer_changed` 是小写，
// 所以 [`PeerRegistry`] 先归一到大写再比较。

use std::sync::{Arc, RwLock};

use serde::Serialize;
use serde_json::Value;

/// 一台对端的快照条目（与 `api::PeerStatus` 字段一一对应，转换由 api 层做）。
#[derive(Debug, Clone, Default, Serialize)]
// 对端状态位（online / share_to_peer / accept_from_peer / requires_attention）天然是
// 独立的布尔量；合并成 enum 会丢失“同时在线且被策略禁止”这类组合表达能力。
#[allow(clippy::struct_excessive_bools)]
pub struct PeerEntry {
	pub device_id: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub name: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub addr: Option<String>,
	/// 是否在线（`PEER_ONLINE` 置真；`PEER_OFFLINE` / 熔断置假）。
	pub online: bool,
	/// 出站允许（策略状态；`PEER_CHANGED` 更新）。
	pub share_to_peer: bool,
	/// 入站允许（策略状态；`PEER_CHANGED` 更新）。
	pub accept_from_peer: bool,
	/// 熔断：连续失败超阈值，已停止自动重连，等用户处置（§4.4.7）。
	pub requires_attention: bool,
	/// 最近一次离线原因（会话关闭原因字符串，见 §4.4.10）。
	#[serde(skip_serializing_if = "Option::is_none")]
	pub offline_reason: Option<String>,
	/// 最近一次相关事件的时间戳（Unix 毫秒）。
	pub last_seen_ms: i64,
	/// 最近一次相关事件的 `seq`。
	pub last_seq: u64,
}

/// 不可变的对等体快照 + 事件水位（给 `list_peers` 直接读）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct PeerSnapshot {
	/// 按 `device_id` 排序的稳定列表。
	pub peers: Vec<PeerEntry>,
	/// Core 事件水位：`list_peers_page(after_seq)` 用它判断“是否已追平”。
	pub next_seq: u64,
}

/// 对等体内存投影（无锁读、copy-on-write 写）。
#[derive(Clone, Default)]
pub struct PeerRegistry {
	inner: Arc<RwLock<Arc<PeerSnapshot>>>,
}

impl PeerRegistry {
	/// 空快照。
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// 无锁读入口：只复制 `Arc<PeerSnapshot>`，不深拷贝、不阻塞事件泵。
	///
	/// 供 `api/queries.rs::list_peers`直接使用；返回的快照不可变，
	/// 调用方可在锁外遍历/过滤。
	#[must_use]
	pub fn snapshot(&self) -> Arc<PeerSnapshot> {
		let guard = self
			.inner
			.read()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		Arc::clone(&guard)
	}

	/// 当前事件水位（= 已投递的最大 `seq` 与 Core 水位中的较大者）。
	// 接入方：`list_peers_page(after_seq)` 判断“是否已追平”。
	#[allow(dead_code)]
	#[must_use]
	pub fn next_seq(&self) -> u64 {
		self.snapshot().next_seq
	}
	/// 消费一条已序列化的事件信封（事件泵在**锁外**回调前调用）。
	///
	/// 非对等体事件直接忽略（不推进 `next_seq`；水位由事件泵单独推进）。
	pub(crate) fn apply_json(&self, envelope_json: &str) {
		let Ok(value) = serde_json::from_str::<Value>(envelope_json) else {
			return;
		};
		let Some(ty) = value.get("type").and_then(Value::as_str) else {
			return;
		};
		let seq = value.get("seq").and_then(Value::as_u64).unwrap_or_default();
		let ts_ms = value
			.get("ts_ms")
			.and_then(Value::as_i64)
			.unwrap_or_default();
		let payload = value.get("payload").cloned().unwrap_or(Value::Null);
		let device_id = payload
			.get("device_id")
			.or_else(|| value.get("device_id"))
			.and_then(Value::as_str)
			.map(str::to_string);

		match ty.to_ascii_uppercase().as_str() {
			"PEER_ONLINE" => {
				let Some(device_id) = device_id else { return };
				let name = payload_str(&payload, "name");
				let addr = payload_str(&payload, "addr");
				self.mutate(|snapshot| {
					let entry = upsert(snapshot, &device_id);
					entry.online = true;
					entry.requires_attention = false;
					entry.offline_reason = None;
					if name.is_some() {
						entry.name = name;
					}
					if addr.is_some() {
						entry.addr = addr;
					}
					entry.last_seen_ms = ts_ms;
					entry.last_seq = seq;
				});
			}
			"PEER_OFFLINE" => {
				let Some(device_id) = device_id else { return };
				let reason = payload_str(&payload, "reason");
				self.mutate(|snapshot| {
					let entry = upsert(snapshot, &device_id);
					entry.online = false;
					entry.offline_reason = reason;
					entry.last_seen_ms = ts_ms;
					entry.last_seq = seq;
				});
			}
			"PEER_CHANGED" => {
				let Some(device_id) = device_id else { return };
				let share_to_peer = payload_bool(&payload, "share_to_peer");
				let accept_from_peer = payload_bool(&payload, "accept_from_peer");
				self.mutate(|snapshot| {
					let entry = upsert(snapshot, &device_id);
					entry.share_to_peer = share_to_peer;
					entry.accept_from_peer = accept_from_peer;
					entry.last_seen_ms = ts_ms;
					entry.last_seq = seq;
				});
			}
			"PEER_REQUIRES_ATTENTION" => {
				let Some(device_id) = device_id else { return };
				let reason = payload_str(&payload, "reason");
				self.mutate(|snapshot| {
					let entry = upsert(snapshot, &device_id);
					// 熔断 = 已停止自动重连（§4.4.7），因此不再视为在线。
					entry.online = false;
					entry.requires_attention = true;
					entry.offline_reason = reason;
					entry.last_seen_ms = ts_ms;
					entry.last_seq = seq;
				});
			}
			_ => return,
		}

		self.advance_watermark(seq);
	}

	/// 推进事件水位（事件泵每轮用 `EventQueue::current_seq` 调用）。
	pub(crate) fn advance_watermark(&self, seq: u64) {
		if seq == 0 {
			return;
		}
		let mut guard = self
			.inner
			.write()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		if guard.next_seq >= seq {
			return;
		}
		let mut next = (**guard).clone();
		next.next_seq = seq;
		*guard = Arc::new(next);
	}

	/// copy-on-write 更新：写锁只覆盖“克隆 + 替换 Arc”，不做任何 I/O/回调。
	fn mutate(&self, apply: impl FnOnce(&mut PeerSnapshot)) {
		let mut guard = self
			.inner
			.write()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		let mut next = (**guard).clone();
		apply(&mut next);
		next.peers
			.sort_by(|left, right| left.device_id.cmp(&right.device_id));
		*guard = Arc::new(next);
	}
}

fn payload_str(payload: &Value, key: &str) -> Option<String> {
	payload.get(key).and_then(Value::as_str).map(str::to_string)
}

fn payload_bool(payload: &Value, key: &str) -> bool {
	payload.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn upsert<'a>(snapshot: &'a mut PeerSnapshot, device_id: &str) -> &'a mut PeerEntry {
	if let Some(index) = snapshot
		.peers
		.iter()
		.position(|entry| entry.device_id == device_id)
	{
		return &mut snapshot.peers[index];
	}
	snapshot.peers.push(PeerEntry {
		device_id: device_id.to_string(),
		..PeerEntry::default()
	});
	let last = snapshot.peers.len() - 1;
	&mut snapshot.peers[last]
}

#[cfg(test)]
mod tests {
	use super::PeerRegistry;

	fn envelope(ty: &str, seq: u64, payload: &str) -> String {
		format!(r#"{{"instance_id":"i","seq":{seq},"ts_ms":7,"type":"{ty}","payload":{payload}}}"#)
	}

	#[test]
	fn peer_online_offline_update_snapshot() {
		let registry = PeerRegistry::new();
		registry.apply_json(&envelope(
			"PEER_ONLINE",
			3,
			r#"{"device_id":"p1","name":"Laptop"}"#,
		));
		let snapshot = registry.snapshot();
		assert_eq!(snapshot.peers.len(), 1);
		let entry = &snapshot.peers[0];
		assert_eq!(entry.device_id, "p1");
		assert_eq!(entry.name.as_deref(), Some("Laptop"));
		assert!(entry.online);
		assert_eq!(snapshot.next_seq, 3);

		registry.apply_json(&envelope(
			"PEER_OFFLINE",
			4,
			r#"{"device_id":"p1","reason":"HeartbeatTimeout"}"#,
		));
		let snapshot = registry.snapshot();
		assert!(!snapshot.peers[0].online);
		assert_eq!(
			snapshot.peers[0].offline_reason.as_deref(),
			Some("HeartbeatTimeout")
		);
		assert_eq!(snapshot.next_seq, 4);
	}

	/// 小写事件名（`peer_changed`）归一后同样生效。
	#[test]
	fn legacy_lowercase_peer_changed_is_applied() {
		let registry = PeerRegistry::new();
		registry.apply_json(&envelope(
			"peer_changed",
			9,
			r#"{"device_id":"p2","share_to_peer":true,"accept_from_peer":false}"#,
		));
		let snapshot = registry.snapshot();
		assert_eq!(snapshot.peers.len(), 1);
		assert!(snapshot.peers[0].share_to_peer);
		assert!(!snapshot.peers[0].accept_from_peer);
		assert_eq!(snapshot.next_seq, 9);
	}

	#[test]
	fn peer_requires_attention_marks_offline() {
		let registry = PeerRegistry::new();
		registry.apply_json(&envelope("PEER_ONLINE", 1, r#"{"device_id":"p1"}"#));
		registry.apply_json(&envelope(
			"PEER_REQUIRES_ATTENTION",
			2,
			r#"{"device_id":"p1","reason":"connect storm"}"#,
		));
		let snapshot = registry.snapshot();
		assert!(!snapshot.peers[0].online, "熔断后已停止自动重连");
		assert!(snapshot.peers[0].requires_attention);
		assert_eq!(
			snapshot.peers[0].offline_reason.as_deref(),
			Some("connect storm")
		);
	}

	#[test]
	fn non_peer_events_do_not_touch_snapshot() {
		let registry = PeerRegistry::new();
		registry.apply_json(&envelope("ITEM_META_ADDED", 5, r#"{"meta":{}}"#));
		let snapshot = registry.snapshot();
		assert!(snapshot.peers.is_empty());
		assert_eq!(snapshot.next_seq, 0, "非对端事件不推进水位");

		registry.advance_watermark(11);
		assert_eq!(registry.next_seq(), 11);
		registry.advance_watermark(9);
		assert_eq!(registry.next_seq(), 11, "水位只增不减");
	}

	#[test]
	fn peers_are_sorted_by_device_id() {
		let registry = PeerRegistry::new();
		registry.apply_json(&envelope("PEER_ONLINE", 1, r#"{"device_id":"b"}"#));
		registry.apply_json(&envelope("PEER_ONLINE", 2, r#"{"device_id":"a"}"#));
		let snapshot = registry.snapshot();
		let ids: Vec<&str> = snapshot
			.peers
			.iter()
			.map(|entry| entry.device_id.as_str())
			.collect();
		assert_eq!(ids, vec!["a", "b"]);
	}
}
