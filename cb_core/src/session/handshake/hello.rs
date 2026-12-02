// cb_core/src/session/handshake/hello.rs
//
// SIZE-session 阶段 2（纯移动，零行为变更）：从 `session/handshake.rs` 的 `impl SessionActor`
// 原样搬来的 Hello/HelloAck 段落（对端 TLS 指纹提取 + 握手启动）。方法体逐字未改；
// 把同一个类型拆成多个 `impl` 块不改变任何语义。

use super::*;

impl SessionActor {
	/// F4（体验债）：把对端通告的展示名写入与 `SessionHandle` 共享的槽位。
	///
	/// 调用方必须已经过 [`super::sanitize_hello_device_name`]：这里只做存储，不再校验。
	/// `Hello`/`HelloAck` 在握手闸门里各只允许一次（重复消息会被状态机拒绝），
	/// 因此这就是"先到先得"的单写入点。
	pub(crate) fn set_peer_device_name(&mut self, name: Option<String>) {
		let mut lock = self.peer_name.lock().unwrap();
		*lock = name;
	}

	/// F4：当前已知的对端展示名（`PEER_ONLINE.name` 与
	/// `NetManager::get_peers_info` 的 `device_name` 都从这里读）。
	pub(crate) fn peer_device_name(&self) -> Option<String> {
		self.peer_name.lock().unwrap().clone()
	}

	/// F4：本端要通告给对端的展示名（来自配置，同样过白名单 —— 配置里一个
	/// 非法名字不该让本机每次握手都发出非法线格式）。
	pub(crate) fn advertised_device_name(&self) -> Option<String> {
		super::sanitize_hello_device_name(Some(self.config.device_name.as_str()))
	}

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

	/// S1（P0）：服务端 Hello 的身份闸门 —— 拒绝冒充本机 / 空 / 非法 `device_id`。
	///
	/// 通过（`Ok(())`）时调用方继续正常握手；拒绝时这里已经写好日志、回了
	/// `AuthFail` + `Close`，并返回 Err 让 `run_actor` 结束会话（不进入 OPAQUE，
	/// 因此 TOFU 不会把本机 id 钉到攻击者指纹上）。
	pub(crate) async fn reject_invalid_hello_device(
		&mut self,
		msg_id: Option<String>,
		advertised_device_id: &str,
	) -> Result<()> {
		let Some(problem) = hello_device_id_problem(&self.config.device_id, advertised_device_id)
		else {
			return Ok(());
		};
		// 只记录分类 + 长度：对端可控的原始 id 可能是超长/控制字符，绝不能原样
		// 写进日志（日志注入 / 诊断输出污染）。
		self.log_sink.log_error(
			"Session",
			&format!(
				"Hello rejected: advertised device_id is not acceptable (reason={}, device_id_len={}, local_device_id={})",
				problem.as_str(),
				advertised_device_id.len(),
				self.config.device_id
			),
			Some(&format!(
				"拒绝 Hello：对端自称的设备ID不可接受（原因={}，长度={}，本机设备ID={}）",
				problem.as_str(),
				advertised_device_id.len(),
				self.config.device_id
			)),
			Some("HELLO_DEVICE_ID_REJECTED"),
		);
		let _ = self
			.send_ctrl(CtrlMsg::AuthFail {
				reply_to: msg_id,
				code: "HELLO_DEVICE_ID_REJECTED".into(),
			})
			.await;
		let _ = self
			.send_ctrl(CtrlMsg::Close {
				msg_id: None,
				reason: "Device ID rejected".into(),
			})
			.await;
		anyhow::bail!(
			"Hello rejected: {} device_id (local_device_id={}, device_id_len={})",
			problem.as_str(),
			self.config.device_id,
			advertised_device_id.len()
		);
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
					// F4：通告本端展示名（纯展示字段，非法配置丢弃为 None）。
					device_name: self.advertised_device_name(),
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
