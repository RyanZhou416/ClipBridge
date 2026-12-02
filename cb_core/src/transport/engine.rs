// cb_core/src/transport/engine.rs
//
// 机械拆分：Transport 本体（QUIC endpoint 绑定 / 拨号 / 接受 / 关闭）。
// 原样搬自 `transport.rs`（零行为变更）。

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{Connection, Endpoint, Runtime, ServerConfig, TokioRuntime};
use rustls::{ClientConfig as TlsClientConfig, ServerConfig as TlsServerConfig};

use super::cert;
use super::ports::{allocate_data_ports, data_endpoint_count_from_env, MAX_PORT_SCAN};
use super::socket::bind_udp_socket;
use super::tls::{BlindVerifier, RequestClientCertVerifier};
use super::tuning::{
	quic_endpoint_config, quic_transport_config, udp_payload_from_env, QUIC_DEFAULT_UDP_PAYLOAD,
	QUIC_UDP_PAYLOAD_ENV,
};

/// 端点存活性：区分**主动关闭**与**端点死亡**（B4 / N1+N2 的根因状态）。
///
/// 为什么需要单独的状态：quinn 的 `Endpoint::accept()` 在两种情况下都返回
/// `None` —— 端点被 `close()`（本端主动 `shutdown()`），以及端点的驱动任务消失
/// （`driver_lost`，例如 quinn 接收循环 panic / runtime 退出）。两者的共同后果是
/// **此后 `accept()` 会立刻永远返回 `None`**：任何“把 `None` 当成这次没连上、
/// 再转一圈重试”的循环都会退化成 100% CPU 空转（控制面主循环）或 busy-loop
/// （数据面 accept loop）。这里把“不可恢复”显式记下来，调用方用
/// `is_unusable()` fail-fast 退出。
#[derive(Default)]
struct EndpointLiveness {
	/// `shutdown()` 后置位（主动关闭）。
	closed: AtomicBool,
	/// 端点死亡后置位，**单调**：一旦置位不再清除（同一个 `Transport` 实例永远
	/// 不能被复用）。恢复靠**重建整个 `Transport`**（`planes::net::supervisor`），
	/// 不是给这个实例“复位”。
	dead: AtomicBool,
	/// 第一个死亡原因（可读，供退出日志；`None` = 尚未死亡）。
	dead_reason: Mutex<Option<String>>,
}

impl EndpointLiveness {
	fn mark_closed(&self) {
		self.closed.store(true, Ordering::Release);
	}

	fn is_shutdown(&self) -> bool {
		self.closed.load(Ordering::Acquire)
	}

	fn is_dead(&self) -> bool {
		self.dead.load(Ordering::Acquire)
	}

	/// 端点是否还能用于新连接：`closed || dead`。
	fn is_unusable(&self) -> bool {
		self.is_shutdown() || self.is_dead()
	}

	fn dead_reason(&self) -> Option<String> {
		self.dead_reason
			.lock()
			.ok()
			.and_then(|reason| reason.clone())
	}

	/// `endpoint.accept()` 的流结束（返回 `None`）时记录端点状态：
	/// - 主动关闭 → 只留 `closed`（`is_unusable()` 已为 true，不打“端点死亡”日志）；
	/// - 否则 = driver 丢失 → 置 `dead`，只记第一次原因，并打一行可读日志。
	fn note_accept_stream_ended(&self, context: &str) {
		if self.is_shutdown() {
			return;
		}
		if let Ok(mut reason) = self.dead_reason.lock() {
			if reason.is_none() {
				*reason = Some(context.to_string());
			}
		}
		if !self.dead.swap(true, Ordering::AcqRel) {
			eprintln!(
				"[Transport] {context}: accept() 已结束（quinn driver 丢失），端点不可恢复；\
				 调用方必须 fail-fast 退出而不是继续空转"
			);
		}
	}
}

/// 传输层的**可复用材料**（证书 + rustls/QUIC 配置）。
///
/// F1：网络自愈靠**重建** `Transport`（quinn 端点无法复活），但 TLS **会话恢复
/// 缓存挂在 rustls `ClientConfig.resumption` 上**：每次重建都新建一份
/// `ClientConfig` 会把对端发来的 session ticket 全部丢掉，重建后每台设备都要重做
/// 一次完整握手（rustls 文档也明确建议“让多份 `ClientConfig` 共享同一个
/// `Resumption`”）。因此“证书 + TLS 配置 + QUIC 传输参数”只构造一次，每个平面只
/// 重新 bind socket / 建 Endpoint。
pub struct TransportMaterial {
	/// 服务端 QUIC 配置（`Clone` 只复制内部的 `Arc`）。
	server_config: ServerConfig,
	/// 客户端 QUIC 配置：内部的 rustls `ClientConfig` 跨重建复用，保住会话恢复缓存。
	client_config: quinn::ClientConfig,
	/// 本端允许的 QUIC UDP payload（构造时读一次 env）。
	udp_payload: u16,
	/// 本端证书 DER（与 [`Transport::local_cert_der`] 同一份）。
	local_cert_der: Vec<u8>,
}

impl TransportMaterial {
	/// 一次性构造：证书（读取或生成并持久化）+ rustls 服务端/客户端配置 + QUIC 参数。
	///
	/// 失败即“网络暂时不可用”：调用方（监督器）按一次失败计入退避并重试。
	pub fn load(data_dir: impl AsRef<Path>, device_id: &str, account_uid: &str) -> Result<Self> {
		// 0. 本端 QUIC 允许的最大 UDP payload（默认 9000 / jumbo，见
		//    quic_transport_config 的中文说明）。每次构造材料读一次环境变量。
		let udp_payload = udp_payload_from_env();
		eprintln!(
			"[Transport] QUIC UDP payload = {udp_payload} B（{QUIC_UDP_PAYLOAD_ENV}，\
			 默认 {QUIC_DEFAULT_UDP_PAYLOAD}）"
		);

		// 1. 获取或创建证书（优先加载已保存的，不存在则生成并保存）
		let (cert_chain, priv_key) =
			cert::get_or_create_cert(data_dir, device_id, account_uid, "clipbridge")
				.context("failed to get or create cert")?;
		let local_cert_der = cert_chain[0].as_ref().to_vec();

		// 2. rustls provider
		let crypto = Arc::new(rustls::crypto::ring::default_provider());

		// 3. Server TLS
		let priv_key_server = priv_key.clone_key(); // PrivateKeyDer 不 Clone，要用 clone_key
		let mut server_tls = TlsServerConfig::builder_with_provider(crypto.clone())
			.with_protocol_versions(&[&rustls::version::TLS13])
			.context("server: unsupported TLS versions")?
			.with_client_cert_verifier(Arc::new(RequestClientCertVerifier::new(crypto.clone())))
			.with_single_cert(cert_chain.clone(), priv_key_server)
			.context("invalid server cert")?;
		server_tls.alpn_protocols = vec![b"clipbridge-v1".to_vec()];
		let quic_server = QuicServerConfig::try_from(server_tls)
			.context("failed to build QuicServerConfig from rustls ServerConfig")?;
		let mut server_config = ServerConfig::with_crypto(Arc::new(quic_server));
		// 服务端：10s 空闲超时 + 2s keep-alive（见 quic_transport_config）。
		server_config.transport_config(Arc::new(quic_transport_config(udp_payload)));

		// 3. Client TLS
		let mut client_tls = TlsClientConfig::builder_with_provider(crypto.clone())
			.with_protocol_versions(&[&rustls::version::TLS13])
			.context("client: unsupported TLS versions")?
			.dangerous()
			.with_custom_certificate_verifier(Arc::new(BlindVerifier::new(crypto.clone())))
			.with_client_auth_cert(cert_chain, priv_key)
			.context("invalid client cert")?;
		client_tls.alpn_protocols = vec![b"clipbridge-v1".to_vec()];
		let quic_client = QuicClientConfig::try_from(client_tls)
			.context("failed to build QuicClientConfig from rustls ClientConfig")?;
		// 【两端对称】客户端必须显式装 `TransportConfig`：不装就走 quinn 默认的空闲
		// 超时（约 30s），而服务端按 10s 判定对端死亡。两端不对称会让客户端在服务端
		// 早已放弃之后还挂着一条“僵尸连接”。这里复用与服务端完全相同的 10s 超时 +
		// 2s keep-alive：两端几乎同时判定对端死亡，更快失败、更快重连。
		let mut client_config = quinn::ClientConfig::new(Arc::new(quic_client));
		client_config.transport_config(Arc::new(quic_transport_config(udp_payload)));

		Ok(Self {
			server_config,
			client_config,
			udp_payload,
			local_cert_der,
		})
	}

	/// 在材料上绑定一个**平面**：新 UDP socket + 新端点（控制 + C1 数据端点）。
	///
	/// 不使用 `Endpoint::server(addr)`：它内部直接 bind，无法在交给 quinn 之前设置
	/// SO_RCVBUF/SO_SNDBUF。这里自己 bind（同一 socket 同时用于 accept 与 connect，
	/// 所以不存在单独的“客户端临时端口”第二条路径），设置缓冲后用 `Endpoint::new`
	/// 交给 quinn（0.11.12 签名见 `bind_udp_socket`）。
	pub fn bind(&self, listen_port: u16) -> Result<Transport> {
		let udp_payload = self.udp_payload;
		let server_config = self.server_config.clone();
		let client_config = self.client_config.clone();
		let runtime: Arc<dyn Runtime> = Arc::new(TokioRuntime);

		let addr = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), listen_port);
		let socket = bind_udp_socket(addr)?;
		let mut endpoint = Endpoint::new(
			quic_endpoint_config(udp_payload),
			Some(server_config.clone()),
			socket,
			runtime.clone(),
		)
		.context("failed to create QUIC endpoint with pre-configured UDP socket")?;
		endpoint.set_default_client_config(client_config.clone());
		let control_port = endpoint.local_addr()?.port();

		// 5. C1：额外数据端点（端口 P+1..）。
		//
		// 端口规则见 [`crate::transport::ports`]：
		// - 要求的总数来自 `CB_QUIC_DATA_ENDPOINTS`（默认 2，夹到 1..=4）；
		// - K=1 时 `needed == 0`，不 bind 任何额外端口、不通告任何端口；
		// - 每个端口先 bind 到临时 `UdpSocket`（8 MiB 缓冲），成功后再交给独立的
		//   `Endpoint`；被占用的端口跳过，通告的是实际绑定成功的端口。
		let data_endpoint_total = data_endpoint_count_from_env();
		let needed = data_endpoint_total.saturating_sub(1);
		let mut data_endpoints: Vec<Endpoint> = Vec::with_capacity(needed);
		let mut data_ports: Vec<u16> = Vec::with_capacity(needed);
		if needed > 0 {
			let mut bound_sockets: Vec<UdpSocket> = Vec::with_capacity(needed);
			let bound_ports = allocate_data_ports(control_port, needed, MAX_PORT_SCAN, |port| {
				let addr = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), port);
				match bind_udp_socket(addr) {
					Ok(socket) => {
						bound_sockets.push(socket);
						true
					}
					Err(error) => {
						eprintln!("[Transport] 数据端口 {port} 不可用（继续向后找）: {error:#}");
						false
					}
				}
			});

			// bound_ports 与 bound_sockets 一一对应（allocate_data_ports 对每个候选
			// 只询问一次；闭包成功时按同样顺序 push）。
			for (port, socket) in bound_ports.iter().copied().zip(bound_sockets) {
				match Endpoint::new(
					quic_endpoint_config(udp_payload),
					Some(server_config.clone()),
					socket,
					runtime.clone(),
				) {
					Ok(mut data_endpoint) => {
						data_endpoint.set_default_client_config(client_config.clone());
						data_ports.push(port);
						data_endpoints.push(data_endpoint);
					}
					Err(error) => {
						eprintln!("[Transport] 数据端点（端口 {port}）创建失败，已跳过: {error:#}");
					}
				}
			}

			if data_endpoints.len() < needed {
				eprintln!(
					"[Transport] 数据端点不足：请求 {} 个额外端点，实际绑定 {} 个（端口冲突）",
					needed,
					data_endpoints.len()
				);
			}
		}
		eprintln!(
			"[Transport] C1 数据端点: 控制端口={control_port}, 数据端口={data_ports:?} \
			 （{}={data_endpoint_total}，额外={}）",
			crate::transport::ports::DATA_ENDPOINT_COUNT_ENV,
			data_endpoints.len()
		);

		Ok(Transport {
			endpoint,
			data_endpoints,
			data_ports,
			liveness: EndpointLiveness::default(),
			local_cert_der: self.local_cert_der.clone(),
		})
	}
}

pub struct Transport {
	/// 控制/发现端点（端口 P，mDNS 广播的就是它）。
	endpoint: Endpoint,
	/// C1 额外数据端点（端口 P+1..，数量 = `CB_QUIC_DATA_ENDPOINTS - 1`）。
	///
	/// 每个 endpoint 拥有独立的 UDP socket 和 quinn 接收循环（ADR-002 §5.3：
	/// 4 个独立 Endpoint 比同一 Endpoint 上的 4 条连接聚合高 58%，且零丢包）。
	/// `Endpoint` 不可 Clone、不可共享，因此这里是一个 `Vec<Endpoint>`。
	data_endpoints: Vec<Endpoint>,
	/// 实际绑定成功的数据端口（与 `data_endpoints` 一一对应）。
	///
	/// 端口冲突时会跳过被占用的端口；通告给对端的是**这里**的真实端口，而不是
	/// 计划中的 P+1..P+K。空列表 = 只有控制连接（`K=1` 或额外端口全部绑定失败）。
	data_ports: Vec<u16>,
	/// `shutdown()` 后置位，让各 endpoint 的 accept loop 知道"退出不是暂时失败"。
	/// 端点死亡（quinn driver 丢失）记在同一个 [`EndpointLiveness`] 里（`dead`）。
	liveness: EndpointLiveness,
	pub local_cert_der: Vec<u8>,
}

impl Transport {
	/// 创建 Transport 实例（一次性：建材料 + 绑端口）。
	///
	/// # 参数
	/// - `listen_port`: 监听端口（0 表示自动分配）
	/// - `data_dir`: 数据目录，用于持久化证书和私钥
	/// - `device_id`: 设备 ID，用于密钥派生
	/// - `account_uid`: 账号 UID，用于密钥派生
	pub fn new(
		listen_port: u16,
		data_dir: impl AsRef<Path>,
		device_id: &str,
		account_uid: &str,
	) -> Result<Self> {
		TransportMaterial::load(data_dir, device_id, account_uid)?.bind(listen_port)
	}

	/// 实际绑定成功的数据端口（不含控制端口）。
	pub fn data_ports(&self) -> &[u16] {
		&self.data_ports
	}

	/// 额外数据端点数量（0 = K=1，只有控制连接）。
	pub fn data_endpoint_count(&self) -> usize {
		self.data_endpoints.len()
	}

	/// `shutdown()` 之后为 true；数据端点 accept loop 用它区分"暂时握手失败"
	/// 与"端点已关闭"。
	pub fn is_shutdown(&self) -> bool {
		self.liveness.is_shutdown()
	}

	/// 端点是否已**死亡**（quinn driver 丢失，不可恢复；与主动 `shutdown()` 区分）。
	///
	/// 只用于测试与诊断：生产路径统一用 [`Transport::is_unusable`] 判定退出。
	#[cfg(test)]
	fn is_dead(&self) -> bool {
		self.liveness.is_dead()
	}

	/// 端点是否还能用于新连接：`closed || dead`。
	///
	/// accept loop 在 `accept()` 返回 `None` 之后必须用它判定“继续等下一次连接”
	/// 还是“fail-fast 退出”：`false` 时继续是安全的，`true` 时继续就是空转。
	pub(crate) fn is_unusable(&self) -> bool {
		self.liveness.is_unusable()
	}

	/// 端点死亡的可读原因（`None` = 未死亡）。
	pub(crate) fn dead_reason(&self) -> Option<String> {
		self.liveness.dead_reason()
	}

	pub fn local_port(&self) -> Result<u16> {
		Ok(self.endpoint.local_addr()?.port())
	}

	pub async fn connect(&self, addr_str: &str) -> Result<Connection> {
		let addr: SocketAddr = addr_str.parse().context("invalid socket addr")?;
		// "localhost" 只是占位，BlindVerifier 会忽略
		let connecting = self.endpoint.connect(addr, "localhost")?;
		let conn = connecting.await?;
		Ok(conn)
	}

	/// 从第 `slot` 个**数据端点**拨号（C1）。
	///
	/// 连接归属该数据端点：它的发送/接收都由这个 endpoint 的 socket 与接收循环
	/// 承载，这正是多 endpoint 分摊负载的关键。
	pub async fn connect_data(&self, slot: usize, addr_str: &str) -> Result<Connection> {
		let endpoint = self
			.data_endpoints
			.get(slot)
			.context("data endpoint slot out of range")?;
		let addr: SocketAddr = addr_str.parse().context("invalid socket addr")?;
		let connecting = endpoint.connect(addr, "localhost")?;
		Ok(connecting.await?)
	}

	/// 接受一条入站控制连接。
	///
	/// `None` 有两类来源，调用方**不能**一视同仁地“重试”：
	/// - 单次握手失败（端点仍健康）：返回 `None` 后可以继续 accept；
	/// - `endpoint.accept()` 返回 `None`（quinn `driver_lost` 或端点已关闭）：
	///   此后 `accept()` 会**立刻**永远返回 `None`。这里把端点标记为死亡
	///   （[`Transport::is_unusable`]），调用方据此 fail-fast，绝不在 `None` 上空转。
	pub async fn accept(&self) -> Option<Connection> {
		let Some(incoming) = self.endpoint.accept().await else {
			self.liveness
				.note_accept_stream_ended("control endpoint (accept returned None)");
			return None;
		};
		match incoming.await {
			Ok(conn) => Some(conn),
			Err(e) => {
				eprintln!("[Transport] Handshake failed: {e}");
				None
			}
		}
	}

	/// 在第 `slot` 个数据端点上接受入站连接（C1）。
	///
	/// `None` 的语义与 [`Transport::accept`] 相同：握手失败可以继续，端点死亡
	/// （或槽位不存在，说明调用方拿到的端点列表与 accept 循环不一致）会置位
	/// 不可用信号，让 accept loop 退出而不是 busy-loop。
	pub async fn accept_data(&self, slot: usize) -> Option<Connection> {
		let Some(endpoint) = self.data_endpoints.get(slot) else {
			// 该"端点"永远不会产生连接：标记不可用，避免调用方在 None 上死循环。
			self.liveness
				.note_accept_stream_ended(&format!("data endpoint slot {slot} does not exist"));
			return None;
		};
		let Some(incoming) = endpoint.accept().await else {
			self.liveness.note_accept_stream_ended(&format!(
				"data endpoint slot {slot} (accept returned None)"
			));
			return None;
		};
		match incoming.await {
			Ok(conn) => Some(conn),
			Err(e) => {
				eprintln!("[Transport] Data endpoint {slot} handshake failed: {e}");
				None
			}
		}
	}

	pub fn is_ipv4(&self) -> bool {
		// 如果获取失败，默认认为是 IPv4（为了兼容性）
		self.endpoint.local_addr().map_or(true, |a| a.is_ipv4())
	}

	pub fn shutdown(&self) {
		self.liveness.mark_closed();
		self.endpoint.close(0u32.into(), b"shutdown");
		for endpoint in &self.data_endpoints {
			endpoint.close(0u32.into(), b"shutdown");
		}
	}
}

#[cfg(test)]
mod tests {
	use super::{EndpointLiveness, Transport};
	use std::time::Duration;

	// ------------------------------------------------------------------
	// 端点存活状态机（N1/N2 的判定核心；纯原子，无 socket，稳定可复现）
	// ------------------------------------------------------------------

	#[test]
	fn fresh_endpoint_is_usable_until_closed_or_dead() {
		let liveness = EndpointLiveness::default();
		assert!(!liveness.is_shutdown());
		assert!(!liveness.is_dead());
		assert!(!liveness.is_unusable());
		assert_eq!(liveness.dead_reason(), None);
	}

	/// N1/N2 根因：`accept()` 返回 `None`（driver 丢失）必须是**不可用**信号。
	/// 压成普通 `None` 的话，调用方会立刻再 accept、再立刻拿到 `None`
	/// → 控制面 100% CPU 空转 / 数据面 busy-loop。
	#[test]
	fn accept_stream_end_marks_endpoint_dead_and_unusable() {
		let liveness = EndpointLiveness::default();
		liveness.note_accept_stream_ended("control endpoint");
		assert!(liveness.is_dead(), "accept()==None 必须置死亡位");
		assert!(!liveness.is_shutdown(), "driver 丢失不是主动关闭");
		assert!(
			liveness.is_unusable(),
			"死亡端点不能再用于新连接：调用方必须据此 fail-fast"
		);
		assert_eq!(liveness.dead_reason().as_deref(), Some("control endpoint"));

		// 单调 + 只记第一次原因：退出日志给出**第一现场**。
		liveness.note_accept_stream_ended("data endpoint slot 3");
		assert_eq!(liveness.dead_reason().as_deref(), Some("control endpoint"));
	}

	/// 主动关闭不算“driver 丢失”：退出原因必须是 shutdown 而不是死亡。
	#[test]
	fn shutdown_is_not_reported_as_driver_death() {
		let liveness = EndpointLiveness::default();
		liveness.mark_closed();
		liveness.note_accept_stream_ended("control endpoint");
		assert!(liveness.is_shutdown());
		assert!(!liveness.is_dead(), "关闭后 accept 返回 None 不得记成死亡");
		assert!(liveness.is_unusable());
		assert_eq!(liveness.dead_reason(), None);
	}

	// ------------------------------------------------------------------
	// 真实 quinn 端点：验收 `accept()==None` 这一事实与状态机的接线
	// ------------------------------------------------------------------

	fn temp_data_dir(tag: &str) -> std::path::PathBuf {
		let mut dir = std::env::temp_dir();
		dir.push(format!("cb_transport_{tag}_{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(&dir).expect("create temp dir");
		dir
	}

	fn runtime() -> tokio::runtime::Runtime {
		tokio::runtime::Builder::new_multi_thread()
			.worker_threads(1)
			.enable_all()
			.build()
			.expect("build runtime")
	}

	/// 真实 driver 丢失（端点驱动任务所在 runtime 被关闭）：`accept()` 立刻返回
	/// `None`，`Transport` 变成不可用 —— 这正是 accept loop 退出的信号。
	///
	/// 注意：这里是**关闭 driver runtime**，不是 `Transport::shutdown()`；后者是
	/// 主动关闭（`is_shutdown()`），二者必须可区分（见上一条测试）。
	#[tokio::test]
	async fn driver_loss_makes_real_transport_unusable() {
		let dir = temp_data_dir("driver_loss");
		// 在一个临时 runtime 里构造 Transport（quinn 的驱动任务 spawn 到它上面）；
		// 随后关掉这个 runtime 就等于**杀掉驱动任务**（`driver_lost`）。
		let driver_rt = runtime();
		let transport = {
			let _enter = driver_rt.enter();
			Transport::new(0, &dir, "dev-dead", "acct-dead")
		}
		.expect("transport");
		assert!(!transport.is_dead(), "刚创建的端点不得被当成死亡");
		assert!(!transport.is_unusable());

		// 丢掉承载 quinn 接收/驱动任务的 runtime = driver_lost。
		driver_rt.shutdown_background();

		let accepted = tokio::time::timeout(Duration::from_secs(5), transport.accept()).await;
		assert!(
			matches!(accepted, Ok(None)),
			"driver 丢失后 accept 必须返回 None（旧代码会把这压成普通 None）：{accepted:?}"
		);
		assert!(
			transport.is_dead(),
			"真实 accept()==None 必须置死亡位，否则调用方会继续空转"
		);
		assert!(transport.is_unusable());
		assert!(
			transport
				.dead_reason()
				.unwrap_or_default()
				.contains("control endpoint"),
			"死亡原因必须可读：{:?}",
			transport.dead_reason()
		);

		drop(transport);
		let _ = std::fs::remove_dir_all(&dir);
	}

	/// F1：**同一份材料可以反复 bind**（每次重建 = 新平面），证书不变。
	///
	/// 这就是“重建 Transport 不必让每台设备重做完整 TLS 握手”的机制：rustls
	/// `ClientConfig`（含会话恢复缓存的 ticket store）挂在 `TransportMaterial` 上，
	/// 跨重建复用；每个平面只重新 socket/Endpoint。
	#[tokio::test]
	async fn reusable_material_binds_several_planes_with_the_same_certificate() {
		let dir = temp_data_dir("material_reuse");
		let material =
			super::TransportMaterial::load(&dir, "dev-mat", "acct-mat").expect("material");
		let first = material.bind(0).expect("first plane");
		let second = material.bind(0).expect("second plane");
		assert_eq!(
			first.local_cert_der, second.local_cert_der,
			"重建必须复用同一份证书材料（TOFU 指纹不能变）"
		);
		assert!(first.local_port().is_ok() && second.local_port().is_ok());
		assert!(!first.is_unusable() && !second.is_unusable());
		first.shutdown();
		second.shutdown();
		drop((first, second));
		let _ = std::fs::remove_dir_all(&dir);
	}
}
