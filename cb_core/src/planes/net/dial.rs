// cb_core/src/planes/net/dial.rs
//
// 从 `cb_core/src/net/` 整体迁入 `planes::net`（纯移动，零行为变更）。
//
// 机械拆分：拨号超时 / 结果、退避状态与拨号结果处理。原样搬自 `net.rs`。

use std::time::Duration;

use super::NetManager;

use crate::discovery::PeerCandidate;
use crate::session::{SessionActor, SessionKind, SessionRole};
use crate::util::now_ms;

/// 拨号超时（详见 `perform_dial` 与 `NetSupervisor`（`planes/net/supervisor`）的说明）。
///
/// quinn 的 `Endpoint::connect` 返回的 `Connecting` 没有应用层超时，实际由
/// TransportConfig 的 idle timeout 兜底：本项目只给 server 配置了 10 s，
/// 客户端 `ClientConfig` 未设置 `max_idle_timeout`，因此走 quinn 默认（约 30 s）。
/// 对防火墙丢包地址拨号时必须显式超时：不设的话单线程 runtime 最多会挂住 30 s，
/// accept / mDNS 发现 / 心跳全部停摆。这里显式限制为 3 s：局域网内
/// QUIC 握手（TLS 1.3）正常在 100 ms 量级，3 s 已留足重传余量；超时即认为
/// 链路不可达，放弃该地址并由主循环写入退避表（见 `handle_dial_outcome`），
/// 等退避到期或下一次 discovery 信号再重试。
const DIAL_TIMEOUT: Duration = Duration::from_secs(3);

/// 后台拨号任务完成后回传的结果。
pub(super) enum DialOutcome {
	/// 某个地址拨号成功，携带已建立的 QUIC 连接
	Connected {
		device_id: String,
		addr: std::net::SocketAddr,
		conn: crate::transport::Connection,
	},
	/// 所有候选地址都失败/超时
	Failed {
		device_id: String,
		last_error: Option<String>,
	},
}

/// 管理退避状态的结构体
pub(super) struct BackoffState {
	pub(super) fail_count: u32,
	pub(super) next_retry_ts: i64,
}

impl NetManager {
	/// 发起一次拨号。
	///
	/// 本函数只做地址过滤与“登记”，真正的 `connect` 放在独立 `tokio::spawn`
	/// 任务中执行，结果通过 `dial_tx` 回传给主循环（见 `handle_dial_outcome`）。
	/// 这样即使目标地址被防火墙丢包、拨号要等到 3 s 超时，accept / mDNS 发现 /
	/// 心跳 tick 也不会被阻塞——这正是旧单线程实现的 P1 缺陷之一。
	pub(super) fn perform_dial(&mut self, peer: PeerCandidate) {
		// 1. 获取本机 Socket 的“血统”
		let i_am_v4 = self.transport.is_ipv4();

		// 2. 智能过滤：只保留跟我血统一致的地址。
		//    这里直接解构 PeerCandidate，把字段 move 进来（device_id 随任务一起
		//    移动），避免为了一次拨号复制整份候选信息。
		let PeerCandidate {
			device_id, addrs, ..
		} = peer;

		// 2a. S1（P0，拨号侧防线）：绝不向自己的 `device_id` 拨号。
		//
		// `handle_discovery_event` 已经用 `config.device_id >= peer.device_id` 的
		// 字典序规则跳过自身，但那是"谁拨谁"的负载均衡/防双拨规则，不是安全边界：
		// ① 它先把自身写进 `known_peers` 再比较；② 退避重试正是从 `known_peers` 取
		// 候选。一旦某条路径绕开该比较，本机会与自己握手 —— 服务端收到的 Hello
		// 会自称本机 device_id，正是 S1 那条"冒充本机 → 远程删本机条目"的攻击链。
		// 会话侧已在 Hello 入口显式拒绝（`reject_invalid_hello_device`），这里再加
		// 一道：不该发生的连接连拨都不拨。
		if device_id == self.config.device_id {
			self.log_sink.log_warn(
				"Network",
				&format!(
					"Refusing to dial self: device_id equals local device id (candidate_addrs={})",
					addrs.len()
				),
				Some(&format!(
					"拒绝拨号到本机：目标设备ID与本机相同（候选地址数={}）",
					addrs.len()
				)),
			);
			return;
		}

		let valid_addrs: Vec<std::net::SocketAddr> = addrs
			.into_iter()
			.filter_map(|s| s.parse().ok())
			.filter(|addr: &std::net::SocketAddr| {
				// 如果我是 v4，我只要 v4；如果我是 v6，我只要 v6
				addr.is_ipv4() == i_am_v4
			})
			.collect();

		// 3. 如果 mDNS 这次只发了不匹配的地址（比如我是v4，对方只发了v6）
		// 直接忽略，不要报错，不要 Backoff，静静等待下一波更新
		if valid_addrs.is_empty() {
			return;
		}

		println!(
			"[Net] Initiating connection to {device_id} (Compatible Addrs: {valid_addrs:?})..."
		);
		// 先占位，防止同一 peer 在拨号任务未完成期间被重复拨号
		self.pending_dials.insert(device_id.clone());

		let transport = self.transport.clone();
		let dial_tx = self.dial_tx.clone();

		self.tasks.spawn(async move {
			let mut last_error = None;

			// 4. 【修改】只遍历有效的 valid_addrs；每个地址最多等 DIAL_TIMEOUT
			for addr in valid_addrs {
				let addr_text = addr.to_string();
				match tokio::time::timeout(DIAL_TIMEOUT, transport.connect(&addr_text)).await {
					// 注意：quinn connect 接受 &str 或 SocketAddr
					Ok(Ok(conn)) => {
						let _ = dial_tx
							.send(DialOutcome::Connected {
								device_id,
								addr,
								conn,
							})
							.await;
						return;
					}
					Ok(Err(e)) => {
						println!("[Net] Failed to connect to {addr}: {e}");
						last_error = Some(format!("{addr}: {e}"));
					}
					Err(_) => {
						// 超时：放弃该地址。等所有地址都处理完后回传 Failed，
						// 由主循环写入退避表（失败路径见 handle_dial_outcome）。
						println!(
							"[Net] Connect to {addr} timed out after {}s",
							DIAL_TIMEOUT.as_secs()
						);
						last_error = Some(format!(
							"{addr}: dial timeout after {}s",
							DIAL_TIMEOUT.as_secs()
						));
					}
				}
			}

			let _ = dial_tx
				.send(DialOutcome::Failed {
					device_id,
					last_error,
				})
				.await;
		});
	}

	/// 处理后台拨号任务的结果。
	///
	/// 成功：创建客户端会话（只有第一个连通的地址生效，其余地址的拨号结果被丢弃）。
	/// 失败/超时：移出 pending_dials 并写入退避表（指数退避，1s/2s/4s… 上限 64s），
	/// 之后要么由退避到期重试，要么由新的 discovery 信号提前触发。
	pub(super) fn handle_dial_outcome(&mut self, outcome: DialOutcome) {
		match outcome {
			DialOutcome::Connected {
				device_id,
				addr,
				conn,
			} => {
				println!("[Net] Connected to {device_id} at {addr}, spawning client session");
				// C1：拨号侧也按顺序轮转自己通告的 endpoint 列表。很多拓扑里
				// "id 较小的一端拨号"（本仓库 `handle_discovery_event` 就是如此），
				// 此时**发送方**往往正是拨号方；它无法在 Hello 之前知道对端 id，
				// 但可以按拨号顺序轮转，让第 n 个 peer 从第 n % K 个 endpoint 开始。
				let advertised = self.next_advertised_endpoints();
				let handle = SessionActor::spawn_with_sink(
					SessionRole::Client,
					conn,
					self.config.clone(),
					self.event_sink.clone(),
					self.store.clone(),
					self.cas.clone(),
					Some(device_id),
					self.log_sink.clone(),
					SessionKind::Control,
					advertised,
					self.tasks.clone(),
				);
				self.sessions.push(handle);
			}
			DialOutcome::Failed {
				device_id,
				last_error,
			} => {
				self.pending_dials.remove(&device_id);

				let now = now_ms();
				let entry = self
					.backoff_map
					.entry(device_id.clone())
					.or_insert(BackoffState {
						fail_count: 0,
						next_retry_ts: 0,
					});
				entry.fail_count += 1;
				let delay = 2u64.pow(entry.fail_count.min(6));
				entry.next_retry_ts = now + (delay * 1000) as i64;

				println!("[Net] Dial failed for {device_id}. Backoff {delay}s");
				self.log_sink.log_warn(
					"Network",
					&format!(
						"Dial failed for device_id={device_id} (last error: {last_error:?}); retry in {delay}s"
					),
					Some(&format!(
						"拨号失败: 设备ID={device_id}（最后错误: {last_error:?}），{delay} 秒后重试"
					)),
				);
			}
		}
	}
}
