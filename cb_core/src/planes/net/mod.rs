// cb_core/src/planes/net/mod.rs
//
// 网络执行体宿主（§4.4.2 / §4.3.1）。本模块是网络侧唯一的执行体宿主：
// - 唯一拥有 QUIC endpoints（`Transport`）与 mDNS（`DiscoveryService`），二者都是
//   `NetManager` 的私有字段，只在 `cb-net-manager` 线程里访问；
// - 对外（crate 内）只暴露命令面 `NetCmd`、跨重建稳定的 `NetHandle` 与健康快照
//   `NetHealth`（`NetManager::health` / `NetHandle::health`）；
// - `NetManager` 结构体**定义在本模块**：Rust 字段私有性以定义模块为界，定义在
//   `planes::net` 才能让 `dial`/`maintenance`/`run`/`supervisor::plane` 等同级或
//   下级子模块的 `impl NetManager` 直接读写字段。
// - F1：`NetManager` 不再是“一次生命周期”的执行体——端点死亡后由
//   [`supervisor::NetSupervisor`]（`supervisor/mod.rs`）重建整个平面（新 Transport
//   + 新 mDNS + 新会话），命令面 [`NetHandle`] 跨重建稳定。
//
// 顶层 `crate::net` 是这些符号（`NetCmd` / `NetHandle` / `NetManager`）的固定路径
// 出口（见 `net.rs`），实现只在本模块。
//
// 调参归属：本模块的 `limits.rs` 只保存**网络侧本地**并发/超时
// （worker 数、入站会话上限、拨号超时等），属于 §4.4.6 的“本地并发预算”；
// §4.4.6 的**线上常量**唯一出处仍是 `proto/limits.rs`（后续任务收敛），
// transport/tuning.rs 只放 QUIC 传输调参 —— 三层不要互相搬。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tokio::sync::mpsc;

use crate::discovery::{DiscoveryEvent, DiscoveryService, PeerCandidate};
use crate::logs::LogSink;
use crate::planes::store::StoreHandle;
use crate::session::SessionHandle;
use crate::store::StoreReader;
use crate::transport::Transport;

use data_link::DataPool;
use dial::{BackoffState, DialOutcome};

mod broadcast;
mod cmd;
mod data_link;
mod dial;
mod host;
mod limits;
mod maintenance;
mod run;
mod supervisor;

pub use cmd::NetCmd;
pub use host::NetHealth;
pub use supervisor::NetHandle;
pub(crate) use supervisor::NetSupervisorStatus;
pub(crate) use supervisor::{spawn_net_supervisor, NetRestartPolicy, PlaneDeps};

/// 入站数据连接：`(数据端点槽位, 已完成的 QUIC 连接)`。
type AcceptedDataConnection = (usize, crate::transport::Connection);

/// 网络层管理器（执行体宿主；见模块文档）。
pub struct NetManager {
	config: crate::api::CoreConfig,
	transport: Arc<Transport>,
	discovery: DiscoveryService,
	store: StoreHandle,
	/// 查询只读连接池：只用于**非授权**的信息性读取（`list_peers` 展示、
	/// `EnsureContentCached` 的路由/体积估算）。写连接仍负责所有授权与写操作。
	store_reader: Arc<StoreReader>,
	log_sink: LogSink,
	sessions: Vec<SessionHandle>,
	/// F4.1：本端 accept 到的控制会话（`sessions` 的子集，仅用于计数与上限
	/// 判定；`sessions` 还包含本端主动拨号的连接）。保存 handle 的 clone 是为了
	/// 在 `maintain_sessions` 中按同一套存活判定回收。
	inbound_control_sessions: Vec<SessionHandle>,
	/// F4.1：入站控制会话上限（`CB_MAX_CONTROL_SESSIONS`，默认 64）。
	max_inbound_control_sessions: usize,

	// 正在拨号中的集合 (防止并发拨号)
	pending_dials: HashSet<String>,

	// 退避记录: device_id -> (失败次数, 下次重试的最早时间戳)
	backoff_map: HashMap<String, BackoffState>,
	known_peers: HashMap<String, PeerCandidate>,
	/// F4（体验债）：每个地址簿条目**最近一次被观测到**的本机时刻（Unix ms）。
	///
	/// 只在 `handle_discovery_event` 里写入（发现层是"它还活着"的唯一来源），
	/// 供 `get_peers_info` 报真实的 `last_seen_ts_ms`——没有会话的 peer 不该拿
	/// `now_ms()` 冒充"刚刚见过"。与 `known_peers` 同属一次平面的状态：
	/// F1 重建时随新平面一起重置（旧地址快照本来就作废）。
	known_peer_last_seen_ms: HashMap<String, i64>,
	cas: crate::cas::Cas,
	// 注意：命令**接收端**不在 `NetManager` 里。它由监督器持有并跨重建复用
	// （`run(&mut self, cmd_rx)`）——否则每次重建都会换一条 channel，Core 侧
	// 持有的 `NetHandle` 会永久失效。
	discovery_rx: mpsc::Receiver<DiscoveryEvent>,
	/// 拨号任务结果回传通道。拨号在独立 `tokio::spawn` 中执行，
	/// 主循环只在这里收取结果，绝不在 `connect` 上阻塞。
	dial_tx: mpsc::Sender<DialOutcome>,
	dial_rx: mpsc::Receiver<DialOutcome>,
	event_sink: Arc<dyn crate::api::CoreEventSink>,
	/// §4.4.1 I5：网络执行体的异步任务归属（字段在这里创建；spawn 点分布在各执行体）。
	tasks: crate::runtime::CoreTasks,
	/// F1：跨重建共享的监督器状态（`NetManager::health` 用它补重建次数/原因）。
	supervisor_status: Arc<NetSupervisorStatus>,

	// --- C1（ADR-002 §4.3）：多数据端点 / 每 peer 数据连接池 ---
	/// 每 peer 数据连接池（拨号侧/拉取发起侧使用；被 dial 的发送方由各自
	/// endpoint 承担负载，连接在建立时即绑定到某个数据 Endpoint）。
	data_pool: Arc<DataPool>,
	/// 本端**入站**数据会话（其他 peer 拨到我们的数据端口）。与控制会话分开
	/// 维护：它们不参与 `list_peers`、不广播元数据、不发 PEER_ONLINE/OFFLINE。
	data_sessions: Vec<SessionHandle>,
	/// 控制端点的 accept loop 汇总到这里（B4 / N3）：accept 与完整握手都在独立
	/// 任务里驱动，主循环只 `select!` 这个 channel —— 别的分支先就绪时不会取消
	/// 未完成的 accept、也就不会吞掉半开连接。channel 关闭 = 端点不可恢复。
	control_accept_rx: mpsc::Receiver<crate::transport::Connection>,
	/// 各数据 endpoint 的 accept loop 汇总到这里，由主循环 spawn 数据会话。
	data_accept_rx: mpsc::Receiver<AcceptedDataConnection>,
	/// 本端实际绑定的数据端口（通告给对端；空 = 只有控制连接）。
	local_data_ports: Vec<u16>,
	/// 控制连接 server 端按接受顺序轮转数据端口用的计数器。
	next_data_port_rotation: usize,
}
