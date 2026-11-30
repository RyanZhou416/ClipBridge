// cb_core/src/session/supervisor.rs
//
// §4.4.10 会话骨架：**唯一拨号决策点** + 会话槽位世代管理。
//
// 两层分工：
//   - `dial_policy::DialPolicy`：拨号状态的唯一持有者（地址簿 + 退避 + 熔断，纯算术）；
//   - 本文件的 `SessionSupervisor`：对外唯一入口。所有"要不要拨 / 能不能装会话 /
//     这条迟到通知还算不算数"都从这里出，并且是**唯一**发 `PEER_REQUIRES_ATTENTION`
//     的地方（熔断在这里变成对外可见的 Offline + 事件）。
//
// 为什么需要 `SessionSlot.generation`：拨号是异步的（`tokio::spawn`），
// 失败-重拨-握手成功三条路径会交错，历史实现在 `NetManager` 里靠"会话列表里有没有
// 这个 device_id"来防重，于是有两个漏洞：
//   1. 旧拨号任务的迟到结果（`DialOutcome::Connected`）会把第二个会话也塞进列表，
//      同一个 peer 出现两条会话（双拨/双会话）；
//   2. 旧会话的 `Terminated` 通知会给**新**会话记一次失败（甚至把它标成 Offline）。
// 现在每个槽位带一个单调递增的 `generation`：拨号前先领 ticket，装会话/收通知都
// 必须带上 generation，代不一致的一条一律丢弃（迟到的旧句柄由调用方 shutdown）。
//
// ---------------------------------------------------------------------------
// # `net` 接线规格（不在 t18 范围，交给 net 波次执行）
//
// 现状（`cb_core/src/net/`）：`pending_dials` / `backoff_map` / `known_peers` 三个字段
// 仍在 `NetManager` 上，拨号判定散在 `dial.rs` / `maintenance.rs` 里。
// 下面每一条都是"旧表达式 → 新调用"，语义逐条对齐（**不含**新行为，只有 §4.4.10 的
// 抖动 + 熔断两处是新增的，已在 `dial_policy.rs` 里注明）。
//
// ## 1. 结构体字段（`net/mod.rs`）
//   - 删 `pending_dials: HashSet<String>`（:58）
//   - 删 `backoff_map: HashMap<String, BackoffState>`（:61）
//   - 删 `known_peers: HashMap<String, PeerCandidate>`（:62）
//   - 加 `supervisor: crate::session::supervisor::SessionSupervisor<PeerCandidate>`
//
// ## 2. 初始化（`net/manager.rs` :184-186）
//   - 删 `pending_dials: HashSet::new(), backoff_map: HashMap::new(), known_peers: HashMap::new(),`
//   - 加 `supervisor: SessionSupervisor::new(event_sink.clone()),`
//     （`event_sink` 就在同一个初始化函数里，`NetManager::new` 已持有 clone。）
//
// ## 3. 逐处替换
//   | 位置 | 旧 | 新 |
//   |---|---|---|
//   | `dial.rs:82` | `self.pending_dials.insert(device_id.clone());` | `let ticket = self.supervisor.begin_dial(&device_id, now_ms());`（ticket 随拨号任务带到结果侧） |
//   | `dial.rs:170` + `:174` | `self.pending_dials.remove(&device_id); self.backoff_map.entry(..)` | `if let SessionLoss::CircuitOpen { .. } = self.supervisor.on_dial_failed(&ticket, now_ms()) { /* 事件已由 supervisor 发出 */ }` |
//   | `maintenance.rs:46` | `for did in self.known_peers.keys()` | `for did in self.supervisor.known_peers()` |
//   | `maintenance.rs:52-65` | 用 `backoff_map.get(did)` / `pending_dials.contains(did)` 拼 `PeerConnectionState` | `let state = self.supervisor.display_state(did, now);`（同一优先级：Backoff > Connecting > Discovered） |
//   | `maintenance.rs:115-120` | `if s.is_online() && self.backoff_map.contains_key(..) { remove(..) }` | `self.supervisor.on_session_online(s.device_id(), s.generation());` |
//   | `maintenance.rs:159-175` | 死链 `backoff_map.entry(did)` 累加 + `pending_dials.remove` | `match self.supervisor.on_session_lost(did, now) { SessionLoss::CircuitOpen { .. } => { /* supervisor 已发 PEER_REQUIRES_ATTENTION */ } _ => {} }` |
//   | `maintenance.rs:187-205` | 遍历 `backoff_map` 找到期 + 手工 `next_retry_ts = now + 5000` | `for (candidate, ticket) in self.supervisor.due_retries(now) { self.perform_dial_with(candidate, ticket); }`（`begin_dial` 的 5 s hold 已在内部完成） |
//   | `maintenance.rs:213-216` | `self.known_peers.insert(..)` | `match self.supervisor.observe_peer(&peer.device_id, peer.clone()) { DialDirective::Dial(ticket) => self.perform_dial_with(peer, ticket), _ => {} }` |
//   | `maintenance.rs:226-236` | `pending_dials.contains` + 绕过退避 | 已合并进上一条的 `observe_peer`（发现信号 = 新时机，内部清熔断、保留失败计数） |
//   | 握手成功路径（`dial.rs` 的 `DialOutcome::Connected` 分支） | `self.sessions.push(handle)` | `match self.supervisor.install_session(ticket, handle, abort) { SlotInstall::Installed => self.sessions.push(handle), SlotInstall::Stale => { let _ = stale.handle.try_send_ctrl(SessionCmd::Shutdown); // §4.4.5 ctrl lane（扇出 best-effort） } }` |
//   | 会话死亡回收（`maintenance.rs` 的 `retain`） | 只从 `sessions` 里删 | 先 `self.supervisor.release_slot(did, generation)` 再删（旧代的通知会被丢弃） |
//
// ## 4. `SessionHandle` 换成 `SessionShared`（`cb_core/src/session/shared.rs`）
//   - `session.rs`：`SessionHandle.peer_id/state/peer_data_ports/load` 四个字段
//     → 一个 `pub shared: Arc<SessionShared>`；
//     `device_id()` / `is_online()` / `is_finished()` / `peer_data_ports()` /
//     `public_state()` 改为转发 `shared`；`for_test` 用 `SessionShared::online_for_test`。
//   - `net/manager.rs` 的测试 helper（当前是全字段结构体字面量）→
//     `SessionHandle::for_test(device_id)` 后再按需改 `ctrl_tx` / `meta_tx`（`..for_test(..)` 形式）。
//   - `net/data_link.rs`：`handle.load.active()` → `handle.shared.load()`；
//     `control.peer_data_ports()` 不变（方法签名保持）。
//   - 其余读取点（`s.public_state()` / `s.is_online()` / `s.device_id()`）不用改。
//
// 接线完成后删除 `dial_policy.rs` / `shared.rs` / 本文件顶部的
// `#![allow(dead_code)]`（现在是"模块已交付但尚未接线"的占位）。

#![allow(dead_code)] // t18 只交付模块，接线由 net 波次执行；接线完成后删除本行。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::dial_policy::{DialDecision, DialPolicy, FailureOutcome};
use super::SessionHandle;
use crate::api::CoreEventSink;

/// 拨号任务的追踪句柄：`generation` 判定这条任务是否已经过期，`abort` 用来掐掉它。
#[derive(Debug)]
pub(crate) struct DialTracker {
	/// 这条任务所属的会话代。
	pub(crate) generation: u64,
	/// 拨号/握手任务的 abort 句柄（过期时由槽位释放路径调用）。
	pub(crate) abort: tokio::task::AbortHandle,
}

impl DialTracker {
	/// 中止这条过期任务。
	pub(crate) fn abort(&self) {
		self.abort.abort();
	}
}

/// 一个 peer 的会话槽位：当前**唯一**有效的那条会话及其世代。
///
/// 迟到的通知/旧句柄一律带 generation 进来，与 `self.generation` 不一致就丢弃。
#[derive(Debug)]
pub(crate) struct SessionSlot {
	/// 会话代（单调递增；同一 peer 每装一次会话 +1）。
	pub(crate) generation: u64,
	/// 这一代的会话句柄。
	pub(crate) handle: SessionHandle,
	/// 产生这条会话的任务。
	pub(crate) tracker: DialTracker,
}

/// 拨号许可：领到它才能拨，装会话时必须带回来（双拨防线的凭据）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DialTicket {
	/// 目标 peer。
	pub(crate) device_id: String,
	/// 本次拨号占用的会话代。
	pub(crate) generation: u64,
}

/// 对外拨号指令（`DialPolicy` 决策 + 领票结果）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DialDirective<C> {
	/// 允许拨号，附带凭证。
	Dial { ticket: DialTicket, candidate: C },
	/// 已在拨号中（双拨被拒）。
	AlreadyDialing,
	/// 已有 `Online` 会话。
	AlreadyOnline,
	/// 地址未知，等下一次发现。
	NoCandidate,
	/// 熔断打开：不再自动重试。
	CircuitOpen,
	/// 退避未到期。
	Wait { wait_ms: i64 },
}

/// 装会话的结果。
#[derive(Debug)]
pub(crate) enum SlotInstall {
	/// 装上了：调用方把 handle 放进自己的会话列表。
	Installed { generation: u64 },
	/// 过期（期间已经装了新的一代，或 ticket 已被撤销）：
	/// 调用方**必须** shutdown `handle`（它就是"双拨产生的第二个会话"）。
	Stale { handle: SessionHandle },
}

/// 一次会话损耗的处理结果（熔断时 supervisor 已发出 `PEER_REQUIRES_ATTENTION`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionLoss {
	/// 正常退避重试。
	Backoff {
		fail_count: u32,
		next_retry_ts_ms: i64,
	},
	/// 熔断：该 peer 转 `Offline`，事件已发出。
	CircuitOpen { fail_count: u32 },
}

impl From<FailureOutcome> for SessionLoss {
	fn from(value: FailureOutcome) -> Self {
		match value {
			FailureOutcome::Backoff {
				fail_count,
				next_retry_ts_ms,
			} => SessionLoss::Backoff {
				fail_count,
				next_retry_ts_ms,
			},
			FailureOutcome::CircuitOpen { fail_count } => SessionLoss::CircuitOpen { fail_count },
		}
	}
}

/// 会话/拨号总控：**唯一**拨号决策点。
///
/// 泛型 `C` 是地址簿里的候选地址（`net` 侧传 `PeerCandidate`），`session` 层不反向
/// 依赖 `net`，所以这里只当透明负载搬运。
pub(crate) struct SessionSupervisor<C> {
	policy: DialPolicy<C>,
	slots: std::collections::HashMap<String, SessionSlot>,
	/// 最近一次发出的拨号许可：`(device_id, generation)`。
	///
	/// 与 `slots` 分开存：许可在拨号期间就存在（会话还没装上），过期判定必须能查到它。
	tickets: std::collections::HashMap<String, u64>,
	/// 单调递增的会话代计数器（进程内唯一，不按 peer 重置）。
	next_generation: AtomicU64,
	/// 熔断事件出口（与 `NetManager` 共用同一个 sink）。
	event_sink: Arc<dyn CoreEventSink>,
}

impl<C: std::fmt::Debug> std::fmt::Debug for SessionSupervisor<C> {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("SessionSupervisor")
			.field("policy", &self.policy)
			.field("slots", &self.slots)
			.field("tickets", &self.tickets)
			.field("next_generation", &self.next_generation)
			.finish_non_exhaustive()
	}
}

impl<C> SessionSupervisor<C> {
	/// 用默认退避参数（1 s / 64 s / ±20% / 阈值 8）。
	pub(crate) fn new(event_sink: Arc<dyn CoreEventSink>) -> Self {
		Self {
			policy: DialPolicy::default(),
			slots: std::collections::HashMap::new(),
			tickets: std::collections::HashMap::new(),
			next_generation: AtomicU64::new(1),
			event_sink,
		}
	}

	/// 抖动种子（生产：按端/进程设，避免多端同相位重连）。
	pub(crate) fn set_jitter_seed(&mut self, seed: u64) {
		self.policy.set_jitter_seed(seed);
	}

	/// 领一个全新的会话代。
	fn next_generation(&self) -> u64 {
		self.next_generation.fetch_add(1, Ordering::Relaxed)
	}

	// --- 拨号决策（唯一入口） ---

	/// 发现到 peer：更新地址簿并给出拨号指令。
	pub(crate) fn observe_peer(&mut self, device_id: &str, candidate: C) -> DialDirective<C>
	where
		C: Clone,
	{
		match self.policy.observe_peer(device_id, candidate.clone()) {
			DialDecision::Dial { .. } => DialDirective::Dial {
				ticket: self.issue_ticket(device_id, now_ms_i64()),
				candidate,
			},
			DialDecision::AlreadyDialing => DialDirective::AlreadyDialing,
			DialDecision::AlreadyOnline => DialDirective::AlreadyOnline,
			DialDecision::NoCandidate => DialDirective::NoCandidate,
			DialDecision::CircuitOpen => DialDirective::CircuitOpen,
			DialDecision::Wait { wait_ms } => DialDirective::Wait { wait_ms },
		}
	}

	/// 壳主动请求连接某设备：遵守退避窗口。
	pub(crate) fn request_dial(&mut self, device_id: &str, now_ms: i64) -> DialDirective<C>
	where
		C: Clone,
	{
		let candidate = self.policy.candidate(device_id).cloned();
		match self.policy.request_dial(device_id, now_ms) {
			DialDecision::Dial { .. } => match candidate {
				Some(candidate) => DialDirective::Dial {
					ticket: self.issue_ticket(device_id, now_ms),
					candidate,
				},
				// 决策说能拨但没有地址：不变量被破坏，按"地址未知"处理而不是 panic。
				None => DialDirective::NoCandidate,
			},
			DialDecision::AlreadyDialing => DialDirective::AlreadyDialing,
			DialDecision::AlreadyOnline => DialDirective::AlreadyOnline,
			DialDecision::NoCandidate => DialDirective::NoCandidate,
			DialDecision::CircuitOpen => DialDirective::CircuitOpen,
			DialDecision::Wait { wait_ms } => DialDirective::Wait { wait_ms },
		}
	}

	/// 退避到期、该自动重连的 peer：直接附上许可（内部已 `begin_dial` + 5 s hold）。
	pub(crate) fn due_retries(&mut self, now_ms: i64) -> Vec<(DialTicket, C)>
	where
		C: Clone,
	{
		let due = self.policy.due_retries(now_ms);
		due.into_iter()
			.map(|(device_id, candidate)| {
				let ticket = self.issue_ticket(&device_id, now_ms);
				(ticket, candidate)
			})
			.collect()
	}

	/// 领票：占用会话代 + 把 peer 标成"拨号中"。
	fn issue_ticket(&mut self, device_id: &str, now_ms: i64) -> DialTicket {
		let generation = self.next_generation();
		self.tickets.insert(device_id.to_string(), generation);
		self.policy.begin_dial(device_id, now_ms);
		DialTicket {
			device_id: device_id.to_string(),
			generation,
		}
	}

	// --- 槽位装配（世代防线） ---

	/// 装上一条**主动拨出**的会话。世代不一致时把它判成 `Stale` 交回调用方关闭。
	pub(crate) fn install_session(
		&mut self,
		ticket: &DialTicket,
		handle: SessionHandle,
		mut tracker: DialTracker,
	) -> SlotInstall {
		let current = self.tickets.get(&ticket.device_id).copied();
		if current != Some(ticket.generation) {
			return SlotInstall::Stale { handle };
		}
		self.tickets.remove(&ticket.device_id);
		let generation = ticket.generation;
		// 跟踪句柄的世代必须与槽位一致：过期释放时用它判定"这条任务还算不算数"。
		tracker.generation = generation;
		self.slots.insert(
			ticket.device_id.clone(),
			SessionSlot {
				generation,
				handle,
				tracker,
			},
		);
		SlotInstall::Installed { generation }
	}

	/// 装上一条**入站**（对端拨进来的）会话：没有拨号许可，直接分配新代。
	pub(crate) fn install_inbound(
		&mut self,
		device_id: &str,
		handle: SessionHandle,
		tracker: DialTracker,
	) -> u64 {
		let generation = self.next_generation();
		self.slots.insert(
			device_id.to_string(),
			SessionSlot {
				generation,
				handle,
				tracker,
			},
		);
		generation
	}

	/// 会话进入 `Online`（清零退避/熔断）。**旧代的迟到通知返回 `false` 并被丢弃**。
	pub(crate) fn notify_online(&mut self, device_id: &str, generation: u64) -> bool {
		if !self.is_current(device_id, generation) {
			return false;
		}
		self.policy.on_online(device_id);
		true
	}

	/// 会话进入 `Online`（历史 `maintain_sessions` 的 A 步骤）。
	pub(crate) fn on_session_online(&mut self, device_id: &str) {
		self.policy.on_online(device_id);
	}

	/// 一条会话死亡：按"一次失败"记账；熔断时转 `Offline` 并发 `PEER_REQUIRES_ATTENTION`。
	///
	/// 旧代的迟到通知会被丢弃（返回 `None`），不能碰新一代的退避账目。
	pub(crate) fn on_session_lost(
		&mut self,
		device_id: &str,
		generation: u64,
		now_ms: i64,
	) -> Option<SessionLoss> {
		if !self.is_current(device_id, generation) {
			return None;
		}
		let outcome = self.policy.on_session_gone(device_id, now_ms);
		self.slots.remove(device_id);
		self.tickets.remove(device_id);
		let loss = SessionLoss::from(outcome);
		if let SessionLoss::CircuitOpen { fail_count } = loss {
			self.emit_peer_requires_attention(device_id, fail_count);
		}
		Some(loss)
	}

	/// 一次拨号/握手失败（会话还没装上，只有 credential）：同样按失败记账并可能熔断。
	pub(crate) fn on_dial_failed(
		&mut self,
		ticket: &DialTicket,
		now_ms: i64,
	) -> Option<SessionLoss> {
		if self.tickets.get(&ticket.device_id).copied() != Some(ticket.generation) {
			return None;
		}
		self.tickets.remove(&ticket.device_id);
		let outcome = self.policy.on_failure(&ticket.device_id, now_ms);
		let loss = SessionLoss::from(outcome);
		if let SessionLoss::CircuitOpen { fail_count } = loss {
			self.emit_peer_requires_attention(&ticket.device_id, fail_count);
		}
		Some(loss)
	}

	/// 释放槽位（会话已被回收）：只有世代匹配才真正释放，旧代通知不会顶掉新会话。
	pub(crate) fn release_slot(&mut self, device_id: &str, generation: u64) -> bool {
		if !self.is_current(device_id, generation) {
			return false;
		}
		if let Some(slot) = self.slots.remove(device_id) {
			slot.tracker.abort();
		}
		true
	}

	/// 该 peer 当前槽位的世代（诊断/通知对齐用）。
	pub(crate) fn generation_of(&self, device_id: &str) -> Option<u64> {
		self.slots.get(device_id).map(|s| s.generation)
	}

	/// 该 peer 当前槽位。
	pub(crate) fn slot(&self, device_id: &str) -> Option<&SessionSlot> {
		self.slots.get(device_id)
	}

	/// 当前所有槽位（`net` 的 `sessions` 与它保持一致）。
	pub(crate) fn slots(&self) -> &std::collections::HashMap<String, SessionSlot> {
		&self.slots
	}

	/// 地址簿里的所有 peer（历史 `known_peers.keys()`）。
	pub(crate) fn known_peers(&self) -> Vec<String> {
		let mut ids: Vec<String> = self
			.slots
			.keys()
			.cloned()
			.chain(self.policy.known_peer_ids())
			.collect();
		ids.sort_unstable();
		ids.dedup();
		ids
	}

	/// 展平到外壳的 peer 状态（历史 `get_peers_info` 里的 Backoff/Connecting/Discovered 判定）。
	///
	/// 优先级与历史实现一致：`Backoff` > `Connecting` > `Discovered`。
	pub(crate) fn display_state(
		&self,
		device_id: &str,
		now_ms: i64,
	) -> crate::api::PeerConnectionState {
		// 已有槽位：以会话自己的状态为准（Online / AccountVerifying / ...）。
		if let Some(slot) = self.slots.get(device_id) {
			return slot.handle.public_state();
		}
		match self.policy.next_retry_ts_ms(device_id) {
			// 有退避记录（含"失败过、正在重试"）：窗口内是 Backoff，否则是 Connecting。
			Some(next) => {
				if now_ms < next {
					crate::api::PeerConnectionState::Backoff
				} else {
					crate::api::PeerConnectionState::Connecting
				}
			}
			None if self.policy.is_pending(device_id) => {
				crate::api::PeerConnectionState::Connecting
			}
			None => crate::api::PeerConnectionState::Discovered,
		}
	}

	/// 熔断判定的只读视图（诊断/日志用）。
	pub(crate) fn is_circuit_open(&self, device_id: &str) -> bool {
		self.policy.is_circuit_open(device_id)
	}

	/// 连续失败次数（诊断/日志用）。
	pub(crate) fn fail_count(&self, device_id: &str) -> u32 {
		self.policy.fail_count(device_id)
	}

	/// 是否正在拨号（诊断用）。
	pub(crate) fn is_pending(&self, device_id: &str) -> bool {
		self.policy.is_pending(device_id)
	}

	/// 该 peer 当前的世代：有槽位取槽位，否则取未兑现的拨号许可。
	fn current_generation(&self, device_id: &str) -> Option<u64> {
		self.slots
			.get(device_id)
			.map(|s| s.generation)
			.or_else(|| self.tickets.get(device_id).copied())
	}

	/// 世代是否仍然有效。
	///
	/// 已退役的世代（槽位被回收、许可被兑现或撤销）一律返回 `false`：
	/// 这正是"迟到通知按 generation 丢弃"的判定点。
	fn is_current(&self, device_id: &str, generation: u64) -> bool {
		self.current_generation(device_id) == Some(generation)
	}

	// --- 事件（唯一出口） ---

	/// 发 `PEER_REQUIRES_ATTENTION`：熔断后该 peer 已转 `Offline`，等人工/发现信号。
	///
	/// 事件里只放 device_id 与计数，不放对端可控的自由文本（与
	/// `meta.rs::item_meta_rejected_event` 同一原则）。
	fn emit_peer_requires_attention(&self, device_id: &str, fail_count: u32) {
		// C-1（t38）：类型化事件 —— 只放 device_id 与计数（reason 里的数字来自本地
		// 退避计数，绝不是对端可控字符串）。
		crate::session::events::emit(
			&self.event_sink,
			&crate::api::events::CoreEvent::PeerRequiresAttention {
				device_id: device_id.to_string(),
				reason: format!("circuit_open: fail_count={fail_count}, state=Offline"),
			},
		);
	}
}

/// `now_ms` 的薄封装（`supervisor` 只在少数几处要时间戳，避免每处都写 `crate::util`）。
fn now_ms_i64() -> i64 {
	crate::util::now_ms()
}

#[cfg(test)]
mod tests;
