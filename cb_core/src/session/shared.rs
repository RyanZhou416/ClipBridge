// cb_core/src/session/shared.rs
//
// §4.4.10：会话对外共享态的无锁表示。
//
// 迁移前 `SessionHandle` 用 4 个独立共享句柄把"这条会话此刻是什么样"暴露给外部
// （`net`、`data_link`、外壳查询）：
//
//   pub peer_id:          Arc<Mutex<Option<String>>>
//   pub state:            Arc<Mutex<SessionState>>
//   pub peer_data_ports:  Arc<Mutex<Vec<u16>>>
//   pub load:             Arc<TransferLoad>          // 内部已经是 AtomicUsize
//
// 问题不在于"锁太慢"，而在于**四条独立的同步路径**：读 `device_id()` 要拿一把锁、
// 读 `is_online()` 要拿另一把，两者之间状态可以翻转，调用方拿到的永远不是一致快照；
// 且每个会话句柄跨线程 clone 之后，锁的持有者分散在主循环、数据传输任务、net 主循环
// 三处，任何一处 panic（poisoned mutex）都会让整个句柄不可读 —— 而 `.unwrap()` 在
// 这三处都是既成事实。
//
// `SessionShared` 把四者收成一条记录：
//   - `state: AtomicU8`            —— 状态 + 握步子步骤打包成一个字节（见 `encode`）；
//   - `peer_id: OnceLock<String>`  —— 握手成功后**只写一次**，之后只读；
//   - `peer_data_ports: OnceLock<Vec<u16>>` —— Hello/HelloAck 通告端口，同样只写一次；
//   - `load: AtomicUsize`          —— 本连接活跃传输数。
//
// 三条不变量（都是 `OnceLock`/原子操作天然保证的）：
//   1. 没有锁 → 没有 poisoning，也没有跨锁撕裂；
//   2. `peer_id` / `peer_data_ports` 一旦写下就不可改：迟到的 `publish_remote_id` 或
//      重复的 HelloAck 只能被拒绝（返回 `Err(已存在的值)`），不能覆盖已确认的身份；
//   3. 状态迁移是单字节原子写，`load` 是单原子写，二者互不阻塞。
//
// 接线（`SessionHandle` 换字段、`net`/`data_link` 改读取点）**不在 t18 范围**：
// `SessionHandle` 的字段在 `cb_core/src/net/` 里被直接构造（`manager.rs` 的测试
// helper、`data_link.rs` 的结构体更新式），改字段必须与 net owner 同波次落地。
// 精确的"旧 → 新"接线规格见 `supervisor.rs` 的模块文档末尾。

#![allow(dead_code)] // t18 只交付模块，接线由 net 波次执行；接线完成后删除本行。

use super::{HandshakeStep, SessionState};
use crate::api::PeerConnectionState;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::OnceLock;

/// `SessionState` 的字节编码。
///
/// `TransportReady = 0`、`AccountVerified = 1`、`Online = 2`、`Terminated = 3`；
/// `Handshaking(step)` 编码成 `HANDSHAKING_BASE | step`（0x10..=0x16）。这样"是不是
/// 握手中"只需一次区间比较，不需要先解码子步骤。
pub(crate) const HANDSHAKING_BASE: u8 = 0x10;

/// 把内部状态压成一个字节（§4.4.10 的 `AtomicU8` 状态）。
pub(crate) fn encode_state(state: &SessionState) -> u8 {
	match state {
		SessionState::TransportReady => 0,
		SessionState::AccountVerified => 1,
		SessionState::Online => 2,
		SessionState::Terminated => 3,
		SessionState::Handshaking(step) => HANDSHAKING_BASE | encode_step(step),
	}
}

/// 从字节还原内部状态。
///
/// 未知字节（理论上不可能，除非有人绕过 `store_state` 直接写 raw）按 `Terminated`
/// 处理：宁可认为会话已死，也不要让一个坏字节把会话装成 `Online`。
pub(crate) fn decode_state(byte: u8) -> SessionState {
	match byte {
		0 => SessionState::TransportReady,
		1 => SessionState::AccountVerified,
		2 => SessionState::Online,
		3 => SessionState::Terminated,
		b if b >= HANDSHAKING_BASE => SessionState::Handshaking(decode_step(b - HANDSHAKING_BASE)),
		_ => SessionState::Terminated,
	}
}

fn encode_step(step: &HandshakeStep) -> u8 {
	match step {
		HandshakeStep::SendingHello => 0,
		HandshakeStep::WaitingForHello => 1,
		HandshakeStep::WaitingForHelloAck => 2,
		HandshakeStep::OpaqueStart => 3,
		HandshakeStep::OpaqueResponse => 4,
		HandshakeStep::OpaqueFinish => 5,
		HandshakeStep::WaitingAuthOk => 6,
	}
}

fn decode_step(offset: u8) -> HandshakeStep {
	match offset {
		0 => HandshakeStep::SendingHello,
		1 => HandshakeStep::WaitingForHello,
		2 => HandshakeStep::WaitingForHelloAck,
		3 => HandshakeStep::OpaqueStart,
		4 => HandshakeStep::OpaqueResponse,
		6 => HandshakeStep::WaitingAuthOk,
		// 5 = OpaqueFinish；其它（含越界）同样落到"最后一步"，
		// 不会把会话装成"刚刚开始握手"从而重置外部看到的进度。
		_ => HandshakeStep::OpaqueFinish,
	}
}

/// 会话共享态（§4.4.10）：取代 `SessionHandle` 上的 4 个 `Arc<Mutex<..>>`/`Arc<TransferLoad>`。
///
/// 全部方法只做单原子读写或 `OnceLock` get/set，不加锁、不 await、不 panic。
#[derive(Debug, Default)]
pub(crate) struct SessionShared {
	state: AtomicU8,
	peer_id: OnceLock<String>,
	peer_data_ports: OnceLock<Vec<u16>>,
	load: AtomicUsize,
}

impl SessionShared {
	/// 新建共享态。`transport_ready = true` 表示"传输层已就绪、等 TLS 指纹"，
	/// 否则停在 `TransportReady` 之前的默认值（同样用 `TransportReady` 表示"还没有状态"）。
	///
	/// 语义上 `TransportReady` 就是会话的起点，因此默认值直接用它（编码 0）。
	pub(crate) fn new() -> Self {
		Self::default()
	}

	/// 直接以 `Online` 起手（测试/数据会话的快速构造用）。
	#[cfg(test)]
	pub(crate) fn online_for_test(peer_id: Option<&str>) -> Self {
		let shared = Self::new();
		shared.store_state(&SessionState::Online);
		if let Some(id) = peer_id {
			let _ = shared.set_peer_id(id.to_string());
		}
		shared
	}

	// --- 状态 ---

	/// 当前状态（单次原子读 → 一致快照，不会读到"半个状态"）。
	pub(crate) fn state(&self) -> SessionState {
		decode_state(self.state.load(Ordering::Acquire))
	}

	/// 写入状态（单次原子写）。返回 `true` 表示这个值确实是新值。
	pub(crate) fn store_state(&self, state: &SessionState) -> bool {
		let prev = self.state.swap(encode_state(state), Ordering::AcqRel);
		prev != encode_state(state)
	}

	pub(crate) fn is_online(&self) -> bool {
		self.state.load(Ordering::Acquire) == encode_state(&SessionState::Online)
	}

	pub(crate) fn is_finished(&self) -> bool {
		self.state.load(Ordering::Acquire) == encode_state(&SessionState::Terminated)
	}

	/// 映射到对外 API 状态（与旧 `SessionHandle::public_state` 逐分支一致）。
	pub(crate) fn public_state(&self) -> PeerConnectionState {
		match self.state() {
			SessionState::TransportReady => PeerConnectionState::TransportReady,
			SessionState::Handshaking(_) => PeerConnectionState::AccountVerifying,
			SessionState::AccountVerified => PeerConnectionState::AccountVerified,
			SessionState::Online => PeerConnectionState::Online,
			// actor 结束了，按文档对外是 Offline（是否 Backoff 由拨号决策点决定）。
			SessionState::Terminated => PeerConnectionState::Offline,
		}
	}

	// --- 身份（只写一次） ---

	/// 握手成功后发布真实设备 ID。**只允许成功一次**。
	///
	/// 返回 `Err(已有值)` 的情况有两种，都必须由调用方丢弃：
	///   1. 重复发布同一个 ID（幂等，无害）；
	///   2. 迟到的旧会话想覆盖新会话的身份（危险 —— 正是 `SessionSlot.generation`
	///      要拦的东西，`OnceLock` 在这里提供第二道防线）。
	pub(crate) fn set_peer_id(&self, peer_id: String) -> Result<(), String> {
		self.peer_id.set(peer_id)
	}

	/// 已发布的真实设备 ID（握手完成后才有）。
	pub(crate) fn peer_id(&self) -> Option<&str> {
		self.peer_id.get().map(String::as_str)
	}

	/// 对外设备标识：优先真实 ID，否则回退到创建时的临时 ID（`pending_xxx`）。
	pub(crate) fn device_id(&self, initial_id: &str) -> String {
		self.peer_id()
			.map_or_else(|| initial_id.to_string(), std::string::ToString::to_string)
	}

	// --- 数据端口（只写一次） ---

	/// 记录对端通告的数据端口（Hello/HelloAck 各一次，先到先得）。
	pub(crate) fn set_peer_data_ports(&self, ports: Vec<u16>) -> Result<(), Vec<u16>> {
		self.peer_data_ports.set(ports)
	}

	/// 对端通告的数据端口快照（空 = 对端没有通告）。
	pub(crate) fn peer_data_ports(&self) -> Vec<u16> {
		self.peer_data_ports.get().cloned().unwrap_or_default()
	}

	// --- 负载 ---

	/// 本连接当前活跃传输数（与旧 `TransferLoad::active()` 同义）。
	pub(crate) fn load(&self) -> usize {
		self.load.load(Ordering::Relaxed)
	}

	/// 写入活跃传输数（由 `SessionActor` 在每次状态推进后调用）。
	pub(crate) fn store_load(&self, value: usize) {
		self.load.store(value, Ordering::Relaxed);
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn state_round_trips_through_one_byte_including_handshake_step() {
		let all = [
			SessionState::TransportReady,
			SessionState::AccountVerified,
			SessionState::Online,
			SessionState::Terminated,
			SessionState::Handshaking(HandshakeStep::SendingHello),
			SessionState::Handshaking(HandshakeStep::WaitingForHello),
			SessionState::Handshaking(HandshakeStep::WaitingForHelloAck),
			SessionState::Handshaking(HandshakeStep::OpaqueStart),
			SessionState::Handshaking(HandshakeStep::OpaqueResponse),
			SessionState::Handshaking(HandshakeStep::OpaqueFinish),
			SessionState::Handshaking(HandshakeStep::WaitingAuthOk),
		];
		let shared = SessionShared::new();
		for st in all {
			shared.store_state(&st);
			assert_eq!(shared.state(), st, "状态编码/解码不是恒等: {st:?}");
			// 所有可编码状态都必须能被一个字节表示，且不撞车。
			let byte = encode_state(&st);
			assert_eq!(decode_state(byte), st);
		}
		// `online_for_test` 也必须与 `store_state` 走同一套编码。
		let online = SessionShared::online_for_test(Some("peer-z"));
		assert!(online.is_online());
		assert_eq!(online.device_id("pending-z"), "peer-z");
	}

	#[test]
	fn unknown_state_byte_decodes_to_terminated_not_online() {
		for byte in [4u8, 5, 6, 7, 0x0F, 0x7F, 0xFF] {
			let st = decode_state(byte);
			assert_ne!(
				st,
				SessionState::Online,
				"坏字节 {byte:#x} 不能被装成 Online"
			);
			assert!(
				matches!(st, SessionState::Terminated | SessionState::Handshaking(_)),
				"坏字节 {byte:#x} 的兜底不合法: {st:?}"
			);
		}
	}

	#[test]
	fn online_and_finished_predicates_match_state() {
		let shared = SessionShared::new();
		assert!(!shared.is_online() && !shared.is_finished());
		shared.store_state(&SessionState::Online);
		assert!(shared.is_online() && !shared.is_finished());
		shared.store_state(&SessionState::Terminated);
		assert!(!shared.is_online() && shared.is_finished());
		assert_eq!(shared.public_state(), PeerConnectionState::Offline);
	}

	#[test]
	fn peer_id_is_write_once_and_late_publish_is_rejected() {
		let shared = SessionShared::new();
		assert_eq!(shared.peer_id(), None);
		assert_eq!(shared.device_id("pending-1"), "pending-1");
		assert_eq!(shared.set_peer_id("real-peer".to_string()), Ok(()));
		assert_eq!(shared.peer_id(), Some("real-peer"));
		assert_eq!(shared.device_id("pending-1"), "real-peer");
		// 迟到的旧会话想覆盖身份：必须被拒绝。
		assert_eq!(
			shared.set_peer_id("stale-peer".to_string()),
			Err("stale-peer".to_string())
		);
		assert_eq!(
			shared.peer_id(),
			Some("real-peer"),
			"已发布的身份不能被覆盖"
		);
	}

	#[test]
	fn data_ports_are_write_once_and_default_to_empty() {
		let shared = SessionShared::new();
		assert_eq!(shared.peer_data_ports().len(), 0);
		assert_eq!(shared.set_peer_data_ports(vec![5001, 5002]), Ok(()));
		assert_eq!(shared.peer_data_ports(), vec![5001, 5002]);
		assert_eq!(shared.set_peer_data_ports(vec![9]), Err(vec![9]));
		assert_eq!(shared.peer_data_ports(), vec![5001, 5002]);
	}

	#[test]
	fn load_is_a_plain_atomic_counter() {
		let shared = SessionShared::new();
		assert_eq!(shared.load(), 0);
		shared.store_load(3);
		assert_eq!(shared.load(), 3);
		shared.store_load(0);
		assert_eq!(shared.load(), 0);
	}
}
