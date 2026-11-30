// cb_core/src/planes/net/data_link.rs
//
// t34（G4b）：从 `cb_core/src/net/` 整体迁入 `planes::net`（纯移动，零行为变更）。
//
// SIZE-session 阶段 1（纯 `mod` 拆分，零语义变更）：`#[cfg(test)] mod tests` 的模块体
// 原样搬到 `data_link/tests.rs`（模块路径与用例名不变），让本文件回到 600 行预算内。

//! C1 每 peer 数据连接池（ADR-002 §4.3 / §5.3）。
//!
//! 设计要点（任务 C1 第 4/5/6 条）：
//!
//! - **池的归属**：一次拉取由*接收方*发起（`ensure_content_cached` → `ContentGet`），
//!   因此"用哪条连接"的选择发生在接收方；被选中的连接在发送方一端由某个
//!   **独立 `Endpoint`** 承载（连接建立后固定在某个 endpoint 的 socket / 驱动上），
//!   从而把发送方的负载摊到多个 endpoint 上。
//! - **池包含控制连接**：每 peer 的池最多 `K` 条连接 = 1 条控制连接 + `K-1` 条
//!   数据连接（`K = CB_QUIC_DATA_ENDPOINTS`，K=1 时不启用池 = 今天的行为）。
//!   大传输可以落在控制连接上（B1 起数据流与控制流本就是不同的 QUIC 流，
//!   控制面语义不变）；小传输仍然只走控制连接。
//! - **发送方轮转**：控制连接的 server 端为每个新接受的 peer 轮转一次自己通告
//!   的 endpoint 列表（控制连接用哨兵 `0` 表示），于是不同 peer 的第 0 条连接
//!   落到发送方不同的 endpoint 上（见 [`advertised_endpoint_list`]）。
//! - **一个传输只走一条连接**：不做跨连接分片（C2 才做），所以并发传输靠
//!   多条连接并行，单传输仍然只占一条。
//! - **小文件跳过池**：`total_bytes < 16 MiB` 继续走控制连接，行为与今天一致。
//! - **懒建立**：只有第一次大传输（或已有连接都满载）才建立新数据连接；
//!   失败只让本次传输回退到控制连接，不影响控制面。
//! - **上限**：`select_slot` 会跳过已有 `MAX_ACTIVE_TRANSFERS_PER_LINK` 个在途
//!   传输的连接，与 `SessionActor` 的每连接 `MAX_CONCURRENT_RECEIVERS = 8`
//!   对齐；所有连接都满时返回 `Unavailable`，调用方回退控制连接。

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;

use crate::session::{SessionCmd, SessionHandle};

/// 只有达到该体积的传输才考虑使用连接池。
///
/// 16 MiB 的依据：ADR-002 §3.3 的冷启动分档以 8 MiB 为界，C1 再保守一档，
/// 避免为几 MB 的图片/文本付出一次完整 QUIC + OPAQUE 握手（~100 ms）。
pub const DATA_LINK_MIN_TRANSFER_BYTES: u64 = 16 * 1024 * 1024;

/// 单条连接允许的在途传输数，与 `SessionActor` 的每连接
/// `MAX_CONCURRENT_RECEIVERS = 8` 对齐。
///
/// 说明（任务 C1 第 6 条"上限按连接还是按 peer"）：**权威上限仍是每连接**
/// （`SessionActor` 未改动：8 个并发 sender / 8 个并发 receiver、每传输 6 条
/// 子流、每会话 24 条子流）。因此一个 peer 在 K 条连接下的理论上限是
/// K × 8；本策略在"分配"这一层再跳过已满 8 个在途传输的连接，避免把新传输
/// 压到已经饱和的链路上。
pub const MAX_ACTIVE_TRANSFERS_PER_LINK: usize = 8;

/// endpoint 通告列表里代表"使用已有控制连接"的哨兵值。
///
/// 真实的 UDP 端口不可能是 0（绑定 0 表示让内核分配），因此用它表示
/// "这一条连接不是新数据端口，而是控制连接本身"。控制连接也占一个池槽位，
/// 这样池的大小恰好是 K（控制 1 + 数据 K-1），轮转后并发 peer 能均匀铺满
/// 发送方的全部 endpoint。
pub const CONTROL_CONNECTION_SENTINEL: u16 = 0;

/// 是否值得为大传输启用连接池。
///
/// 三个条件缺一不可：
/// 1. `total_bytes >= 16 MiB`（小传输走控制连接）；
/// 2. 对端通告了 endpoint 列表（旧对端/K=1 对端为空 → 单连接）；
/// 3. 本端至少有一个额外数据端点（`CB_QUIC_DATA_ENDPOINTS >= 2`）。
pub fn should_use_data_link(
	total_bytes: u64,
	peer_endpoints: &[u16],
	local_data_endpoints: usize,
) -> bool {
	total_bytes >= DATA_LINK_MIN_TRANSFER_BYTES
		&& !peer_endpoints.is_empty()
		&& local_data_endpoints > 0
}

/// 按 `rotation` 轮转列表（控制连接哨兵也参与轮转）。
pub fn rotate_ports(ports: &[u16], rotation: usize) -> Vec<u16> {
	if ports.is_empty() {
		return Vec::new();
	}
	let offset = rotation % ports.len();
	ports[offset..]
		.iter()
		.chain(ports[..offset].iter())
		.copied()
		.collect()
}

/// 构造通告给对端的 endpoint 列表：`[P+1, P+2, ..., 0]` 再轮转。
///
/// 最后一项是 [`CONTROL_CONNECTION_SENTINEL`]；K=1（`data_ports` 为空）时
/// 返回空列表——对端会退化为单连接，行为与今天一致。
pub fn advertised_endpoint_list(data_ports: &[u16], rotation: usize) -> Vec<u16> {
	if data_ports.is_empty() {
		return Vec::new();
	}
	let mut endpoints = data_ports.to_vec();
	endpoints.push(CONTROL_CONNECTION_SENTINEL);
	rotate_ports(&endpoints, rotation)
}

/// 本端每 peer 最多维护的连接数：`min(本端 endpoint 总数, 对端通告数)`。
///
/// `local_data_endpoints + 1` 就是本端 endpoint 总数（含控制连接）。
pub fn slot_count(local_data_endpoints: usize, advertised_len: usize) -> usize {
	(local_data_endpoints + 1).min(advertised_len)
}

/// 槽位 `slot` 的数据连接应该从本端第几个数据 endpoint 拨出。
///
/// 轮转后的列表顺序与本地 endpoint 序号没有语义关系；这里用取模做确定性
/// 映射，仅用于把拨号分散到本端不同数据 endpoint（对端看到的来源端口因此也
/// 是分散的）。`local_data_endpoints == 0` 时返回 0（该路径不会被使用）。
pub fn local_endpoint_for_slot(slot: usize, local_data_endpoints: usize) -> usize {
	if local_data_endpoints == 0 {
		0
	} else {
		slot % local_data_endpoints
	}
}

/// 选择要承载下一个传输的连接槽位。
///
/// 规则（确定性）：
/// 1. **最不忙优先**：在途传输数最少者优先（`None` = 连接尚未建立，视为 0）；
/// 2. 在途数相同 → 从 `cursor` 开始的**循环距离**最小者优先（同一 peer 的并发
///    传输因此轮转着铺开，而不是全部压在槽位 0）；
/// 3. 在途数达到 `cap` 的槽位直接跳过；
/// 4. 所有槽位都满/都不可用 → `None`（调用方回退控制连接）。
pub fn select_slot(loads: &[Option<usize>], cursor: usize, cap: usize) -> Option<usize> {
	if loads.is_empty() {
		return None;
	}
	let len = loads.len();
	let start = cursor % len;
	let mut best: Option<(usize, usize, usize)> = None;
	for (index, load) in loads.iter().enumerate() {
		let active = load.unwrap_or(0);
		if active >= cap {
			continue;
		}
		let distance = (index + len - start) % len;
		let key = (active, distance, index);
		if best.is_none_or(|current| key < current) {
			best = Some(key);
		}
	}
	best.map(|(_, _, index)| index)
}

/// 每个 peer 的连接槽位状态。
#[derive(Debug)]
struct PeerLinks {
	peer_ip: IpAddr,
	/// 对端通告的完整 endpoint 列表（含控制连接哨兵）。
	endpoints: Vec<u16>,
	/// 只保存**数据连接**句柄；控制连接槽位恒为 `None`（句柄由 NetManager 持有）。
	slots: Vec<Option<SessionHandle>>,
	/// 正在建立中的槽位：选择时按"已满"处理，避免同一槽位并发建两条连接。
	creating: Vec<bool>,
	/// 槽位是否被分配过传输。
	///
	/// 用途：区分冷启动与稳态——冷启动时"尚未建立"的连接不应压过控制连接
	/// （否则轮转失效）；已经有连接被用过之后，"尚未建立"就要让位于可复用
	/// 的空闲连接（避免每次传输都重新握手，见 [`DataPool::reserve`] 的负载规则）。
	ever_used: Vec<bool>,
	cursor: usize,
}

impl PeerLinks {
	fn new(peer_ip: IpAddr, endpoints: &[u16], slot_count: usize) -> Self {
		Self {
			peer_ip,
			endpoints: endpoints.to_vec(),
			slots: vec![None; slot_count],
			creating: vec![false; slot_count],
			ever_used: vec![false; slot_count],
			cursor: 0,
		}
	}

	/// 端口/地址变化（对端重连后重新轮转了通告）或槽位数变化时重建。
	///
	/// 只关闭**数据连接**；控制连接槽位不持有句柄，绝不能在池重建时误关控制面。
	fn reset(&mut self, peer_ip: IpAddr, endpoints: &[u16], slot_count: usize) {
		for handle in self.slots.drain(..).flatten() {
			let _ = handle.try_send_ctrl(SessionCmd::Shutdown);
		}
		*self = Self::new(peer_ip, endpoints, slot_count);
	}

	fn live_handle(&mut self, index: usize) -> Option<SessionHandle> {
		let stale = self.slots[index]
			.as_ref()
			.is_some_and(|handle| handle.is_finished() || handle.is_closed());
		if stale {
			self.slots[index] = None;
			self.creating[index] = false;
		}
		self.slots[index].clone()
	}
}

/// 槽位预留结果。
#[derive(Debug)]
pub enum ReserveOutcome {
	/// 已有数据连接可用。
	Existing { slot: usize, handle: SessionHandle },
	/// 选中了控制连接槽位：本次大传输走控制连接（这是设计内的分配，
	/// 不是失败回退）。
	Control { slot: usize },
	/// 需要先建立该槽位的数据连接；调用方随后必须 `mark_created` / `mark_failed`。
	Create { slot: usize },
	/// 没有可用槽位（全部满载/正在建立/端口为空），调用方回退控制连接。
	Unavailable,
}

/// 每 peer 连接池。
///
/// 由 `NetManager` 主循环与"建立数据连接"的后台任务共享；锁只在内存操作期间
/// 持有，绝不在持锁状态下做网络等待。
#[derive(Debug, Default)]
pub struct DataPool {
	inner: Mutex<HashMap<String, PeerLinks>>,
}

impl DataPool {
	/// 为 `peer_id` 预留一个槽位。
	///
	/// `endpoints` 是对端在 Hello/HelloAck 里通告的完整列表（含控制哨兵），
	/// `control` 是当前控制会话（其负载也参与"最不忙优先"的选择）。
	/// 若对端通告发生变化（典型场景：控制连接重连后发送方重新轮转了列表），
	/// 旧的数据连接会被关闭并重建槽位。
	pub fn reserve(
		&self,
		peer_id: &str,
		peer_ip: IpAddr,
		endpoints: &[u16],
		slot_count: usize,
		control: Option<&SessionHandle>,
	) -> ReserveOutcome {
		let mut inner = self.inner.lock().unwrap();
		let needs_reset = inner.get(peer_id).is_some_and(|entry| {
			entry.peer_ip != peer_ip
				|| entry.endpoints != endpoints
				|| entry.slots.len() != slot_count
		});
		if needs_reset {
			if let Some(entry) = inner.get_mut(peer_id) {
				entry.reset(peer_ip, endpoints, slot_count);
			}
		}
		let entry = inner
			.entry(peer_id.to_string())
			.or_insert_with(|| PeerLinks::new(peer_ip, endpoints, slot_count));

		if entry.slots.is_empty() {
			return ReserveOutcome::Unavailable;
		}

		// 先回收已死连接，再计算负载。
		let handle_states: Vec<Option<SessionHandle>> = (0..entry.slots.len())
			.map(|index| entry.live_handle(index))
			.collect();
		let has_used_any = entry.ever_used.iter().any(|used| *used);
		let has_used_data = entry
			.endpoints
			.iter()
			.zip(entry.ever_used.iter())
			.any(|(endpoint, used)| *endpoint != CONTROL_CONNECTION_SENTINEL && *used);

		// 负载规则（越小越优先）：
		// - 已建立的数据连接：当前活跃传输数（空闲 = 0）；
		// - 尚未建立的数据连接：冷启动（本 peer 还没有任何分配）时为 0，让轮转
		//   决定先连哪个 endpoint；一旦有过分配就记 1，让位于可复用的空闲连接，
		//   避免"每次传输都重新握手"；
		// - 控制连接：当前活跃传输数；只要本 peer 已经用过数据连接就 +1，
		//   使同负载时优先走专用数据 endpoint（控制连接只做容量补位）；
		// - 正在建立：视为满载，跳过。
		let loads: Vec<Option<usize>> = (0..entry.slots.len())
			.map(|index| {
				if entry.endpoints[index] == CONTROL_CONNECTION_SENTINEL {
					Some(control.map_or(MAX_ACTIVE_TRANSFERS_PER_LINK, |handle| {
						handle.load.active() + usize::from(has_used_data)
					}))
				} else if entry.creating[index] {
					Some(MAX_ACTIVE_TRANSFERS_PER_LINK)
				} else if let Some(handle) = handle_states[index].as_ref() {
					Some(handle.load.active())
				} else {
					Some(usize::from(has_used_any))
				}
			})
			.collect();

		let Some(slot) = select_slot(&loads, entry.cursor, MAX_ACTIVE_TRANSFERS_PER_LINK) else {
			return ReserveOutcome::Unavailable;
		};
		entry.cursor = (slot + 1) % entry.slots.len();
		entry.ever_used[slot] = true;

		if entry.endpoints[slot] == CONTROL_CONNECTION_SENTINEL {
			if control.is_some() {
				ReserveOutcome::Control { slot }
			} else {
				ReserveOutcome::Unavailable
			}
		} else if let Some(handle) = handle_states[slot].clone() {
			ReserveOutcome::Existing { slot, handle }
		} else {
			entry.creating[slot] = true;
			ReserveOutcome::Create { slot }
		}
	}

	/// 建连成功：把 handle 放进数据槽位。返回 `false` 表示池已失效（端口变化/
	/// peer 已被移除/槽位是控制连接），调用方应关闭该连接并回退控制连接。
	pub fn mark_created(&self, peer_id: &str, slot: usize, handle: SessionHandle) -> bool {
		let mut inner = self.inner.lock().unwrap();
		let Some(entry) = inner.get_mut(peer_id) else {
			let _ = handle.try_send_ctrl(SessionCmd::Shutdown);
			return false;
		};
		if slot >= entry.slots.len()
			|| entry.endpoints[slot] == CONTROL_CONNECTION_SENTINEL
			|| entry.slots[slot].is_some()
		{
			let _ = handle.try_send_ctrl(SessionCmd::Shutdown);
			return false;
		}
		entry.creating[slot] = false;
		entry.slots[slot] = Some(handle);
		true
	}

	/// 建连失败：释放预留（下次使用时重试）。若槽位已被 `mark_created` 填上
	/// （例如握手成功后投递请求失败），也一并清空，避免池里留着不可用连接。
	pub fn mark_failed(&self, peer_id: &str, slot: usize) {
		let mut inner = self.inner.lock().unwrap();
		if let Some(entry) = inner.get_mut(peer_id) {
			if slot < entry.creating.len() {
				entry.creating[slot] = false;
				entry.slots[slot] = None;
			}
		}
	}

	/// 移除某个 peer 的全部数据连接（控制连接断开时调用），返回需要关闭的句柄。
	pub fn drop_peer(&self, peer_id: &str) -> Vec<SessionHandle> {
		let mut inner = self.inner.lock().unwrap();
		inner
			.remove(peer_id)
			.map(|entry| entry.slots.into_iter().flatten().collect())
			.unwrap_or_default()
	}

	/// 当前池中所有已建立的数据连接（用于取消广播/关闭）。
	pub fn sessions(&self) -> Vec<SessionHandle> {
		let inner = self.inner.lock().unwrap();
		inner
			.values()
			.flat_map(|entry| entry.slots.iter().flatten().cloned())
			.collect()
	}

	/// 清空池并返回全部数据连接（`NetManager::shutdown` 用）。
	pub fn take_all(&self) -> Vec<SessionHandle> {
		let mut inner = self.inner.lock().unwrap();
		inner
			.drain()
			.flat_map(|(_, entry)| entry.slots.into_iter().flatten())
			.collect()
	}
}

#[cfg(test)]
mod tests;
