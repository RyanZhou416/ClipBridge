// cb_core/src/transport/socket.rs
//
// t27（G4a）机械拆分：UDP socket 绑定与内核收发缓冲设置。

use std::net::{SocketAddr, UdpSocket};

use anyhow::{Context, Result};

use super::tuning::QUIC_SOCKET_BUFFER_BYTES;

/// 绑定 UDP socket 并把收发缓冲抬到 [`QUIC_SOCKET_BUFFER_BYTES`]。
///
/// 为什么必须自己建 socket：quinn 的 `Endpoint::server(addr)` 内部直接
/// `UdpSocket::bind`，没有任何设置 `SO_RCVBUF`/`SO_SNDBUF` 的入口，Windows
/// 默认 64 KiB 的接收缓冲在 jumbo 下会先丢包（见常量注释）。`Endpoint::new`
/// （quinn 0.11.12 签名：`new(config, server_config, socket, runtime)`）允许
/// 传入预先绑定好的 `std::net::UdpSocket`，所以这里先 bind、再用 `socket2`
/// 设置缓冲，最后交给 quinn。
///
/// 失败策略：设置缓冲失败只告警、不阻断启动——它影响的是 jumbo 吞吐，不是
/// 正确性；绑定失败仍然返回错误。
pub(super) fn bind_udp_socket(addr: SocketAddr) -> Result<UdpSocket> {
	let socket = UdpSocket::bind(addr)
		.with_context(|| format!("failed to bind QUIC UDP socket at {addr}"))?;
	configure_udp_socket_buffers(&socket);
	Ok(socket)
}

/// 设置 `SO_SNDBUF` / `SO_RCVBUF` 并记录**内核实际生效**的值。
///
/// Windows/macOS 可能不按请求值兑现（内核会取整/翻倍/受上限约束），所以
/// `getsockopt` 回读的值比请求值更有诊断意义；这里用 eprintln 打在启动日志里
/// （本模块没有 LogSink 依赖，Transport 构造只发生一次，不会刷屏）。
fn configure_udp_socket_buffers(socket: &UdpSocket) {
	// socket2 的 `SockRef` 只借用底层句柄，不会关闭 socket，也不改变所有权。
	let sock = socket2::SockRef::from(socket);

	if let Err(error) = sock.set_send_buffer_size(QUIC_SOCKET_BUFFER_BYTES) {
		eprintln!(
			"[Transport] 设置 SO_SNDBUF={QUIC_SOCKET_BUFFER_BYTES} 失败（继续用系统默认）: {error}"
		);
	}
	if let Err(error) = sock.set_recv_buffer_size(QUIC_SOCKET_BUFFER_BYTES) {
		eprintln!(
			"[Transport] 设置 SO_RCVBUF={QUIC_SOCKET_BUFFER_BYTES} 失败（继续用系统默认）: {error}"
		);
	}

	let effective_send = sock.send_buffer_size();
	let effective_recv = sock.recv_buffer_size();
	eprintln!(
		"[Transport] UDP socket buffers: 请求 {QUIC_SOCKET_BUFFER_BYTES} B \
		 (SO_SNDBUF 生效={effective_send:?}, SO_RCVBUF 生效={effective_recv:?})"
	);
}
