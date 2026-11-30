// cb_core/src/transport/engine.rs
//
// t27（G4a）机械拆分：Transport 本体（QUIC endpoint 绑定 / 拨号 / 接受 / 关闭）。
// 原样搬自 `transport.rs`（零行为变更）。

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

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
	closed: AtomicBool,
	pub local_cert_der: Vec<u8>,
}

impl Transport {
	/// 创建 Transport 实例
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
		// 0. 本端 QUIC 允许的最大 UDP payload（默认 9000 / jumbo，见
		//    quic_transport_config 的中文说明）。每次构造 Transport 读一次环境变量。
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
		let priv_key_server = priv_key.clone_key(); // PrivateKeyDer 不 Clone，要用 clone_key :contentReference[oaicite:3]{index=3}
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
		// MTU/PMTU 也由同一个函数设置；客户端侧调用完全相同的函数，保证两端
		// 的 max_udp_payload_size / min_mtu / discovery upper_bound 一致。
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

		// 【并发审计修复】客户端此前没有 `TransportConfig`，走的是 quinn 默认的空闲超时
		// （约 30s）；服务端已经按 10s 判定对端死亡。两端不对称会让客户端在服务端早已
		// 放弃之后还挂着一条"僵尸连接"：心跳/业务帧写进已死连接、错误要 ~30s 才暴露，
		// 期间重连退避也被拖慢。这里复用与服务器完全相同的 10s 超时 + 2s keep-alive：
		// 让两端几乎同时判定对端死亡，更快失败、更快重连，不会长期保留僵尸连接。
		let mut client_config = quinn::ClientConfig::new(Arc::new(quic_client));
		client_config.transport_config(Arc::new(quic_transport_config(udp_payload)));

		// 4. Bind
		//
		// 不使用 `Endpoint::server(addr)`：它内部直接 bind，无法在交给 quinn 之前
		// 设置 SO_RCVBUF/SO_SNDBUF。这里自己 bind（同一 socket 同时用于 accept 与
		// connect，所以不存在单独的“客户端临时端口”第二条路径），设置缓冲后用
		// `Endpoint::new` 交给 quinn（0.11.12 签名见 `bind_udp_socket`）。
		let addr = SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), listen_port);
		let socket = bind_udp_socket(addr)?;
		let runtime: Arc<dyn Runtime> = Arc::new(TokioRuntime);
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
		// - K=1 时 `needed == 0`，不 bind 任何额外端口、不通告任何端口，
		//   行为与引入 C1 之前完全一致；
		// - 每个端口先 bind 到临时 `UdpSocket`（设置 8 MiB 缓冲），成功后再交给
		//   独立的 `Endpoint`；被占用的端口跳过，通告的是实际绑定成功的端口。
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

			// bound_ports 与 bound_sockets 一一对应（allocate_data_ports 对每个
			// 候选只询问一次；闭包成功时按同样顺序 push）。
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

		Ok(Self {
			endpoint,
			data_endpoints,
			data_ports,
			closed: AtomicBool::new(false),
			local_cert_der,
		})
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
		self.closed.load(Ordering::Acquire)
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

	pub async fn accept(&self) -> Option<Connection> {
		let incoming = self.endpoint.accept().await?;
		match incoming.await {
			Ok(conn) => Some(conn),
			Err(e) => {
				eprintln!("[Transport] Handshake failed: {e}");
				None
			}
		}
	}

	/// 在第 `slot` 个数据端点上接受入站连接（C1）。
	pub async fn accept_data(&self, slot: usize) -> Option<Connection> {
		let endpoint = self.data_endpoints.get(slot)?;
		let incoming = endpoint.accept().await?;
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
		self.closed.store(true, Ordering::Release);
		self.endpoint.close(0u32.into(), b"shutdown");
		for endpoint in &self.data_endpoints {
			endpoint.close(0u32.into(), b"shutdown");
		}
	}
}
