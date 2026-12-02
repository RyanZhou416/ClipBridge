// cb_core/src/planes/net/supervisor/plane.rs
//
// 网络平面的**可重入工厂**（F1 / §4.4.8）：一次 `Transport` 生命周期的全部初始化。
//
// 为什么必须只有一份：quinn 的端点**无法复活**（`EndpointDriver` drop 之后
// `accept()` 恒返回 `Ready(None)`），所以“端点死亡 → 恢复”只能重建 Transport。
// 首启（`Core::try_init` 的 net 组）与重建循环（[`super::run_supervisor`]）如果各写
// 一份“建 Transport + 绑端口 + 起 mDNS + 起 accept loop”，重建路径会悄悄偏离首启
// 路径：端口规则、mDNS 注册、入站会话上限、C1 数据端点……任何一处漏掉都表现为
// “自愈后少了一半能力”，而且极难在评审里看出来。这里把整段初始化收成一个函数，
// 两条路径都调它。
//
// 线程与运行时**不在这里**：监督器线程（`cb-net-manager`）只建一次运行时，每次
// 重建都在同一个运行时里重新建平面（见 `supervisor::spawn_net_supervisor`）。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tokio::sync::mpsc;

use super::super::data_link::DataPool;
use super::super::host::drive_accept_loop;
use super::super::limits::{
	resolve_max_control_sessions, MAX_CONTROL_SESSIONS_ENV, MAX_INBOUND_CONTROL_SESSIONS,
};
use super::super::NetManager;

use crate::api::{CoreConfig, CoreEventSink};
use crate::cas::Cas;
use crate::discovery::DiscoveryService;
use crate::logs::LogSink;
use crate::planes::store::StoreHandle;
use crate::runtime::CoreTasks;
use crate::transport::TransportMaterial;

/// 平面初始化的**跨重建不变**依赖。
///
/// “不变”是设计约束而不是巧合：重建只允许替换 Transport/mDNS/会话这些**端点
/// 相关**的东西。`instance_id`（事件 sink）、store/cas（DB/CAS 句柄）、
/// `trusted_peers`/`peer_rules`（DB 行）以及 rustls 的进程级 TLS 会话缓存都必须
/// 原样复用——把 store/cas 一起重建就等于“重启整个 Core”，那会丢 instance_id、
/// 让外壳误判 Core 重建并清空本地投影。
pub(crate) struct PlaneDeps {
	pub(crate) config: CoreConfig,
	pub(crate) store: StoreHandle,
	pub(crate) cas: Cas,
	pub(crate) tasks: CoreTasks,
	/// 会话 actor 的历史 JSON 事件出口（`PEER_ONLINE`/`PEER_OFFLINE` 等走这里）。
	pub(crate) event_sink: Arc<dyn CoreEventSink>,
	pub(crate) log_sink: LogSink,
	/// 监督器的跨重建共享状态：`NetManager::health()` 用它补“重建了几次/最近原因”。
	pub(crate) status: Arc<super::NetSupervisorStatus>,
	/// **跨重建复用**的传输层材料（证书 + rustls/QUIC 配置）。
	///
	/// 懒加载 + 成功后缓存：首次建平面时构造一次，之后每次重建直接复用——尤其
	/// 是 rustls `ClientConfig` 的**会话恢复缓存**，重建后不必让每台设备重做完整
	/// 握手。加载失败只影响这一轮（按失败计入退避），下一轮会重新尝试。
	pub(crate) material: std::sync::Mutex<Option<Arc<TransportMaterial>>>,
}

/// 懒加载传输层材料并缓存（失败只影响这一轮，下一轮重建会重新尝试）。
///
/// 缓存的是 `Arc<TransportMaterial>`：它在**所有重建之间共享**，因此 rustls
/// `ClientConfig` 的会话恢复缓存（session ticket store）不会被重建清空。
fn load_transport_material(
	cache: &std::sync::Mutex<Option<Arc<TransportMaterial>>>,
	config: &CoreConfig,
) -> Result<Arc<TransportMaterial>, String> {
	let mut guard = cache
		.lock()
		.unwrap_or_else(std::sync::PoisonError::into_inner);
	if let Some(material) = guard.as_ref() {
		return Ok(Arc::clone(material));
	}
	let material =
		TransportMaterial::load(&config.data_dir, &config.device_id, &config.account_uid)
			.map_err(|error| format!("transport material init failed: {error:#}"))?;
	let material = Arc::new(material);
	*guard = Some(Arc::clone(&material));
	Ok(material)
}

/// 建一个**可运行**的网络平面：Transport（绑端口）→ mDNS 发现 → 控制/数据 accept
/// loop → `NetManager`。
///
/// 返回 `Err(reason)` 表示本次初始化失败（端口被占、mDNS 起不来……）：调用方
/// （监督器）按一次失败计入退避并重试，**不会**把 Core 拖进 panic。
///
/// 必须在 tokio 运行时上下文内调用：`TransportMaterial::bind` 把 quinn 端点驱动
/// 任务 spawn 到当前运行时，accept loop 也通过 [`CoreTasks`] 登记到当前运行时。
pub(super) fn spawn_net_plane(deps: &PlaneDeps) -> Result<NetManager, String> {
	let PlaneDeps {
		config,
		store,
		cas,
		tasks,
		event_sink,
		log_sink,
		status,
		material,
	} = deps;

	// 1. 传输层材料（证书 + rustls/QUIC 配置）：**跨重建复用**，只在首次成功时构造。
	let material = match load_transport_material(material, config) {
		Ok(material) => material,
		Err(error) => {
			log_sink.log_error(
				"Network",
				&format!("Transport material (cert/TLS) initialization failed: {error}"),
				Some(&format!("传输层材料（证书/TLS）初始化失败: {error}")),
				Some(&error.clone()),
			);
			return Err(error);
		}
	};
	// 2. Transport：绑定控制端口（0 = 自动分配）+ C1 额外数据端点。
	let transport = match material.bind(0) {
		Ok(transport) => Arc::new(transport),
		Err(error) => {
			log_sink.log_error(
				"Network",
				&format!("Transport initialization failed: {error}"),
				Some(&format!("传输层初始化失败: {error}")),
				Some(&error.to_string()),
			);
			return Err(format!("transport init failed: {error}"));
		}
	};
	let port = transport.local_port().unwrap_or(0);
	let is_ipv4 = transport.is_ipv4();
	log_sink.log_info(
		"Network",
		&format!("Transport initialized, local port: {port}, IPv4: {is_ipv4}"),
		Some(&format!(
			"传输层已初始化，本地端口: {port}，IPv4: {is_ipv4}"
		)),
	);

	// 2. mDNS 发现（发布自己 + 监听同账号设备）。
	let (disc_tx, disc_rx) = mpsc::channel(32);
	let discovery = match DiscoveryService::spawn(config, port, disc_tx) {
		Ok(discovery) => discovery,
		Err(error) => {
			log_sink.log_error(
				"Network",
				&format!("mDNS discovery service failed to start: {error}"),
				Some(&format!("mDNS 发现服务启动失败: {error}")),
				Some(&error.to_string()),
			);
			// 端点必须显式关闭：否则半建的 Transport 会把端口/驱动任务留到下一次重建。
			transport.shutdown();
			return Err(format!("mDNS discovery failed to start: {error}"));
		}
	};
	log_sink.log_info(
		"Network",
		&format!("mDNS discovery service started, listening on port: {port}"),
		Some(&format!("mDNS 发现服务已启动，监听端口: {port}")),
	);

	// 3a. 控制端点 accept loop（N1 + N3）。
	//
	// - accept/握手在独立任务里驱动：主循环不会被别的分支取消，半开连接不会被吞（N3）；
	// - 端点死亡时 loop 退出、channel 关闭，主循环据此 fail-fast，而不是在 `None`
	//   上空转（N1）。
	let (control_accept_tx, control_accept_rx) = mpsc::channel(32);
	{
		let accept_transport = transport.clone();
		let state_transport = transport.clone();
		tasks.spawn(async move {
			drive_accept_loop(
				move || {
					let transport = accept_transport.clone();
					async move { transport.accept().await }
				},
				control_accept_tx,
				move || state_transport.is_unusable(),
			)
			.await;
		});
	}

	// 3b. C1：为每个数据 endpoint 启动独立的 accept loop。
	//
	// 每个 loop 只认领一个 Endpoint 的入站连接（quinn 每个 Endpoint 本来就有独立的
	// socket/接收循环，正是 ADR-002 §5.3 收益的来源）。连接在这里只完成 QUIC 握手，
	// 随后交给主循环 spawn 正常的 SessionActor（TLS/OPAQUE/TOFU 与控制会话完全相同）。
	let (data_accept_tx, data_accept_rx) = mpsc::channel(32);
	for slot in 0..transport.data_endpoint_count() {
		let accept_transport = transport.clone();
		let state_transport = transport.clone();
		let tx = data_accept_tx.clone();
		tasks.spawn(async move {
			drive_accept_loop(
				move || {
					let transport = accept_transport.clone();
					async move { transport.accept_data(slot).await.map(|conn| (slot, conn)) }
				},
				tx,
				move || state_transport.is_unusable(),
			)
			.await;
		});
	}
	drop(data_accept_tx);

	let local_data_ports = transport.data_ports().to_vec();
	log_sink.log_info(
		"Network",
		&format!(
			"C1 data endpoints ready: count={}, ports={:?}",
			transport.data_endpoint_count(),
			local_data_ports
		),
		Some(&format!(
			"C1 数据端点已就绪: 数量={}，端口={:?}",
			transport.data_endpoint_count(),
			local_data_ports
		)),
	);

	// 4. 入站控制会话上限（F4.1）。
	let max_inbound_control_sessions = {
		let raw = std::env::var(MAX_CONTROL_SESSIONS_ENV).ok();
		let max = resolve_max_control_sessions(raw.as_deref(), MAX_INBOUND_CONTROL_SESSIONS);
		if let Some(raw) = raw.as_deref() {
			log_sink.log_info(
				"Network",
				&format!(
					"Inbound control session limit resolved: max={max}, \
					 {MAX_CONTROL_SESSIONS_ENV}={raw:?}"
				),
				Some(&format!(
					"入站控制会话上限: max={max}，{MAX_CONTROL_SESSIONS_ENV}={raw:?}"
				)),
			);
		}
		max
	};

	// 5. 只读池由命令面句柄派生（全进程只有一份）。
	let store_reader = store.reader();
	// 拨号结果回传通道：拨号在独立任务里跑，主循环只在这里收结果（绝不 await connect）。
	let (dial_tx, dial_rx) = mpsc::channel(32);

	Ok(NetManager {
		config: config.clone(),
		transport,
		discovery,
		store: store.clone(),
		store_reader,
		log_sink: log_sink.clone(),
		cas: cas.clone(),
		sessions: Vec::new(),
		inbound_control_sessions: Vec::new(),
		max_inbound_control_sessions,
		pending_dials: HashSet::new(),
		backoff_map: HashMap::new(),
		known_peers: HashMap::new(),
		known_peer_last_seen_ms: HashMap::new(),
		discovery_rx: disc_rx,
		dial_tx,
		dial_rx,
		event_sink: event_sink.clone(),
		tasks: tasks.clone(),
		data_pool: Arc::new(DataPool::default()),
		data_sessions: Vec::new(),
		control_accept_rx,
		data_accept_rx,
		local_data_ports,
		next_data_port_rotation: 0,
		supervisor_status: Arc::clone(status),
	})
}

#[cfg(test)]
mod tests {
	use super::load_transport_material;
	use std::sync::{Arc, Mutex};

	fn config(dir: &std::path::Path) -> crate::api::CoreConfig {
		let data_dir = dir.to_string_lossy().to_string();
		crate::api::CoreConfig {
			device_id: "dev-material".to_string(),
			device_name: "Material Test".to_string(),
			account_uid: "acct-material".to_string(),
			account_password: "test_password".to_string(),
			data_dir: data_dir.clone(),
			cache_dir: data_dir,
			disable_network: true,
			..Default::default()
		}
	}

	/// F1：材料（证书 + rustls/QUIC 配置）只在**第一次**加载，之后每次重建都拿到
	/// 同一个 `Arc` —— 这正是“TLS 会话恢复缓存跨重建保留”的落点。
	#[test]
	fn transport_material_is_loaded_once_and_reused_across_rebuilds() {
		let dir = tempfile::tempdir().expect("temp dir");
		let config = config(dir.path());
		let cache = Mutex::new(None);

		let first = load_transport_material(&cache, &config).expect("first load");
		let second = load_transport_material(&cache, &config).expect("second load");
		assert!(
			Arc::ptr_eq(&first, &second),
			"重建必须复用同一份传输层材料：新建会丢掉 rustls 的会话恢复缓存"
		);
	}
}
