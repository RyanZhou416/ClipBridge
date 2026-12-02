// cb_core/src/session/actor.rs
//
// 机械拆分（纯移动，零行为变更）：原 7868 行的单体 `actor.rs` 按 §4.4.10 会话骨架拆成
//   - `actor.rs`     主循环、命令分发、状态迁移、心跳/超时、终态守卫（本文件）；
//   - `handshake.rs` Hello / OPAQUE / TOFU / 预认证预算；
//   - `meta.rs`      元数据与条目删除的限额/授权判定、元数据事件；
//   - `transfer/`    C1 传输执行体（细拆为 state/plan/recv/send/registry）。
//
// 为了跨文件访问，原先的私有项/字段/方法统一放宽到 `pub(crate)`（不扩大 crate 外的公开面）。

use super::imports::*;
use crate::session::transfer::TransferRegistry;

pub(crate) use super::handshake::{
	ctrl_is_pre_auth_allowed, ctrl_msg_kind, ensure_handshake_step, finish_client_auth_ok,
	handshake_timeout_from_env, pre_auth_deadline_decision, sanitize_hello_device_name,
	tofu_check_and_pin, PeerIdentity, PreAuthDeadline,
};
pub(crate) use super::meta::{item_delete_owner_allowed, ItemDeleteDecision};
pub(crate) use super::transfer::{
	spawn_payload_accept_loop, PayloadEvent, PayloadOpened, PendingPayload, ReceiverDone,
	ReceiverState, SenderState, TaskAbortGuard, UploadMsg, MAX_PAYLOAD_STREAMS_PER_SESSION,
};

pub(crate) const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);

pub(crate) const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(6);

/// 会话终止守护 (RAII)：保证 `state_ref` 在所有退出路径上都落到 `Terminated`。
///
/// `run_actor` 里 `conn.open_bi().await?` / `start_handshake().await?` 等早期 `?`
/// 返回、以及任务 panic，都不会执行末尾的状态赋值。若状态停在 TransportReady /
/// Handshaking，`NetManager::maintain_sessions` 就永远不会回收该句柄，
/// `handle_discovery_event` 也会一直认为该设备已有会话而拒绝重连 ——
/// 一次失败的首次连接会永久废掉这个对端，直到应用重启。这里用 Drop 兜底。
pub(crate) struct TerminatedGuard {
	pub(crate) state_ref: Arc<Mutex<SessionState>>,
}

impl TerminatedGuard {
	pub(crate) fn new(state_ref: Arc<Mutex<SessionState>>) -> Self {
		Self { state_ref }
	}
}

impl Drop for TerminatedGuard {
	fn drop(&mut self) {
		// Drop 里不能 panic：毒化的锁也要拿回内部值继续写，
		// 否则 panic=unwind 下会直接 abort 进程。
		let mut guard = match self.state_ref.lock() {
			Ok(guard) => guard,
			Err(poisoned) => poisoned.into_inner(),
		};
		*guard = SessionState::Terminated;
	}
}

/// S2：控制帧写出的失败分类。
///
/// 必须把「写超时」与「底层错误」分开：超时是**对端不读控制流**的唯一证据，
/// 日志里要明确写出来，否则排障时会被误当成普通的连接错误。
#[derive(Debug)]
pub(crate) enum CtrlWriteFailure {
	/// 写预算内没有把整帧交给传输层（对端不读流 / 链路黑洞）。
	Timeout { deadline: Duration },
	/// 底层连接 / 编解码错误。
	Transport(String),
}

impl CtrlWriteFailure {
	/// 统一日志出口（英文 + 中文 + 机器码），由 [`SessionActor::send_ctrl`] 在
	/// 返回 Err 之前调用：写超时必须在日志里写明是"写超时"，而不是含糊的
	/// "send failed"。
	pub(crate) fn log(&self, log_sink: &crate::logs::LogSink, kind: &str, device_id: &str) {
		match self {
			Self::Timeout { deadline } => log_sink.log_error(
				"Session",
				&format!(
					"Control frame WRITE TIMEOUT after {deadline:?}: msg={kind}, device_id={device_id}; \
					 terminating session (peer is not reading the control stream)"
				),
				Some(&format!(
					"控制面写入超时（{deadline:?}），终止会话: 消息={kind}，设备ID={device_id}（对端未读取控制流）"
				)),
				Some("CTRL_WRITE_TIMEOUT"),
			),
			Self::Transport(error) => log_sink.log_error(
				"Session",
				&format!(
					"Control frame write failed: msg={kind}, device_id={device_id}, error={error}"
				),
				Some(&format!(
					"控制面写入失败: 消息={kind}，设备ID={device_id}，错误={error}"
				)),
				Some("CTRL_WRITE_FAILED"),
			),
		}
	}
}

impl std::fmt::Display for CtrlWriteFailure {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		match self {
			Self::Timeout { deadline } => write!(
				f,
				"Control frame write timeout after {deadline:?} \
				 (peer is not reading the control stream); terminating session"
			),
			Self::Transport(error) => write!(f, "Failed to send CtrlMsg: {error}"),
		}
	}
}

impl std::error::Error for CtrlWriteFailure {}

/// S2：把一帧控制消息写进 `sink`，最多等 `deadline`（`None` = 无界，仅排障）。
///
/// 单独抽成泛型函数有两个目的：
/// 1. 写预算的唯一收口 —— 所有控制帧都从这里出去，不会有人忘记加超时；
/// 2. **不建立 QUIC 连接**也能回归"对端不读流 → 写超时 → 返回 Err"这条 P0 路径：
///    测试喂一个 `poll_ready` 永远 `Pending` 的 Sink 即可。
///
/// 契约：返回 Err（尤其 `Timeout`）后**调用方必须结束会话**，不得在这条流上继续
/// 写 —— 超时是 `.await` 被取消，帧可能已经写出前半截，继续写只会把后续帧接在
/// 半帧后面。
pub(crate) async fn write_ctrl_frame<S>(
	sink: &mut S,
	msg: CtrlMsg,
	deadline: Option<Duration>,
) -> std::result::Result<(), CtrlWriteFailure>
where
	S: futures::Sink<CBFrame> + Unpin,
	S::Error: std::fmt::Display,
{
	let frame = CBFrame::Control(Box::new(msg));
	let Some(deadline) = deadline else {
		// `CB_CTRL_WRITE_TIMEOUT_MS=0`：显式回到旧的无界语义（仅排障）。
		return sink
			.send(frame)
			.await
			.map_err(|error| CtrlWriteFailure::Transport(error.to_string()));
	};
	match tokio::time::timeout(deadline, sink.send(frame)).await {
		Ok(Ok(())) => Ok(()),
		Ok(Err(error)) => Err(CtrlWriteFailure::Transport(error.to_string())),
		Err(_elapsed) => Err(CtrlWriteFailure::Timeout { deadline }),
	}
}

pub struct SessionActor {
	pub(crate) role: SessionRole,
	pub(crate) writer: FramedWrite<SendStream, CBFrameCodec>,
	/// S2：控制面写已经超时/失败过一次后置位 —— 之后所有 `send_ctrl` 立即返回
	/// Err，不再各消耗一份写预算。一次写失败就足以说明对端不读控制流（或连接
	/// 已坏）；若还允许"忽略错误继续发"，`let _ = send_ctrl(..)` 的调用点会让
	/// 同一个死会话继续按 5s/帧 的节奏占住入站控制槽位。
	pub(crate) ctrl_write_failed: bool,
	pub(crate) reader: FramedRead<RecvStream, CBFrameCodec>,
	pub(crate) config: Arc<CoreConfig>,
	pub(crate) sink: Arc<dyn CoreEventSink>,
	pub(crate) state_ref: Arc<Mutex<SessionState>>,
	pub(crate) peer_id_ref: Arc<Mutex<Option<String>>>,
	pub(crate) state: SessionState,
	/// 对端设备 ID 的“待验证 / 已认证”状态机。未认证的 Hello/HelloAck ID
	/// 只进入 `pending`，OPAQUE + TOFU 成功后才 `commit` 并同步到句柄。
	pub(crate) peer_identity: PeerIdentity,
	pub(crate) remote_fingerprint: String,
	pub(crate) last_active_at: i64,
	/// 会话创建时固定的预认证时钟起点（F4.2）。任何帧都不能刷新它。
	pub(crate) auth_started_at: i64,
	/// 预认证握手截止时间（`CB_HANDSHAKE_TIMEOUT_SECS`，默认 10 s）。
	pub(crate) handshake_timeout: Duration,
	// 命令接收端**不在结构体里**：`run_actor`（`session/run_loop.rs`）用局部变量
	// 同时持有 §4.4.5 的两条 lane（`ctrl_rx` / `meta_rx`），这样 `select!` 里只有
	// 字段级借用，不会与 `actor.reader.next()` 的 `&mut self.reader` 冲突。
	// 双 lane 的消费逻辑见 `run_loop.rs::next_lane_cmd`。
	/// §4.4.2：core.db 单写者执行体的命令面句柄（写连接只存在于 cb-store 线程）。
	/// 授权读（TOFU/出站准入/入站准入/内容准入/peer_rule/item_mime）也必须走它。
	pub(crate) store: crate::planes::store::StoreHandle,
	/// 查询只读连接池：只用于**非授权**的信息性读取（例如 `CONTENT_CACHED`
	/// 事件里的展示性 MIME）。授权判定/写操作一律留在 `store` 的写连接上。
	pub(crate) store_reader: Arc<StoreReader>,
	pub(crate) log_sink: crate::logs::LogSink,
	pub(crate) opaque_client_state: Option<CbClientLoginState>,
	pub(crate) opaque_server_state: Option<CbServerLoginState>,
	pub(crate) receivers: HashMap<String, ReceiverState>,
	pub(crate) senders: HashMap<String, SenderState>,
	pub(crate) cas: crate::cas::Cas,
	pub(crate) upload_tx: mpsc::Sender<UploadMsg>,
	/// 最终化任务 → actor 的完成事件通道（ContentEnd 不再在 actor 主循环里等待）。
	pub(crate) receiver_done_tx: mpsc::Sender<ReceiverDone>,
	/// 会话的 QUIC 连接。发送端用它 `open_bi()` 开每传输数据流；
	/// 接收端由独立的 accept loop 用它 `accept_bi()`。
	pub(crate) conn: Connection,
	/// 接收任务 → actor 的数据流完成/失败事件。
	pub(crate) payload_event_tx: mpsc::Sender<PayloadEvent>,
	/// 已读到头部、还在等 `ContentBegin` 注册的数据流（每个 req_id 最多
	/// `MAX_PAYLOAD_STREAMS_PER_TRANSFER` 条，有宽限上限）。
	pub(crate) pending_payloads: HashMap<String, Vec<PendingPayload>>,
	/// 最近取消的 req_id → 取消时间。用于立即拒绝与取消交叉到达的数据流。
	pub(crate) cancelled_payloads: HashMap<String, i64>,
	/// 会话级出站数据流闸门（[`MAX_PAYLOAD_STREAMS_PER_SESSION`]）。
	///
	/// 与 [`MAX_CONCURRENT_SENDERS`] 是独立维度：一个传输最多 6 条流，但一个
	/// 会话同时活跃的流必须另有上限，否则多个 WAN 探针会瞬间放大调度/内存开销。
	pub(crate) payload_stream_budget: Arc<Semaphore>,
	/// C1：控制会话 / 数据会话。数据会话不对外发 PEER_ONLINE/OFFLINE。
	pub(crate) kind: SessionKind,
	/// C1：本端要通告的数据端口（server 端可能按接受顺序轮转过）。
	pub(crate) local_data_ports: Vec<u16>,
	/// C1：对端通告的数据端口（与 `SessionHandle::peer_data_ports` 共享）。
	pub(crate) peer_data_ports: Arc<Mutex<Vec<u16>>>,
	/// F4：对端 `Hello`/`HelloAck` 通告的展示名（已过白名单；与
	/// `SessionHandle::peer_device_name` 共享，`PEER_ONLINE.name` 从这里读）。
	pub(crate) peer_name: Arc<Mutex<Option<String>>>,
	/// C1：本连接活跃传输数（与 `SessionHandle::load` 共享）。
	pub(crate) load: Arc<TransferLoad>,
	/// §4.4.10：传输生命周期注册表 —— `finish_transfer` 是传输结束的唯一收口。
	pub(crate) transfer_registry: TransferRegistry,
	/// §4.4.1 I5：本会话的异步任务归属（per-session tracker）。
	///
	/// 本会话派生的所有 payload/stream/finalize 任务都登记在这里；会话退出时
	/// 先 `close()`（拒绝新任务）再在 §4.4.9 的 drain-net 预算内 `wait()`，
	/// 保证 owner 退出后不再有遗留的会话子任务。
	pub(crate) tasks: crate::runtime::CoreTasks,
}

impl SessionActor {
	/// 兼容入口：用现有 `LogStore` 构造一个**独占** sink（会启动一条 writer 线程）。
	///
	/// 生产路径（`net.rs`）使用 [`SessionActor::spawn_with_sink`]，让所有会话共享
	/// `Core` 的同一个 writer；这里保留给直接持有 `LogStore` 的调用方/测试。
	/// 本入口没有外部传入的只读池，会按 `config.data_dir` 自建一个（连接惰性
	/// 打开，测试里没有额外成本）。
	#[allow(clippy::too_many_arguments)]
	#[cfg(test)]
	pub(crate) fn spawn(
		role: SessionRole,
		conn: Connection,
		config: CoreConfig,
		sink: Arc<dyn CoreEventSink>,
		store: crate::planes::store::StoreHandle,
		cas: crate::cas::Cas,
		expected_peer_id: Option<String>,
		log_store: Arc<Mutex<crate::logs::LogStore>>,
	) -> SessionHandle {
		Self::spawn_with_sink(
			role,
			conn,
			config,
			sink,
			store,
			cas,
			expected_peer_id,
			crate::logs::LogSink::new(log_store),
			SessionKind::Control,
			Vec::new(),
			crate::runtime::CoreTasks::new(),
		)
	}

	/// 用共享的 [`crate::logs::LogSink`] 启动会话 actor（生产路径）。
	///
	/// `kind` / `local_data_ports` 是 C1 新增：
	/// - 控制会话的数据端口会被通告给对端（server 端由 NetManager 按接受顺序
	///   轮转，让并发 peer 落到不同的数据 endpoint）；
	/// - 数据会话与控制会话走完全相同的 TLS/OPAQUE/TOFU 握手，只是不对外发
	///   `PEER_ONLINE`/`PEER_OFFLINE`，也不参与 `list_peers`。
	///
	/// `store_reader` 是查询只读池：只承载展示/统计类读取；授权与写操作仍用
	/// `store` 的写连接（见各调用点的注释）。
	#[allow(clippy::too_many_arguments)]
	#[allow(clippy::needless_pass_by_value)] // 固定的签名：tracker 按值表达归属，本函数只借用登记 runner
	pub(crate) fn spawn_with_sink(
		role: SessionRole,
		conn: Connection,
		config: CoreConfig,
		sink: Arc<dyn CoreEventSink>,
		store: crate::planes::store::StoreHandle,
		cas: crate::cas::Cas,
		expected_peer_id: Option<String>,
		log_sink: crate::logs::LogSink,
		kind: SessionKind,
		local_data_ports: Vec<u16>,
		tasks: crate::runtime::CoreTasks,
	) -> SessionHandle {
		// 只读池由命令面句柄派生（`session` 不再自建第二份池，§4.4.6）。
		let store_reader = store.reader();
		// §4.4.5 双 lane：控制命令不可丢（容量 8，`send().await`），元数据可丢
		// （容量 32，`try_send`，满 → `BACKPRESSURE`）。分流表见 `SessionCmd` 的文档。
		let (ctrl_tx, ctrl_rx) = mpsc::channel(crate::session::CTRL_LANE_CAPACITY);
		let (meta_tx, meta_rx) = mpsc::channel(crate::session::META_LANE_CAPACITY);
		let state_ref = Arc::new(Mutex::new(SessionState::TransportReady));
		let peer_id_ref = Arc::new(Mutex::new(None));
		let peer_data_ports_ref = Arc::new(Mutex::new(Vec::new()));
		let peer_name_ref = Arc::new(Mutex::new(None));
		let load_ref = Arc::new(TransferLoad::default());
		let remote_addr = conn.remote_address();

		let initial_did = expected_peer_id
			.clone()
			.unwrap_or_else(|| "pending_server".to_string());

		let handle = SessionHandle {
			initial_id: initial_did.clone(),
			peer_id: peer_id_ref.clone(),
			state: state_ref.clone(),
			ctrl_tx,
			meta_tx,
			kind,
			remote_addr: Some(remote_addr),
			peer_data_ports: peer_data_ports_ref.clone(),
			peer_name: peer_name_ref.clone(),
			load: load_ref.clone(),
		};

		// 缺失/空的对端证书视为握手失败：绝不能把 "unknown" 当作指纹写入
		// trusted_peers，否则 TOFU 会永远“验证通过”。此时不启动 Actor，
		// 会话标记为 Terminated（对外 Offline），连接随 conn 一起关闭。
		let fingerprint = match Self::peer_fingerprint(&conn) {
			Ok(fp) => fp,
			Err(e) => {
				eprintln!("[Session] Rejecting session: {e} (fingerprint=unknown, not pinned)");
				*state_ref.lock().unwrap() = SessionState::Terminated;
				return handle;
			}
		};

		let actor_log_id = initial_did.clone();
		let state_ref_clone = state_ref.clone();
		// 单独留一份给 Drop 守护：state_ref_clone 会被 move 进 run_actor。
		let state_ref_for_guard = state_ref.clone();
		let peer_id_ref_clone = peer_id_ref.clone();
		let config_arc = Arc::new(config);

		// §4.4.1 I5：**per-session** 子任务登记表。`tasks` 参数是上层（网络执行体）
		// 的 tracker，只用来跟踪下面这个 runner 任务本身；会话内的 payload/stream
		// 任务必须归到独立的 per-session tracker，否则会话退出时 `close()` 会误关
		// 上层 tracker（进而取消其它会话）。
		let session_tasks = crate::runtime::CoreTasks::new();
		debug_assert!(
			!session_tasks.is_closed(),
			"新建的 per-session tracker 必须处于打开状态"
		);
		let tasks_for_actor = session_tasks.clone();
		let tasks_for_exit = session_tasks.clone();

		// 按值语义：runner 任务归上层（网络执行体）tracker 所有（按值接收是既定签名；
		// 本函数只借用登记 runner，故显式豁免 `needless_pass_by_value`）。
		let _runner = tasks.spawn_named("session-runner", async move {
			// 关键：守护比 run_actor 更早创建、更晚 drop。无论 run_actor 从哪个
			// `?` 提前返回（open_bi / start_handshake 失败）还是任务 panic，
			// 状态最终都会被写成 Terminated，NetManager 才能回收会话并允许重连。
			let _terminated_guard = TerminatedGuard::new(state_ref_for_guard);
			let (upload_tx, upload_rx) = mpsc::channel(32);
			if let Err(e) = Self::run_actor(
				role,
				conn,
				config_arc,
				sink,
				store,
				store_reader,
				cas,
				state_ref_clone,
				peer_id_ref_clone,
				ctrl_rx,
				meta_rx,
				expected_peer_id,
				fingerprint,
				upload_tx,
				upload_rx,
				log_sink,
				kind,
				local_data_ports,
				peer_data_ports_ref,
				peer_name_ref,
				load_ref,
				tasks_for_actor,
			)
			.await
			{
				eprintln!("[Session] Actor {actor_log_id} error: {e:?}");
			}
			// §4.4.1 I5（owner 退出即取消）：先关闭子任务登记表 —— 之后任何
			// 迟到的 `spawn` 都会被立即 abort；再在 §4.4.9 的 drain-net 预算内
			// 等待已登记任务结束。卡住的任务由各自的 `TaskAbortGuard` / 内部
			// 超时兜底，这里**绝不死等**（超时即放弃并记录）。
			tasks_for_exit.close();
			if tokio::time::timeout(
				crate::runtime::budget::SHUTDOWN_DRAIN_NET_DEADLINE,
				tasks_for_exit.wait(),
			)
			.await
			.is_err()
			{
				eprintln!(
					"[Session] Actor {actor_log_id} child tasks did not drain within {:?}",
					crate::runtime::budget::SHUTDOWN_DRAIN_NET_DEADLINE
				);
			}
		});
		handle
	}

	pub(crate) fn update_state(&mut self, new_state: SessionState) {
		let old_state = self.state.clone();
		self.state = new_state.clone();
		{
			let mut s = self.state_ref.lock().unwrap();
			*s = new_state;
		}

		// 记录状态转换（认证前的设备 ID 只用于日志，不对外发布）
		if let Some(device_id) = self.peer_identity.display() {
			self.log_sink.log_info(
				"Session",
				&format!(
					"Session state changed: device_id={device_id}, old_state={old_state:?}, new_state={:?}",
					self.state
				),
				Some(&format!(
					"会话状态已变化: 设备ID={device_id}，旧状态={old_state:?}，新状态={:?}",
					self.state
				)),
			);
		}
	}

	/// OPAQUE + TOFU 成功后调用：把 `peer_identity` 里已认证的 ID 同步到
	/// `SessionHandle::peer_id`（外壳/连接池据此识别“已认证对端”）。
	pub(crate) fn publish_remote_id(&mut self, id: String) {
		let mut lock = self.peer_id_ref.lock().unwrap();
		*lock = Some(id);
	}

	/// C1：把对端通告的数据端口写入与 `SessionHandle` 共享的槽位。
	pub(crate) fn set_peer_data_ports(&mut self, ports: Vec<u16>) {
		let count = ports.len();
		let mut lock = self.peer_data_ports.lock().unwrap();
		*lock = ports;
		drop(lock);
		self.log_sink.log_debug(
			"Session",
			&format!(
				"Peer data endpoints advertised: kind={:?}, count={count}",
				self.kind
			),
			Some(&format!(
				"对端数据端点通告: 会话类型={:?}，数量={count}",
				self.kind
			)),
		);
	}

	// F4：展示名读写见 `handshake/hello.rs`（本文件到 §4.3.4 的 600 行预算）。

	/// 发送一条控制消息。
	///
	/// S2：写有上限（[`crate::runtime::budget::CTRL_WRITE_TIMEOUT`]）。超时即认为
	/// 对端不读控制流，**返回 Err 结束会话**：`run_loop` 的分支体会把 Err 一路传到
	/// `run_actor` 退出 → `Terminated` → `SessionHandle` 被 `maintain_sessions`
	/// 回收，64 个入站控制槽位里的这一个才真正释放。
	///
	/// 不在这里 `spawn` 一个后台写任务：那会改变控制帧的写出顺序（同一流上的
	/// 帧序是协议契约），也会让"写失败"不再与"会话结束"同步。
	pub(crate) async fn send_ctrl(&mut self, msg: CtrlMsg) -> Result<()> {
		let kind = ctrl_msg_kind(&msg);
		if self.ctrl_write_failed {
			// 连接已被判定不可用：立刻失败，不再消耗第二份写预算。
			anyhow::bail!(
				"Control frame write skipped: a previous control write on this session already failed \
				 (msg={kind}); session must terminate"
			);
		}
		let deadline = crate::runtime::budget::ctrl_write_timeout();
		let device_id = self
			.peer_identity
			.display()
			.unwrap_or("unknown")
			.to_string();
		match write_ctrl_frame(&mut self.writer, msg, deadline).await {
			Ok(()) => Ok(()),
			Err(failure) => {
				self.ctrl_write_failed = true;
				failure.log(&self.log_sink, kind, &device_id);
				Err(failure.into())
			}
		}
	}

	pub(crate) async fn handle_frame(&mut self, frame: CBFrame) -> Result<()> {
		let CBFrame::Control(msg) = frame;
		self.handle_control_msg(*msg).await
	}

	/// 鉴权闸门：未进入 Online 状态时，拒绝任何业务消息并终止会话。
	///
	/// 只允许在 `handle_control_msg` 顶部调用一次：白名单之外的消息即使将来新增，
	/// 也一定会在唯一入口被拦截，不会散落到各个分支里遗漏。
	pub(crate) async fn require_online(&mut self, what: &str) -> Result<()> {
		if self.state == SessionState::Online {
			return Ok(());
		}
		let _ = self
			.send_ctrl(CtrlMsg::Error {
				reply_to: None,
				code: "NOT_AUTHENTICATED".into(),
				message: Some(format!(
					"{what} rejected: session is not authenticated (state={:?})",
					self.state
				)),
			})
			.await;
		anyhow::bail!(
			"Rejected {what} before authentication: state={:?}",
			self.state
		)
	}

	pub(crate) async fn tick_heartbeat(&mut self) -> Result<()> {
		let now = now_ms();
		// F4.2：认证完成前的硬截止时间。这里刻意传入 `last_active_at` 但纯函数
		// 会忽略它 —— 认证前的 Ping 能刷新活动时间，却不能延长预认证时钟。
		let timeout_ms = i64::try_from(self.handshake_timeout.as_millis()).unwrap_or(i64::MAX);
		if pre_auth_deadline_decision(
			now,
			self.auth_started_at,
			self.last_active_at,
			timeout_ms,
			self.state == SessionState::Online,
		) == PreAuthDeadline::Expired
		{
			let state = format!("{:?}", self.state);
			let device_id = self
				.peer_identity
				.display()
				.unwrap_or("unknown")
				.to_string();
			self.log_sink.log_warn(
				"Session",
				&format!(
					"Pre-auth handshake timeout, terminating session: device_id={device_id}, state={state}, \
					 auth_started={}, timeout_ms={timeout_ms}",
					self.auth_started_at
				),
				Some(&format!(
					"预认证握手超时，终止会话: 设备ID={device_id}，状态={state}，认证开始={}，超时={timeout_ms}ms",
					self.auth_started_at
				)),
			);
			let _ = self
				.send_ctrl(CtrlMsg::Error {
					reply_to: None,
					code: "HANDSHAKE_TIMEOUT".into(),
					message: Some("Pre-authentication handshake deadline exceeded".into()),
				})
				.await;
			anyhow::bail!("Pre-auth handshake timeout after {timeout_ms}ms (state={state})");
		}
		if now - self.last_active_at > HEARTBEAT_TIMEOUT.as_millis() as i64 {
			if let Some(did) = self.peer_identity.committed() {
				self.log_sink.log_warn(
					"Session",
					&format!(
						"Heartbeat timeout, session may be dead: device_id={did}, last_active={}",
						self.last_active_at
					),
					Some(&format!(
						"心跳超时，会话可能已死亡: 设备ID={did}，最后活跃={}",
						self.last_active_at
					)),
				);
			}
			let _ = self
				.send_ctrl(CtrlMsg::Error {
					reply_to: None,
					code: "TIMEOUT".into(),
					message: Some("Heartbeat timeout".into()),
				})
				.await;
			anyhow::bail!("Heartbeat timeout");
		}
		if self.state == SessionState::Online {
			// 心跳发送（Debug 级别，避免日志过多）
			if let Some(did) = self.peer_identity.committed() {
				self.log_sink.log_debug(
					"Session",
					&format!("Heartbeat sent: device_id={did}"),
					Some(&format!("心跳已发送: 设备ID={did}")),
				);
			}
			self.send_ctrl(CtrlMsg::Ping {
				msg_id: Some(uuid::Uuid::new_v4().to_string()),
				ts: now_ms(),
			})
			.await?;
		}
		Ok(())
	}
}
