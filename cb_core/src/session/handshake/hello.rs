// cb_core/src/session/handshake/hello.rs
//
// SIZE-session 阶段 2（纯移动，零行为变更）：从 `session/handshake.rs` 的 `impl SessionActor`
// 原样搬来的 Hello/HelloAck 段落（对端 TLS 指纹提取 + 握手启动）。方法体逐字未改；
// 把同一个类型拆成多个 `impl` 块不改变任何语义。

use super::*;

impl SessionActor {
	/// 从 QUIC 连接的对端证书提取 SHA-256 指纹。
	/// 缺失证书 / 空证书链都返回错误，调用方必须按握手失败处理。
	pub(crate) fn peer_fingerprint(conn: &Connection) -> Result<String> {
		let id = conn
			.peer_identity()
			.ok_or_else(|| anyhow::anyhow!("peer did not present a TLS client certificate"))?;
		let certs = id
			.downcast::<Vec<rustls::pki_types::CertificateDer>>()
			.unwrap_or_default();
		let cert = certs
			.first()
			.ok_or_else(|| anyhow::anyhow!("peer certificate chain is empty"))?;
		Ok(sha256_hex(cert.as_ref()))
	}

	pub(crate) async fn start_handshake(&mut self) -> Result<()> {
		self.log_sink.log_info(
			"Session",
			&format!(
				"Handshake started: role={:?}, protocol_version={}",
				self.role, PROTOCOL_VERSION
			),
			Some(&format!(
				"握手已开始: 角色={:?}，协议版本={}",
				self.role, PROTOCOL_VERSION
			)),
		);

		match self.role {
			SessionRole::Client => {
				self.update_state(SessionState::Handshaking(HandshakeStep::SendingHello));
				let msg = CtrlMsg::Hello {
					msg_id: Some(uuid::Uuid::new_v4().to_string()),
					protocol_version: PROTOCOL_VERSION,
					device_id: self.config.device_id.clone(),
					account_uid: self.config.account_uid.clone(),
					capabilities: vec![
						"text".into(),
						"image".into(),
						"file".into(),
						"data-endpoints-v1".into(),
					],
					client_nonce: Some(uuid::Uuid::new_v4().to_string()),
					// C1：通告本端可被连接的数据端口（空 = 只支持控制连接）。
					data_ports: self.local_data_ports.clone(),
				};
				self.log_sink.log_info(
					"Session",
					&format!(
						"Hello message sent: device_id={}, account_uid={}",
						self.config.device_id, self.config.account_uid
					),
					Some(&format!(
						"Hello 消息已发送: 设备ID={}，账号={}",
						self.config.device_id, self.config.account_uid
					)),
				);
				self.send_ctrl(msg).await?;
				self.update_state(SessionState::Handshaking(HandshakeStep::WaitingForHelloAck));
			}
			SessionRole::Server => {
				self.update_state(SessionState::Handshaking(HandshakeStep::WaitingForHello));
			}
		}
		Ok(())
	}
}
