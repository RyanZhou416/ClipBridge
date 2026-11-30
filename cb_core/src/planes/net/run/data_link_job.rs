// cb_core/src/planes/net/run/data_link_job.rs
//
// SIZE-session 阶段 4（纯移动，零行为变更）：从 `planes/net/run.rs` 原样搬来的 C1
// 数据连接建立/回退段落 —— `try_send_transfer_request` / `fallback_to_control` /
// `establish_data_link_and_request` 与两个拨号预算常量。函数体逐字未改，只把三个
// 函数的可见性从"`run` 模块私有"放宽到 `pub(super)`（搬进子模块后父模块仍要调用）。
//
// `DataLinkJob`（主循环构造的上下文）留在 `run.rs`：子模块可以直接读父模块的私有字段，
// 因此不需要为搬动它而放宽任何字段可见性。

use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use super::DataLinkJob;

use crate::session::{SessionActor, SessionCmd, SessionHandle, SessionKind, SessionRole};

/// 建立一条数据连接（拨号 + 完整应用层握手）的总预算。
///
/// 局域网 QUIC + OPAQUE 正常在 100~300 ms；5 s 只是兜底。超时后本次传输
/// 回退到控制连接，绝不让调用方（`ensure_content_cached`）无限等待。
const DATA_LINK_DIAL_TIMEOUT: Duration = Duration::from_secs(3);
const DATA_LINK_ONLINE_TIMEOUT: Duration = Duration::from_secs(5);

/// 把 `RequestTransfer` 投递给某个会话；队列已关闭时把 `reply_tx` 还回来，
/// 让调用方可以回退到控制连接或在本地报错（绝不把调用方永久挂在 oneshot 上）。
pub(super) async fn try_send_transfer_request(
	handle: &SessionHandle,
	item_id: String,
	file_id: Option<String>,
	reply_tx: oneshot::Sender<anyhow::Result<String>>,
) -> Result<(), oneshot::Sender<anyhow::Result<String>>> {
	let cmd = SessionCmd::RequestTransfer {
		item_id,
		file_id,
		reply_tx,
	};
	match handle.ctrl_tx.send(cmd).await {
		Ok(()) => Ok(()),
		Err(mpsc::error::SendError(SessionCmd::RequestTransfer { reply_tx, .. })) => Err(reply_tx),
		Err(_) => unreachable!("仅发送 RequestTransfer，错误命令不可能是别的变体"),
	}
}

/// C1：数据连接不可用时的安全回退——把本次传输交给控制连接。
///
/// 回退是**静默且安全**的：控制连接上的一切语义与引入 C1 之前完全相同，
/// 只是大传输不会得到多 endpoint 的并行收益。
pub(super) async fn fallback_to_control(
	control: &SessionHandle,
	item_id: String,
	file_id: Option<String>,
	reply: oneshot::Sender<anyhow::Result<String>>,
) {
	if let Err(reply_tx) = try_send_transfer_request(control, item_id, file_id, reply).await {
		let _ = reply_tx.send(Err(anyhow::anyhow!(
			"control session command queue closed before transfer request"
		)));
	}
}

/// C1：为一次大传输建立（或失败后重建）数据连接，并把 `ContentGet` 投过去。
///
/// 失败路径统一回退控制连接：数据连接的问题只影响"本次传输用哪条连接"，
/// 不会影响控制会话，也不会让调用方卡死。
pub(super) async fn establish_data_link_and_request(job: DataLinkJob) {
	let DataLinkJob {
		transport,
		pool,
		control,
		peer_id,
		peer_ip,
		peer_port,
		slot,
		data_endpoint,
		local_data_ports,
		config,
		event_sink,
		store,
		cas,
		log_sink,
		tasks,
		item_id,
		file_id,
		total_bytes,
		reply,
	} = job;
	let addr = std::net::SocketAddr::new(peer_ip, peer_port);
	// 1. 从第 `data_endpoint` 个本地数据端点拨号，连到对端通告的数据端口。
	//    连接一旦建立就绑定在这个本地 Endpoint 的 socket/驱动上（负载分摊来源）。
	let connected = tokio::time::timeout(
		DATA_LINK_DIAL_TIMEOUT,
		transport.connect_data(data_endpoint, &addr.to_string()),
	)
	.await;
	let conn = match connected {
		Ok(Ok(conn)) => conn,
		Ok(Err(error)) => {
			pool.mark_failed(&peer_id, slot);
			log_sink.log_warn(
				"Network",
				&format!(
					"C1 data link dial failed: peer={peer_id}, slot={slot}, addr={addr}, error={error}"
				),
				Some(&format!(
					"C1 数据连接拨号失败，回退控制连接: 设备ID={peer_id}，槽位={slot}，地址={addr}，错误={error}"
				)),
			);
			fallback_to_control(&control, item_id, file_id, reply).await;
			return;
		}
		Err(_) => {
			pool.mark_failed(&peer_id, slot);
			log_sink.log_warn(
				"Network",
				&format!(
					"C1 data link dial timed out: peer={peer_id}, slot={slot}, addr={addr}, timeout={DATA_LINK_DIAL_TIMEOUT:?}"
				),
				Some(&format!(
					"C1 数据连接拨号超时，回退控制连接: 设备ID={peer_id}，槽位={slot}，地址={addr}"
				)),
			);
			fallback_to_control(&control, item_id, file_id, reply).await;
			return;
		}
	};
	// 2. 数据连接跑**与控制连接完全相同**的 SessionActor 握手（TLS/OPAQUE/TOFU），
	//    只是标记为 Data：不对外发 PEER_ONLINE/OFFLINE、不进 list_peers。
	let link = SessionActor::spawn_with_sink(
		SessionRole::Client,
		conn,
		config,
		event_sink,
		store,
		cas,
		Some(peer_id.clone()),
		log_sink.clone(),
		SessionKind::Data,
		local_data_ports,
		tasks,
	);
	let deadline = tokio::time::Instant::now() + DATA_LINK_ONLINE_TIMEOUT;
	loop {
		if link.is_online() {
			break;
		}
		if link.is_finished() || link.is_closed() {
			break;
		}
		if tokio::time::Instant::now() >= deadline {
			break;
		}
		tokio::time::sleep(Duration::from_millis(20)).await;
	}

	if !link.is_online() {
		pool.mark_failed(&peer_id, slot);
		let _ = link.try_send_ctrl(SessionCmd::Shutdown);
		log_sink.log_warn(
			"Network",
			&format!("C1 data link handshake failed: peer={peer_id}, slot={slot}, remote={addr}"),
			Some(&format!(
				"C1 数据连接握手失败，回退控制连接: 设备ID={peer_id}，槽位={slot}，远端={addr}"
			)),
		);
		fallback_to_control(&control, item_id, file_id, reply).await;
		return;
	}

	if !pool.mark_created(&peer_id, slot, link.clone()) {
		// 池在此期间被重建（控制连接重连/端口变化）：这条连接已无意义。
		let _ = link.try_send_ctrl(SessionCmd::Shutdown);
		log_sink.log_warn(
			"Network",
			&format!("C1 data link invalidated by pool reset: peer={peer_id}, slot={slot}"),
			Some(&format!(
				"C1 数据连接因连接池重建而作废: 设备ID={peer_id}，槽位={slot}"
			)),
		);
		fallback_to_control(&control, item_id, file_id, reply).await;
		return;
	}

	let local_port = transport
		.data_ports()
		.get(data_endpoint)
		.copied()
		.unwrap_or(0);
	log_sink.log_info(
		"Network",
		&format!(
			"C1 data link established: peer={peer_id}, slot={slot}, local_data_endpoint={data_endpoint}, local_data_port={local_port}, peer_data_port={peer_port}, bytes={total_bytes}"
		),
		Some(&format!(
			"C1 数据连接已建立: 设备ID={peer_id}，槽位={slot}，本地数据端点={data_endpoint}，本地数据端口={local_port}，对端数据端口={peer_port}，字节={total_bytes}"
		)),
	);
	let fallback_item = item_id.clone();
	let fallback_file = file_id.clone();
	if let Err(reply_tx) = try_send_transfer_request(&link, item_id, file_id, reply).await {
		// 连接在握手完成后、投递前死亡：清掉槽位，等下次使用重建。
		pool.mark_failed(&peer_id, slot);
		let _ = link.try_send_ctrl(SessionCmd::Shutdown);
		fallback_to_control(&control, fallback_item, fallback_file, reply_tx).await;
	}
}
