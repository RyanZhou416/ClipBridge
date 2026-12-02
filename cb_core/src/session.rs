// cb_core/src/session.rs

// 会话骨架（§4.4.10）：原 7868 行的单体 `actor.rs` 已按纯移动拆成下面几个模块。
//   - `actor.rs`     会话句柄构造（spawn）、状态迁移、心跳/超时、终态守卫；
//   - `run_loop.rs`  主循环 `run_actor`（骨架 ≤600 行）；
//   - `control.rs`   控制消息唯一鉴权入口与分发 `handle_control_msg`；
//   - `events.rs`    会话层事件出口：只构造类型化 `CoreEvent`（零手拼 JSON）；
//   - `handshake.rs` Hello / OPAQUE / TOFU / 预认证预算；
//   - `meta.rs`      元数据与条目删除的限额/授权判定；
//   - `transfer/`    C1 传输执行体（细拆 state/plan/recv/send/registry/effects）；
//   - `imports.rs`   兄弟模块共享的 `use` 表（re-export，无逻辑）。
//
// 同波次交付的"会话骨架"三件（尚未接线到 `net`，接线规格见 `supervisor.rs`）：
//   - `dial_policy.rs` 拨号决策状态机（地址簿 + 退避 jitter + 熔断）；
//   - `supervisor.rs`  唯一拨号决策点 + `SessionSlot.generation` 世代防线 + 熔断事件；
//   - `shared.rs`      会话共享态的无锁表示（取代 4 个 `Arc<Mutex<..>>`）。
mod actor;
mod admit;
mod control;
mod dial_policy;
mod events;
mod handshake;
mod imports;
mod meta;
mod run_loop;
mod shared;
mod supervisor;
mod transfer;
pub use actor::SessionActor; // 导出 Actor 供 NetManager 使用

// D5-G3：最小测试钩子只需要的三个项，**仅 crate 内可见**（不进 `pub` 面）。
// `session::transfer` 仍是私有 mod；集成测试经 `Core::__test_transfer_finish` 间接驱动，
// 不打开状态机本身（见 `api/mod.rs` 该钩子与 `cb_core/tests/transfer_cancel.rs`）。
pub(crate) use transfer::{effects::SessionTransferEffects, TransferOutcome, TransferRegistry};

use crate::api::PeerConnectionState;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// 会话状态 (文档 2.2.6 + 握手细化)
#[derive(Debug, Clone, PartialEq)]
pub enum SessionState {
	/// 传输层已建立，等待 TLS 握手完成拿到指纹
	TransportReady,
	/// 正在进行应用层握手 (Hello / OPAQUE)
	Handshaking(HandshakeStep),
	/// 账号已验证 (OPAQUE 完成)，正在检查或写入设备指纹
	AccountVerified,
	/// 握手完成，连接健康，可交换数据
	Online,
	/// 连接已关闭
	Terminated,
}

/// 握手子状态
#[derive(Debug, Clone, PartialEq)]
pub enum HandshakeStep {
	SendingHello,
	WaitingForHello,
	WaitingForHelloAck,
	OpaqueStart,    // Client 发 ke1, Server 等 ke1
	OpaqueResponse, // Server 发 ke2, Client 等 ke2
	OpaqueFinish,   // Client 发 ke3, Server 等 ke3
	WaitingAuthOk,  // Client 等 AuthOk
}

/// 会话角色
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionRole {
	Client, // 主动发起连接方
	Server, // 接受连接方
}

/// 会话种类（C1，ADR-002 §4.3）。
///
/// - `Control`：每 peer 唯一的控制会话（控制流 + 元数据 + 心跳 + 小传输）。
///   它是 `NetManager::sessions` / `list_peers` / mDNS 语义里的"这个 peer"。
/// - `Data`：C1 新增的数据连接会话。协议握手/认证与控制会话完全相同，但
///   **不**对外发出 `PEER_ONLINE` / `PEER_OFFLINE` 事件（否则外壳会看到同一
///   设备反复上下线），也不参与元数据广播；它只承载被显式分配过来的传输。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
	Control,
	Data,
}

/// 单条连接的实时负载（供 C1 连接池做"最不忙优先"选择）。
///
/// 只统计**该连接上当前活跃的传输数**（`receivers + senders`），不统计字节数：
/// 字节进度在数据流任务里，跨任务汇总 eprintln 级别的成本不值得；传输数已经
/// 足以把并发传输摊开到不同连接上（任务 C1 第 4 条允许"字节在途 / 活跃传输数"
/// 二选一，这里选后者并在文档中固定语义）。
#[derive(Debug, Default)]
pub struct TransferLoad {
	active: AtomicUsize,
}

impl TransferLoad {
	pub fn active(&self) -> usize {
		self.active.load(Ordering::Relaxed)
	}

	/// 由 `SessionActor` 在每次状态推进后写入最新计数。
	pub(crate) fn store(&self, value: usize) {
		self.active.store(value, Ordering::Relaxed);
	}
}

/// 发送给 Session Actor 的命令
///
/// # §4.4.5 双 lane 分流表
///
/// 会话命令按「丢了会不会出错」分成两条有界队列；**分流点在
/// [`SessionHandle`] 的三个投递原语上，不在这个枚举上** —— 枚举只描述命令，
/// 走哪条 lane 由下面的表决定（这也是 arch 门禁的输入）。
///
/// | 命令 | lane | 投递原语 | 理由 |
/// |---|---|---|---|
/// | `Shutdown` | ctrl | [`SessionHandle::shutdown`]（`send().await`） / 批量回收用 [`SessionHandle::try_send_ctrl`] | 停机指令绝不能被"队列满"吞掉；单个目标必须可靠送达 |
/// | `CancelTransfer` | ctrl | 单目标 `send_ctrl`；广播轮询用 `try_send_ctrl` | §4.4.5 明列"取消不可丢"：丢了会让传输一直占着槽位/permit |
/// | `RequestTransfer` / `RequestTransferWithId` | ctrl | `send_ctrl`（内部就是 `ctrl_tx.send().await`） | 携带 `oneshot::reply`（= Response 语义）：丢弃会让调用方永久挂在 reply 上 |
/// | `SendMeta` | meta | [`SessionHandle::try_send_meta`] | 元数据广播可丢/可重试（§4.4.5）；满了发 `BACKPRESSURE` 事件而不是阻塞所有 peer |
/// | `SendDelete` | meta | `try_send_meta` | 与 `SendMeta` 同属"广播族"：多会话扇出不能因为一个慢会话阻塞 NetManager 主循环；丢弃时同样发 `BACKPRESSURE`（可见，不静默） |
///
/// 容量：ctrl [`CTRL_LANE_CAPACITY`] = 8（少而必须送达），meta
/// [`META_LANE_CAPACITY`] = 32（允许突发，满了可丢）。
///
/// 为什么不把 lane 编码进枚举：同一条命令在不同调用点可能需要不同策略（例如
/// `CancelTransfer` 单目标要可靠、广播轮询要非阻塞），策略属于**调用点**，
/// 不属于命令本身。把策略塞进枚举会让 actor 端出现"同一变体两种语义"。
#[derive(Debug)]
pub enum SessionCmd {
	/// 发送元数据
	SendMeta(Box<crate::model::ItemMeta>),
	/// 关闭会话
	Shutdown,
	/// 请求向对端拉取文件 (B 端发起)，`transfer_id` 由 actor 内部生成。
	///
	/// 注意：这个 id 与 `cb_ensure_content_cached` 在边界生成的 id 对不上
	/// （§4.5.6 使用约束 3）。现存唯一投递方是 `planes/net/run` 的
	/// `try_send_transfer_request`；新代码必须用 [`SessionCmd::RequestTransferWithId`]。
	RequestTransfer {
		item_id: String,
		file_id: Option<String>,
		reply_tx: tokio::sync::oneshot::Sender<anyhow::Result<String>>, // 返回 transfer_id
	},
	/// 请求向对端拉取文件，`transfer_id` 由**调用边界生成并传入**（§4.5.1 / §4.5.6）。
	///
	/// 约定：`cb_ensure_content_cached` 在边界生成 `transfer_id` 并**立即返回**，
	/// 事件 `CONTENT_CACHED.transfer_id` 必须与返回值是同一个字符串。因此 actor
	/// 不得自己生成 id —— 它只负责把传入值填进 `ContentGet.msg_id` 并回传。
	RequestTransferWithId {
		item_id: String,
		file_id: Option<String>,
		transfer_id: String,
		/// 回传同一个 `transfer_id`（成功）或错误原因。
		reply_tx: tokio::sync::oneshot::Sender<anyhow::Result<String>>,
	},
	/// 取消本地发起的传输 (B 端取消)
	CancelTransfer { transfer_id: String },
	/// 发送删除：向对端发送 ItemDelete
	SendDelete { item_id: String },
}

/// §4.4.5：控制 lane 容量。少而必须送达（Shutdown / Cancel / 带 reply 的请求）。
pub const CTRL_LANE_CAPACITY: usize = 8;

/// §4.4.5：元数据 lane 容量。允许突发；满了 `try_send` 失败并发 `BACKPRESSURE`。
pub const META_LANE_CAPACITY: usize = 32;

/// Session 对外暴露的句柄 (线程安全)
#[derive(Clone, Debug)]
pub struct SessionHandle {
	/// 初始 ID (pending_xxx)
	pub initial_id: String,
	/// 真实的对端设备 ID (握手成功后更新)
	pub peer_id: Arc<Mutex<Option<String>>>,
	/// 会话状态
	pub state: Arc<Mutex<SessionState>>,

	/// §4.4.5 控制 lane：**不可丢**。容量 [`CTRL_LANE_CAPACITY`]。
	///
	/// 投递请走 [`SessionHandle::send_ctrl`]（`send().await`）或
	/// [`SessionHandle::try_send_ctrl`]（扇出/维护路径的显式 best-effort）。
	pub ctrl_tx: mpsc::Sender<SessionCmd>,

	/// §4.4.5 元数据 lane：**可丢/可重试**。容量 [`META_LANE_CAPACITY`]。
	///
	/// 投递请走 [`SessionHandle::try_send_meta`]（满了由调用方发 `BACKPRESSURE`）。
	pub meta_tx: mpsc::Sender<SessionCmd>,

	/// 会话种类（控制 / 数据）。
	pub kind: SessionKind,
	/// 对端地址（握手前即可用；数据连接池用其中的 IP 拼出对端数据端口）。
	///
	/// 注意：这是 QUIC 连接的 `remote_address()`，端口是对端的**临时源端口**
	/// （控制连接时不是对方监听端口）。C1 只用它的 IP 部分，数据端口来自
	/// Hello/HelloAck 的 `data_ports` 通告。
	pub remote_addr: Option<SocketAddr>,
	/// 对端在 Hello/HelloAck 中通告的数据端口（按对方给出的顺序）。
	pub peer_data_ports: Arc<Mutex<Vec<u16>>>,
	/// F4（体验债）：对端在 Hello/HelloAck 中通告的**展示名**（已过白名单）。
	///
	/// 纯展示字段：`NetManager::get_peers_info` 的 `device_name` 与
	/// `PEER_ONLINE.name` 都从这里读；`None` = 对端没给或给的名字非法。
	pub peer_name: Arc<Mutex<Option<String>>>,
	/// 本连接当前活跃传输数（见 [`TransferLoad`]）。
	pub load: Arc<TransferLoad>,
}

impl SessionHandle {
	/// 获取当前最好的设备标识
	pub fn device_id(&self) -> String {
		let lock = self.peer_id.lock().unwrap();
		// 如果有握手后的真实 ID，用真实的；否则用初始的
		lock.clone().unwrap_or_else(|| self.initial_id.clone())
	}

	pub fn is_online(&self) -> bool {
		let s = self.state.lock().unwrap();
		matches!(*s, SessionState::Online)
	}

	pub fn is_finished(&self) -> bool {
		let s = self.state.lock().unwrap();
		matches!(*s, SessionState::Terminated)
	}

	/// 对端通告的数据端口快照。
	pub fn peer_data_ports(&self) -> Vec<u16> {
		self.peer_data_ports.lock().unwrap().clone()
	}

	/// F4：对端通告的展示名（已过白名单；`None` = 未知）。
	pub fn peer_device_name(&self) -> Option<String> {
		self.peer_name.lock().unwrap().clone()
	}

	/// 映射内部状态到外部 API 状态
	pub fn public_state(&self) -> PeerConnectionState {
		let s = self.state.lock().unwrap().clone();
		match s {
			SessionState::TransportReady => PeerConnectionState::TransportReady,

			SessionState::Handshaking(_) => PeerConnectionState::AccountVerifying,

			SessionState::AccountVerified => PeerConnectionState::AccountVerified,
			SessionState::Online => PeerConnectionState::Online,

			// actor 结束了，按文档对外是 Offline（是否 Backoff 由 NetManager 决定）
			SessionState::Terminated => PeerConnectionState::Offline,
		}
	}

	/// 控制 lane 投递（**永不丢**，§4.4.5）：队列满时等待，直到 actor 取走。
	///
	/// 返回 `false` 只表示 actor 已经结束（接收端关闭）—— 此时命令无处可去，
	/// 调用方应把会话当已死处理。
	pub async fn send_ctrl(&self, cmd: SessionCmd) -> bool {
		self.ctrl_tx.send(cmd).await.is_ok()
	}

	/// 控制 lane 的**非阻塞**投递：只用于扇出/维护回收这类"对每个会话都试一次"
	/// 的路径 —— 那里阻塞任一慢会话会拖住整个 NetManager 主循环。
	///
	/// 返回 `false` 表示队列满或 actor 已结束（调用方负责记日志）。
	pub fn try_send_ctrl(&self, cmd: SessionCmd) -> bool {
		self.ctrl_tx.try_send(cmd).is_ok()
	}

	/// 元数据 lane 投递（可丢，§4.4.5）。
	///
	/// 返回 `Err(TrySendError)` 时由调用方决定是否发 `BACKPRESSURE` 事件
	/// （生产路径是 `planes/net/broadcast.rs`：那里同时持有事件 sink）。
	pub fn try_send_meta(
		&self,
		cmd: SessionCmd,
	) -> Result<(), mpsc::error::TrySendError<SessionCmd>> {
		self.meta_tx.try_send(cmd)
	}

	/// 会话是否已结束：两条 lane 的接收端都关了才算（单条关闭只意味着该 lane 无人消费）。
	pub fn is_closed(&self) -> bool {
		self.ctrl_tx.is_closed() && self.meta_tx.is_closed()
	}

	/// 关停会话（控制 lane，`send().await` 永不丢）。
	pub async fn shutdown(&self) -> bool {
		self.send_ctrl(SessionCmd::Shutdown).await
	}

	/// 仅测试使用：构造一个最小可用句柄（不启动 actor、不持有连接）。
	#[cfg(test)]
	pub(crate) fn for_test(device_id: &str) -> Self {
		let (ctrl_tx, ctrl_rx) = mpsc::channel(CTRL_LANE_CAPACITY);
		let (meta_tx, meta_rx) = mpsc::channel(META_LANE_CAPACITY);
		// 保留接收端存活，否则 `*.is_closed()` 会立即为 true，
		// 连接池会把测试句柄当成死连接。测试里泄漏两个有界 channel 无关紧要。
		std::mem::forget(ctrl_rx);
		std::mem::forget(meta_rx);
		Self {
			initial_id: device_id.to_string(),
			peer_id: Arc::new(Mutex::new(Some(device_id.to_string()))),
			state: Arc::new(Mutex::new(SessionState::Online)),
			ctrl_tx,
			meta_tx,
			kind: SessionKind::Data,
			remote_addr: None,
			peer_data_ports: Arc::new(Mutex::new(Vec::new())),
			peer_name: Arc::new(Mutex::new(None)),
			load: Arc::new(TransferLoad::default()),
		}
	}
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod transfer_load_tests {
	use super::TransferLoad;

	#[test]
	fn transfer_load_tracks_active_count() {
		let load = TransferLoad::default();
		assert_eq!(load.active(), 0);
		load.store(3);
		assert_eq!(load.active(), 3);
		load.store(0);
		assert_eq!(load.active(), 0);
	}
}
