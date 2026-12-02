// cb_core/src/planes/net/maintenance.rs
//
// 从 `cb_core/src/net/` 整体迁入 `planes::net`（纯移动，零行为变更）。
//
// 机械拆分：发现事件、会话回收 / 退避维护、peer 快照与数据端点轮转。

use super::data_link::advertised_endpoint_list;
use super::dial::BackoffState;
use super::NetManager;

use crate::api::{PeerConnectionState, PeerStatus};
use crate::discovery::DiscoveryEvent;
use crate::session::SessionCmd;
use crate::util::now_ms;

impl NetManager {
	/// C1：为一条新接受的控制连接生成要通告的 endpoint 列表。
	///
	/// 列表 = `[P+1, ..., P+(K-1), 0]` 再按本 NetManager **接受控制连接的顺序**
	/// 轮转（`0` 是控制连接哨兵，见 `data_link::CONTROL_CONNECTION_SENTINEL`）。
	/// 第 n 个 peer 看到的列表从 `n % K` 开始，于是多个 peer 并发拉取时，它们
	/// 各自的"第 0 条连接"会落到本机不同的 endpoint 上（这是 C1 吞吐收益的
	/// 来源；4 个 peer 时刚好铺满 4 个 endpoint）。
	///
	/// 没有数据端点（K=1）时返回空列表：对端会退化为单连接，行为与今天一致。
	pub(super) fn next_advertised_endpoints(&mut self) -> Vec<u16> {
		if self.local_data_ports.is_empty() {
			return Vec::new();
		}
		let rotation = self.next_data_port_rotation;
		self.next_data_port_rotation = self.next_data_port_rotation.wrapping_add(1);
		advertised_endpoint_list(&self.local_data_ports, rotation)
	}

	/// 收集当前会话状态。
	///
	/// 只读策略查询放进 `spawn_blocking`：SQLite 的 `busy_timeout` 最长 5 s，
	/// 绝不能让它占住 NetManager 主循环（心跳/accept/发现都在同一 loop 上）。
	pub(super) async fn get_peers_info(&self) -> Vec<PeerStatus> {
		let now = now_ms();
		let account_uid = self.config.account_uid.clone();

		// 1. 先在内存里收集 (device_id, state, device_name, last_seen_ts_ms)：
		//    session 在前，再补 known_peers。
		//
		// F4（体验债）字段来源 —— 只用**已有**状态，不另造时间戳/名称：
		// - `device_name`：`SessionHandle::peer_device_name()`（对端在 Hello/HelloAck
		//   通告的展示名，已在握手入口过白名单）。只有会话知道对端叫什么，地址簿
		//   （known_peers）里没有名字，所以没有会话时就是 `None`（外壳显示"未知设备"）；
		// - `last_seen_ts_ms`：有会话 = `now`（此刻正在跟它通信，这是真的"最后见到"，
		//   不是伪造）；没有会话 = 最近一次 mDNS 发现该设备的**观测时刻**
		//   （`known_peer_last_seen_ms`），两者都没有时为 0（= 从未见过）。
		let mut base: Vec<(String, PeerConnectionState, Option<String>, i64)> = Vec::new();
		for s in &self.sessions {
			base.push((s.device_id(), s.public_state(), s.peer_device_name(), now));
		}
		for did in self.known_peers.keys() {
			if base.iter().any(|(id, ..)| id == did) {
				continue;
			}

			// 优先级：Backoff > Connecting > Discovered
			let state = if let Some(bo) = self.backoff_map.get(did) {
				if now < bo.next_retry_ts {
					PeerConnectionState::Backoff
				} else if self.pending_dials.contains(did) {
					PeerConnectionState::Connecting
				} else {
					// 到点但还没发起拨号：也可以认为是 Connecting 或 Discovered
					PeerConnectionState::Connecting
				}
			} else if self.pending_dials.contains(did) {
				PeerConnectionState::Connecting
			} else {
				PeerConnectionState::Discovered
			};

			// 地址簿里没有名字（发现层只播地址/能力），但"最后一次看到它"有真实时刻。
			let last_seen = self.known_peer_last_seen_ms.get(did).copied().unwrap_or(0);
			base.push((did.clone(), state, None, last_seen));
		}

		// 2. 一次性在 blocking 线程查询所有策略（不存在则默认都允许）。
		//
		// 【只用只读池】这里是 `list_peers` 的**展示**字段：`share_to_peer` /
		// `accept_from_peer` 只回给外壳显示，不参与任何放行/拒绝决定。
		// 真正的授权在 `SessionActor::load_peer_rule` / `outbound_share_allowed` /
		// `inbound_accept_allowed` 里，仍然读**写连接**（见那里的注释）。
		// 因此这里容忍陈旧快照：最坏情况是 UI 上的开关状态最多滞后一个 checkpoint
		// 周期，不会改变任何授权结果。
		let reader = self.store_reader.clone();
		let device_ids: Vec<String> = base.iter().map(|(id, ..)| id.clone()).collect();
		let rule_count = device_ids.len();
		let rules = tokio::task::spawn_blocking(move || {
			device_ids
				.iter()
				.map(|did| match reader.get_peer_rule(&account_uid, did) {
					Ok(Some(rule)) => (rule.share_to_peer, rule.accept_from_peer),
					_ => (true, true), // 默认都允许
				})
				.collect::<Vec<_>>()
		})
		.await
		.unwrap_or_else(|_| vec![(true, true); rule_count]);

		base.into_iter()
			.zip(rules)
			.map(
				|(
					(device_id, state, device_name, last_seen_ts_ms),
					(share_to_peer, accept_from_peer),
				)| {
					PeerStatus {
						device_id,
						device_name,
						state,
						last_seen_ts_ms,
						share_to_peer,
						accept_from_peer,
					}
				},
			)
			.collect()
	}

	pub(super) fn maintain_sessions(&mut self) {
		let now = now_ms();

		// --- A. 成功连接的“真正”判定 ---
		// 只有当 Session 状态变为 Online 时，才清除退避记录（清零）
		// 如果只是 Handshaking，不要清零，万一握手失败还得继续退避
		for s in &self.sessions {
			if s.is_online() && self.backoff_map.contains_key(&s.device_id()) {
				println!(
					"[Net] Session {} is stable (Online). Resetting backoff.",
					s.device_id()
				);
				self.backoff_map.remove(&s.device_id());
			}
		}

		// --- B. 清理死链 & 生成/升级退避 ---
		let mut dead_ids = Vec::new();
		self.sessions.retain(|s| {
			// 防御网：除了正常路径的 Terminated，actor 任务已结束
			// （两条 lane 的接收端都被 drop → `SessionHandle::is_closed()`）的句柄
			// 也必须回收。
			// 否则残留句柄会让 handle_discovery_event 一直认为“该设备已有会话”
			// 而拒绝重连，直到进程重启。
			if s.is_finished() || s.is_closed() {
				// 彻底挂了
				if !s.device_id().starts_with("pending") {
					dead_ids.push(s.device_id().clone());
				}
				false
			} else {
				true
			}
		});

		// F4.1：入站控制会话计数必须随会话死亡回收，否则一次断连就会永久
		// 占掉一个名额，最终让正常 peer 无法再连入。
		self.inbound_control_sessions
			.retain(|s| !(s.is_finished() || s.is_closed()));

		// C1：控制连接断开的 peer，其数据连接池一并回收（数据连接本身多半也
		// 已经断了；留着只会让后续传输选中死连接）。连接池与实时数据会话是两套
		// 视图：池持有"我们主动拨出的"数据会话，data_sessions 持有"别人拨进来的"。
		for did in &dead_ids {
			for handle in self.data_pool.drop_peer(did) {
				let _ = handle.try_send_ctrl(SessionCmd::Shutdown);
			}
		}
		self.data_sessions
			.retain(|s| !(s.is_finished() || s.is_closed()));

		for did in dead_ids {
			let entry = self.backoff_map.entry(did.clone()).or_insert(BackoffState {
				fail_count: 0,
				next_retry_ts: 0,
			});

			entry.fail_count += 1;
			// 指数退避：1s, 2s, 4s, 8s...
			let delay_secs = 2u64.pow(entry.fail_count.min(6));
			entry.next_retry_ts = now + (delay_secs * 1000) as i64;

			self.pending_dials.remove(&did);
			self.log_sink.log_info(
				"Network",
				&format!(
					"Peer in backoff period: device_id={}, retry_after={}, fail_count={}",
					did, entry.next_retry_ts, entry.fail_count
				),
				Some(&format!(
					"对等设备处于退避期: 设备ID={}，重试时间={}，失败次数={}",
					did, entry.next_retry_ts, entry.fail_count
				)),
			);
		}

		// --- C. 检查退避到期 & 执行重连 ---
		// 只有当 (当前时间 > 重试时间) 且 (不在正在拨号列表) 时才尝试
		let mut peers_to_dial = Vec::new();

		for (did, state) in &self.backoff_map {
			if now >= state.next_retry_ts && !self.pending_dials.contains(did) {
				// 【关键修复】不再依赖 cached_candidate，而是去地址簿(known_peers)里查
				if let Some(candidate) = self.known_peers.get(did) {
					peers_to_dial.push(candidate.clone());
				} else {
					// 极端情况：由于还没收到过 Discovery 就连过了（不太可能），或者数据丢失
					// 只能等下一次 Discovery
					// println!("[Net] Backoff expired for {} but no known address.", did);
				}
			}
		}

		for peer in peers_to_dial {
			println!("[Net] Backoff expired for {}. Retrying...", peer.device_id);
			// 重试时更新下一次时间，防止下一帧重复触发（直到再次失败进入 B 步骤，或者成功进入 A 步骤）
			if let Some(state) = self.backoff_map.get_mut(&peer.device_id) {
				// 临时推迟一点点，避免在此次拨号尚未完成时重复进入此循环
				state.next_retry_ts = now + 5000;
			}
			self.perform_dial(peer);
		}
	}

	pub(super) fn handle_discovery_event(&mut self, event: DiscoveryEvent) {
		if let DiscoveryEvent::CandidateFound(peer) = event {
			self.known_peers
				.insert(peer.device_id.clone(), peer.clone());
			// F4：记下"我们真的在这一刻看到了它"——这是设备页
			// `last_seen_ts_ms` 在没有会话时的唯一真实来源。
			self.known_peer_last_seen_ms
				.insert(peer.device_id.clone(), now_ms());

			if self.config.device_id >= peer.device_id {
				return;
			}
			if self
				.sessions
				.iter()
				.any(|s| s.device_id() == peer.device_id)
			{
				return;
			}
			if self.pending_dials.contains(&peer.device_id) {
				return;
			}

			// 如果收到 mDNS 发现信号，即使在退避期，也认为是一个“值得重试”的新时机。
			// 我们不清除 fail_count（如果这次又失败了，下次惩罚会更重），
			// 但我们允许 bypass 这一次的时间检查。
			if let Some(state) = self.backoff_map.get_mut(&peer.device_id) {
				if now_ms() < state.next_retry_ts {
					println!("[Net] ⚡️ Discovery signal received for {}. Bypassing backoff wait (was waiting until {}).",
                                 peer.device_id, state.next_retry_ts);
					// 不 return，直接往下走去 perform_dial
				}
			}

			self.perform_dial(peer);
		}
	}
}
