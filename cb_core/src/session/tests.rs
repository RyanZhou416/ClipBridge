use super::*;
// S2：控制面写超时（见文件末尾的 socket-free 回归）。
use super::actor::{write_ctrl_frame, CtrlWriteFailure};
use crate::api::{AppConfig, CoreConfig, CoreEventSink};
use crate::cas::Cas;
use crate::logs::LogStore;
use crate::proto::{CBFrame, CtrlMsg};
use crate::store::Store;
use crate::transport::{Connection, Transport};
use crate::util::now_ms;
use std::env;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
// --- 1. 测试辅助工具 ---

// 一个简单的 Sink，把收到的事件存进内存列表，方便断言
struct TestSink {
	events: Mutex<Vec<serde_json::Value>>,
	notify: Notify, // 收到消息时通知测试线程
}

impl TestSink {
	fn new() -> Self {
		Self {
			events: Mutex::new(Vec::new()),
			notify: Notify::new(),
		}
	}

	// 等待直到收到某种类型的事件
	async fn wait_for_event(
		&self,
		event_type: &str,
		timeout: Duration,
	) -> Option<serde_json::Value> {
		let start = std::time::Instant::now();
		loop {
			{
				let events = self.events.lock().unwrap();
				if let Some(evt) = events.iter().find(|e| e["type"] == event_type) {
					return Some(evt.clone());
				}
			}
			if start.elapsed() > timeout {
				return None;
			}
			// 等待新消息通知或超时
			// 使用 timeout 包裹 notified() 以防止永久阻塞
			let _ = tokio::time::timeout(Duration::from_millis(100), self.notify.notified()).await;
		}
	}

	// 检查是否**没有**收到某种事件
	fn assert_no_event(&self, event_type: &str) {
		let events = self.events.lock().unwrap();
		assert!(
			events.iter().all(|e| e["type"] != event_type),
			"Should NOT receive {event_type}"
		);
	}

	/// 一条事件里的 `device_id`（`PEER_ONLINE` / `PEER_OFFLINE` 等）。
	///
	/// **形状（不要写成 `payload.device_id`）**：本文件把 `TestSink` **直接**交给
	/// `SessionActor`，绕过了 `api::sink::EventSinkProxy`。会话层用
	/// `serde_json::to_string(&CoreEvent)` 投递**扁平的 CoreEvent JSON**
	/// （`{"type":"PEER_ONLINE","device_id":"cli_ok"}`，见 `session/events.rs`）；
	/// 统一信封 `{instance_id, seq, ts_ms, type, payload}` 是 api 层代理在把事件投给
	/// 外壳前才补上的（`api/events.rs::EventEnvelope`、`api/sink.rs` 的模块文档）。
	/// 因此这里读**顶层** `device_id`。若将来把本夹具改成经代理投递（信封形态），
	/// 这条断言会失败并打印整条事件，届时按信封读 `payload.device_id` 即可。
	fn event_device_id(event: &serde_json::Value) -> Option<&str> {
		event.get("device_id").and_then(serde_json::Value::as_str)
	}
}

impl CoreEventSink for TestSink {
	fn emit(&self, event_json: String) {
		let v: serde_json::Value = serde_json::from_str(&event_json).unwrap();
		// println!("Sink received: {v}"); // 调试时打开（配合 `-- --nocapture`）
		self.events.lock().unwrap().push(v);
		self.notify.notify_waiters();
	}
}

// 快速创建测试环境
struct TestContext {
	config: CoreConfig,
	sink: Arc<TestSink>,
	transport: Arc<Transport>, // 保持引用防止 drop
	store: crate::planes::store::StoreHandle,
	/// `cb-store` 执行体宿主必须活到测试结束——它是 channel 的最后一份
	/// 发送端，提前 drop 会让执行体线程退出、后续命令一律 `Closed`。
	_store_host: crate::planes::store::StoreHost,
	cas: Cas,
	log_store: crate::planes::log::SharedStore,
}

fn setup(name: &str, password: &str) -> TestContext {
	let mut path = env::temp_dir();
	path.push("cb_test_session");
	path.push(name);
	// 清理旧数据，保证测试环境纯净
	let _ = std::fs::remove_dir_all(&path);
	std::fs::create_dir_all(&path).unwrap();

	let config = CoreConfig {
		device_id: name.to_string(),
		device_name: name.to_string(),
		account_uid: "test_uid".to_string(),
		account_password: password.to_string(),
		// 注意：根据 api/mod.rs 的定义，data_dir 是 String 类型
		data_dir: path.to_string_lossy().to_string(),
		cache_dir: path.to_string_lossy().to_string(),
		app_config: AppConfig::default(),
		// 这些会话测试需要真实 QUIC 连接
		disable_network: false,
	};

	// 初始化 DB (为了 TOFU 表)：写连接交给 `cb-store` 执行体，测试只拿句柄。
	let store = Store::open(&config.data_dir).unwrap();
	let reader = Arc::new(crate::store::StoreReader::open(&config.data_dir));
	let (store, store_host) = crate::planes::store::StoreHost::spawn(store, reader);
	let cas = Cas::new(&config.cache_dir).expect("Failed to init CAS");
	let log_store = Arc::new(Mutex::new(
		LogStore::open(&config.data_dir).expect("Failed to init LogStore"),
	));
	let sink = Arc::new(TestSink::new());
	// 端口传 0 让系统自动分配，避免端口冲突
	let transport = Arc::new(
		Transport::new(0, &config.data_dir, &config.device_id, &config.account_uid).unwrap(),
	);

	TestContext {
		config,
		sink,
		transport,
		store,
		_store_host: store_host,
		cas,
		log_store,
	}
}

// 建立两个 Transport 之间的真实连接
async fn link_peers(server: &TestContext, client: &TestContext) -> (Connection, Connection) {
	let server_port = server.transport.local_port().unwrap();
	let addr = format!("127.0.0.1:{server_port}");

	// 使用 tokio::join! 让 connect 和 accept 并发执行，模拟真实网络交互
	let (client_res, server_res) =
		tokio::join!(client.transport.connect(&addr), server.transport.accept());

	let client_conn = client_res.expect("Client connect failed");

	// server_res 是 Option<Connection>
	let server_conn = server_res.expect("Server accept failed / No incoming connection");

	(server_conn, client_conn)
}

// --- 2. 单元测试用例 ---

/// S1（P0）端到端回归：客户端在 Hello 里自称**服务端**的 device_id 时必须被拒。
///
/// 需要真 socket（与下面同类用例一致，故 `#[ignore]`）；常规 CI 跑的 socket-free
/// 版本在 `handshake::auth_gate_tests::hello_device_id_cannot_impersonate_local_device`，
/// 这条补的是"闸门真的接在 Hello 分支上"的端到端证据。
#[ignore = "binds real sockets (QUIC); run with --ignored, needs a firewall rule"]
#[tokio::test]
async fn test_impersonated_device_id_is_rejected_end_to_end() {
	let srv_ctx = setup("srv_imp", "tag_secret");
	// 冒充者：配置里的 device_id 故意设成与受害者相同（唯一区别是证书）。
	let mut cli_ctx = setup("cli_imp", "tag_secret");
	cli_ctx.config.device_id = "srv_imp".to_string();

	let (srv_conn, cli_conn) = link_peers(&srv_ctx, &cli_ctx).await;

	let _srv_handle = SessionActor::spawn(
		SessionRole::Server,
		srv_conn,
		srv_ctx.config.clone(),
		srv_ctx.sink.clone(),
		srv_ctx.store.clone(),
		srv_ctx.cas.clone(),
		None,
		srv_ctx.log_store.clone(),
	);
	let _cli_handle = SessionActor::spawn(
		SessionRole::Client,
		cli_conn,
		cli_ctx.config.clone(),
		cli_ctx.sink.clone(),
		// 夹具修正：Client 端必须用**自己的** store/cas（生产里每个 Core 各有一份）。
		// 旧夹具把 srv_ctx 的句柄给了 Client actor，于是 TOFU/peer_rule 全写进服务端
		// 的 core.db：`test_handshake_success` 读客户端库永远拿不到 pin，
		// `test_tofu_reject_changed_fingerprint` 预埋的错误指纹也根本不会被读到。
		cli_ctx.store.clone(),
		cli_ctx.cas.clone(),
		Some("srv_imp".to_string()),
		cli_ctx.log_store.clone(),
	);

	// 走完"本该失败"的握手窗口：冒充者最多能把 Hello 发过来，之后必须被拒绝。
	let _ = srv_ctx
		.sink
		.wait_for_event("PEER_ONLINE", Duration::from_millis(800))
		.await;
	srv_ctx.sink.assert_no_event("PEER_ONLINE");
	cli_ctx.sink.assert_no_event("PEER_ONLINE");
	// 关键后果：冒充者的指纹**绝不能**被 TOFU 固定到本机 id 上（否则后续
	// ItemDelete 的属主判定会把冒名者当成本机）。
	let store = Store::open(&srv_ctx.config.data_dir).unwrap();
	assert!(
		store
			.get_peer_fingerprint("test_uid", "srv_imp")
			.unwrap()
			.is_none(),
		"冒充本机 id 的对端不允许被固定进 trusted_peers"
	);
}

#[ignore = "binds real sockets (QUIC/mDNS); run with --ignored, needs multicast + a firewall rule"]
#[tokio::test]
async fn test_handshake_success() {
	let srv_ctx = setup("srv_ok", "tag_secret");
	let cli_ctx = setup("cli_ok", "tag_secret");

	let (srv_conn, cli_conn) = link_peers(&srv_ctx, &cli_ctx).await;

	// 启动 Actors
	// Server 端不知道谁会连进来，所以 expected_peer_id 为 None
	let srv_handle = SessionActor::spawn(
		SessionRole::Server,
		srv_conn,
		srv_ctx.config.clone(),
		srv_ctx.sink.clone(),
		srv_ctx.store.clone(),
		srv_ctx.cas.clone(),
		None,
		srv_ctx.log_store.clone(),
	);

	// Client 端知道自己要连 srv_ok
	let cli_handle = SessionActor::spawn(
		SessionRole::Client,
		cli_conn,
		cli_ctx.config.clone(),
		cli_ctx.sink.clone(),
		// 夹具修正：Client 端用自己的 store/cas（见 `test_impersonated_device_id_...` 的说明）。
		cli_ctx.store.clone(),
		cli_ctx.cas.clone(),
		Some("srv_ok".to_string()),
		cli_ctx.log_store.clone(),
	);

	// 断言：双方都应该收到 PEER_ONLINE
	// 握手包含多次交互，给它 2 秒钟
	let srv_evt = srv_ctx
		.sink
		.wait_for_event("PEER_ONLINE", Duration::from_secs(2))
		.await
		.expect("Server should emit PEER_ONLINE");
	assert_eq!(
		TestSink::event_device_id(&srv_evt),
		Some("cli_ok"),
		"Server 侧的 PEER_ONLINE 必须报告对端（客户端）的设备ID；实际事件={srv_evt}"
	);

	let cli_evt = cli_ctx
		.sink
		.wait_for_event("PEER_ONLINE", Duration::from_secs(2))
		.await
		.expect("Client should emit PEER_ONLINE");
	assert_eq!(
		TestSink::event_device_id(&cli_evt),
		Some("srv_ok"),
		"Client 侧的 PEER_ONLINE 必须报告对端（服务端）的设备ID；实际事件={cli_evt}"
	);

	// F4（体验债）：PEER_ONLINE.name 必须是对端在 Hello/HelloAck 通告的展示名
	// （配置里的 device_name，本夹具与 device_id 同名）。设备页显示的就是它。
	assert_eq!(
		srv_evt.get("name").and_then(serde_json::Value::as_str),
		Some("cli_ok"),
		"Server 侧 PEER_ONLINE 必须带上客户端通告的 device_name；实际事件={srv_evt}"
	);
	assert_eq!(
		cli_evt.get("name").and_then(serde_json::Value::as_str),
		Some("srv_ok"),
		"Client 侧 PEER_ONLINE 必须带上服务端通告的 device_name；实际事件={cli_evt}"
	);

	// 验证状态句柄
	assert!(srv_handle.is_online());
	assert!(cli_handle.is_online());

	// 验证 TOFU 已经写入 DB
	// 注意：Store::open 可能会阻塞，但在测试中文件 IO 压力小，这里暂不使用 spawn_blocking
	let store = Store::open(&cli_ctx.config.data_dir).unwrap();
	let fp = store.get_peer_fingerprint("test_uid", "srv_ok").unwrap();
	assert!(fp.is_some(), "Client should have pinned Server fingerprint");
}

#[ignore = "binds real sockets (QUIC/mDNS); run with --ignored, needs multicast + a firewall rule"]
#[tokio::test]
async fn test_auth_fail_tag_mismatch() {
	// 设置不同的 Account Tag
	let srv_ctx = setup("srv_diff", "tag_A");
	let cli_ctx = setup("cli_diff", "tag_B");

	let (srv_conn, cli_conn) = link_peers(&srv_ctx, &cli_ctx).await;

	let _srv_handle = SessionActor::spawn(
		SessionRole::Server,
		srv_conn,
		srv_ctx.config.clone(),
		srv_ctx.sink.clone(),
		srv_ctx.store.clone(),
		srv_ctx.cas.clone(),
		None,
		srv_ctx.log_store.clone(),
	);

	let _cli_handle = SessionActor::spawn(
		SessionRole::Client,
		cli_conn,
		cli_ctx.config.clone(),
		cli_ctx.sink.clone(),
		// 夹具修正：Client 端用自己的 store/cas（见 `test_impersonated_device_id_...` 的说明）。
		cli_ctx.store.clone(),
		cli_ctx.cas.clone(),
		Some("srv_diff".to_string()),
		cli_ctx.log_store.clone(),
	);

	// 等待一会
	tokio::time::sleep(Duration::from_millis(500)).await;

	// 断言：Server 不应该发出 ONLINE 事件
	srv_ctx.sink.assert_no_event("PEER_ONLINE");

	// 断言：Client 也不应该 ONLINE
	cli_ctx.sink.assert_no_event("PEER_ONLINE");
}

#[ignore = "binds real sockets (QUIC/mDNS); run with --ignored, needs multicast + a firewall rule"]
#[tokio::test]
async fn test_tofu_reject_changed_fingerprint() {
	let srv_ctx = setup("srv_hack", "tag_same");
	let cli_ctx = setup("cli_victim", "tag_same");

	// --- 关键步骤：在 Client 的 DB 里预埋一个【错误】的指纹 ---
	{
		let mut store = Store::open(&cli_ctx.config.data_dir).unwrap();
		// 插入一个假的指纹，模拟 Server 以前是另一个人
		store
			.save_peer_fingerprint(
				"test_uid",
				"srv_hack",
				"deadbeefdeadbeefdeadbeefdeadbeef",
				now_ms(),
			)
			.unwrap();
	}

	let (srv_conn, cli_conn) = link_peers(&srv_ctx, &cli_ctx).await;

	let _srv_handle = SessionActor::spawn(
		SessionRole::Server,
		srv_conn,
		srv_ctx.config.clone(),
		srv_ctx.sink.clone(),
		srv_ctx.store.clone(),
		srv_ctx.cas.clone(),
		None,
		srv_ctx.log_store.clone(),
	);

	let _cli_handle = SessionActor::spawn(
		SessionRole::Client,
		cli_conn,
		cli_ctx.config.clone(),
		cli_ctx.sink.clone(),
		// 夹具修正：Client 端用自己的 store/cas（见 `test_impersonated_device_id_...` 的说明）。
		// 这条用例依赖它：预埋的错误指纹在**客户端**库里，必须由 Client actor 读到。
		cli_ctx.store.clone(),
		cli_ctx.cas.clone(),
		Some("srv_hack".to_string()),
		cli_ctx.log_store.clone(),
	);

	// Client 会完成握手（因为 Tag 是对的），但在最后一步 AuthOk 处理时，
	// 触发 perform_tofu_check -> 发现 DB 里的 deadbeef 和 srv_hack 的真实指纹不一致 -> 报错退出

	// 给它足够的时间跑完流程
	tokio::time::sleep(Duration::from_secs(1)).await;

	// 断言：Client 绝对不能 Online
	cli_ctx.sink.assert_no_event("PEER_ONLINE");
}

// --- 3. S2：控制面写超时（socket-free） ---
//
// 为什么不用真实 QUIC 连接：本文件上面那些会话用例都要绑真 socket + 组播，因此
// 全部 `#[ignore]`（常规 CI 一条都不跑）。写超时是 P0，必须有**默认就跑**的回归，
// 所以这里把一个 `poll_ready` 永远 `Pending` 的 Sink 喂给 `write_ctrl_frame` ——
// 它等价于"对端不读控制流、QUIC 发送窗口打满"，能精确复现主循环分支体被永久
// 挂住的那条路径。

/// 永不 ready 的 Sink：`send()`（= `feed` + `flush`）永远不完成。
///
/// 模拟"对端不读控制流"：quinn 的 `SendStream::poll_write` 在发送窗口/流控用尽后
/// 一直返回 `Pending`，`FramedWrite::send` 因此永久挂起 —— 主循环若在分支体里
/// 直接 await 它，`select!` 就会被卡死，64 个入站控制槽位逐个作废。
struct NeverReadySink;

impl futures::Sink<CBFrame> for NeverReadySink {
	type Error = std::io::Error;

	fn poll_ready(
		self: std::pin::Pin<&mut Self>,
		_cx: &mut std::task::Context<'_>,
	) -> std::task::Poll<Result<(), Self::Error>> {
		std::task::Poll::Pending
	}

	fn start_send(self: std::pin::Pin<&mut Self>, _item: CBFrame) -> Result<(), Self::Error> {
		Ok(())
	}

	fn poll_flush(
		self: std::pin::Pin<&mut Self>,
		_cx: &mut std::task::Context<'_>,
	) -> std::task::Poll<Result<(), Self::Error>> {
		std::task::Poll::Pending
	}

	fn poll_close(
		self: std::pin::Pin<&mut Self>,
		_cx: &mut std::task::Context<'_>,
	) -> std::task::Poll<Result<(), Self::Error>> {
		std::task::Poll::Ready(Ok(()))
	}
}

/// S2（P0）回归：对端不读控制流时，写必须在预算内返回 Err（而不是永久挂住）。
///
/// `send_ctrl` 把这个 Err 一路传回 `run_actor`（分支体 `handle_frame(..).await` →
/// `return Err(e)`），会话因此退出、`Terminated`、句柄被 `maintain_sessions` 回收 ——
/// 入站控制槽位才不会泄漏。本用例锁住这条链的**起点**：超时确实发生，且被明确
/// 标注成"写超时"。
#[tokio::test]
async fn ctrl_write_times_out_instead_of_hanging_forever() {
	let mut sink = NeverReadySink;
	// 预算故意取小值：测试要快，且 `write_ctrl_frame` 的语义与预算大小无关。
	let deadline = Duration::from_millis(25);
	let started = std::time::Instant::now();
	let failure = write_ctrl_frame(
		&mut sink,
		CtrlMsg::Ping {
			msg_id: None,
			ts: 0,
		},
		Some(deadline),
	)
	.await
	.expect_err("对端不读流时必须写超时，绝不能返回 Ok");

	// 必须是 Timeout 变体（而不是被当成普通连接错误吞掉）。
	assert!(
		matches!(failure, CtrlWriteFailure::Timeout { deadline: d } if d == deadline),
		"必须是写超时: {failure:?}"
	);
	assert!(
		started.elapsed() >= deadline,
		"不能提前放弃: elapsed={:?}",
		started.elapsed()
	);
	assert!(
		started.elapsed() < Duration::from_secs(2),
		"超时必须在上限附近返回，不能挂在 write 上: elapsed={:?}",
		started.elapsed()
	);

	// 日志/错误文案必须写清是"写超时"：排障时要能与普通连接错误区分。
	let text = failure.to_string();
	assert!(
		text.contains("write timeout"),
		"错误文案未写清是写超时: {text}"
	);
	assert!(
		text.contains("terminating session"),
		"错误文案必须说明后果是结束会话: {text}"
	);
}

/// S2：对端可写时写路径不受影响（超时不能误伤正常帧），并且 `None`（显式关闭）
/// 仍保持旧的无界语义。
#[tokio::test]
async fn ctrl_write_succeeds_when_peer_reads() {
	// `futures::sink::drain` = 永远 ready、丢弃所有 item 的 Sink（等价"对端在读"）。
	let mut drain = futures::sink::drain::<CBFrame>();
	write_ctrl_frame(
		&mut drain,
		CtrlMsg::Pong {
			reply_to: None,
			ts: 1,
		},
		Some(Duration::from_secs(5)),
	)
	.await
	.expect("对端可写时必须成功");

	// `CB_CTRL_WRITE_TIMEOUT_MS=0` 的显式关闭路径（无预算）仍然正常写出。
	write_ctrl_frame(
		&mut drain,
		CtrlMsg::ContentEnd {
			req_id: "t-1".to_string(),
		},
		None,
	)
	.await
	.expect("无界路径也必须能写出正常帧");
}
