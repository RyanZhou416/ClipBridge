// cb_core/src/session/handshake/opaque.rs
//
// SIZE-session 阶段 2（纯移动，零行为变更）：从 `session/handshake.rs` 的 `impl SessionActor`
// 原样搬来的四个 OPAQUE 阶段（含原地的"KSF 必须离开 tokio worker"审计注释）。
// 方法体逐字未改；把同一个类型拆成多个 `impl` 块不改变任何语义。

use super::*;

impl SessionActor {
	// --- OPAQUE Core Logic (v3.0.0 Fixed) ---
	// (Existing Opaque methods omitted for brevity as they are unchanged from previous context)
	// Please ensure start_opaque_login, handle_opaque_response, handle_opaque_start,
	// handle_opaque_finish, perform_tofu_check_async, transition_to_online, tick_heartbeat
	// are kept exactly as they were in the input file.

	// 【并发审计修复】OPAQUE 的 Argon2id(19MiB, t=2) 绝不能跑在 tokio worker 上：
	// 实测单次客户端登录的 KSF 约 40~60ms；服务端首次登录（`p2p_get_server_registration`
	// 现算注册记录，之后命中 crypto.rs 的缓存）约 80~120ms。这些纯 CPU 调用过去直接
	// 落在 actor 的 select 主循环里，会卡住复用同一 worker 的其他会话任务 —— 重连风暴时
	// 互相拖慢，甚至把心跳拖到超时。现在四个 OPAQUE 阶段的 CPU 部分全部丢给
	// `spawn_blocking`，async 侧只保留状态机推进与发送，线格式/状态机完全不变。
	//
	// 注意：真正的 Argon2 在 `ClientLogin::finish`（`get_password_derived_key`）与
	// `handle_opaque_start` 的注册流程里；`ClientLogin::start`/`ServerLogin::start`
	// 本身较轻，但为了让四步共用同一条"CPU 在阻塞池"的边界也一并包进去。
	pub(crate) async fn start_opaque_login(&mut self) -> Result<()> {
		// 只跨线程传 owned 数据：密码 String 进，ClientLogin 状态 + 已序列化 KE1 出。
		// F15：跨线程副本用 `SecretString` 包装，闭包结束时（含错误路径）擦除。
		let password = crate::api::SecretString::new(self.config.account_password.clone());
		let (state, payload) = tokio::task::spawn_blocking(move || {
			let mut rng = OsRng;
			let start_result = CbClientLogin::start(&mut rng, password.expose().as_bytes())
				.map_err(|e| anyhow::anyhow!("OPAQUE start failed: {e:?}"))?;
			let payload = opaque_encode(&start_result.message)?;
			Ok::<_, anyhow::Error>((start_result.state, payload))
		})
		.await
		.context("OPAQUE client start blocking task failed")??;
		self.opaque_client_state = Some(state);
		self.send_ctrl(CtrlMsg::OpaqueStart {
			msg_id: Some(uuid::Uuid::new_v4().to_string()),
			reply_to: None,
			opaque: payload,
		})
		.await?;
		self.update_state(SessionState::Handshaking(HandshakeStep::OpaqueResponse));
		Ok(())
	}

	pub(crate) async fn handle_opaque_response(&mut self, response_bytes: &[u8]) -> Result<()> {
		ensure_handshake_step(
			&self.state,
			&HandshakeStep::OpaqueResponse,
			"OpaqueResponse",
		)?;
		let client_state = self
			.opaque_client_state
			.take()
			.ok_or_else(|| anyhow::anyhow!("Protocol error: Missing client state"))?;
		// KSF 就在这里的 `finish` 里：状态/密码/服务端响应移进阻塞池，
		// 只把序列化好的 KE3 字节带回来（session_key 在闭包内用完即擦除）。
		let password = crate::api::SecretString::new(self.config.account_password.clone());
		let server_response: opaque_ke::CredentialResponse<DefaultCipherSuite> =
			opaque_decode(response_bytes)
				.map_err(|_| anyhow::anyhow!("Invalid OpaqueResponse bytes"))?;
		let payload = tokio::task::spawn_blocking(move || {
			let mut rng = OsRng;
			let mut finish_result = client_state
				.finish(
					&mut rng,
					password.expose().as_bytes(),
					server_response,
					ClientLoginFinishParameters::default(),
				)
				.map_err(|e| anyhow::anyhow!("OPAQUE finish failed: {e:?}"))?;
			// F15：session_key / export_key 是明文密钥材料，用完立即擦除
			// （`message` 还要发给对端，不能一起擦）。
			finish_result.session_key.as_mut_slice().zeroize();
			finish_result.export_key.as_mut_slice().zeroize();
			opaque_encode(&finish_result.message)
		})
		.await
		.context("OPAQUE client finish blocking task failed")??;
		self.send_ctrl(CtrlMsg::OpaqueFinish {
			msg_id: Some(uuid::Uuid::new_v4().to_string()),
			reply_to: None,
			opaque: payload,
		})
		.await?;
		self.update_state(SessionState::Handshaking(HandshakeStep::WaitingAuthOk));
		Ok(())
	}

	pub(crate) async fn handle_opaque_start(&mut self, start_bytes: &[u8]) -> Result<()> {
		// 服务端只接受首个 OpaqueStart：重复发送不能覆盖已生成的 server state。
		ensure_handshake_step(&self.state, &HandshakeStep::OpaqueStart, "OpaqueStart")?;
		// 首次登录的 80~120ms 主要花在 `p2p_get_server_registration`（内部跑 Argon2id）；
		// 它和 `ServerLogin::start` 一起放进同一个阻塞任务，闭包内完成反序列化与 KE2 编码。
		// F15：密码副本用 `SecretString` 包装，闭包结束时擦除。
		let password = crate::api::SecretString::new(self.config.account_password.clone());
		let start_bytes = start_bytes.to_vec();
		let (state, payload) = tokio::task::spawn_blocking(move || {
			let identifier = b"clipbridge-user";
			let (server_setup, server_rec) = p2p_get_server_registration(password.expose())?;
			let client_message: opaque_ke::CredentialRequest<DefaultCipherSuite> =
				opaque_decode(&start_bytes)
					.map_err(|_| anyhow::anyhow!("Invalid OpaqueStart bytes"))?;
			let mut rng = OsRng;
			let start_result = CbServerLogin::start(
				&mut rng,
				&server_setup,
				Some(server_rec),
				client_message,
				identifier,
				ServerLoginParameters::default(),
			)
			.map_err(|e| anyhow::anyhow!("OPAQUE server start failed: {e:?}"))?;
			let payload = opaque_encode(&start_result.message)?;
			Ok::<_, anyhow::Error>((start_result.state, payload))
		})
		.await
		.context("OPAQUE server start blocking task failed")??;
		self.opaque_server_state = Some(state);
		self.send_ctrl(CtrlMsg::OpaqueResponse {
			msg_id: Some(uuid::Uuid::new_v4().to_string()),
			reply_to: None,
			opaque: payload,
		})
		.await?;
		self.update_state(SessionState::Handshaking(HandshakeStep::OpaqueFinish));
		Ok(())
	}

	pub(crate) async fn handle_opaque_finish(&mut self, finish_bytes: &[u8]) -> Result<()> {
		// 必须先有 OpaqueStart（状态 OpaqueFinish）；乱序 Finish 直接拒绝。
		ensure_handshake_step(&self.state, &HandshakeStep::OpaqueFinish, "OpaqueFinish")?;
		let server_state = self
			.opaque_server_state
			.take()
			.ok_or_else(|| anyhow::anyhow!("Protocol error: Missing server state"))?;
		// 服务端 finish 不跑 KSF，但仍包含 HMAC/群运算；同样移出 worker。
		// 会话密钥在闭包内生成，F15：用后立即擦除，而不是无痕 drop。
		let finish_bytes = finish_bytes.to_vec();
		tokio::task::spawn_blocking(move || -> Result<()> {
			let client_message: opaque_ke::CredentialFinalization<DefaultCipherSuite> =
				opaque_decode(&finish_bytes)
					.map_err(|_| anyhow::anyhow!("Invalid OpaqueFinish bytes"))?;
			let mut finish_result = server_state
				.finish(client_message, ServerLoginParameters::default())
				.map_err(|e| anyhow::anyhow!("Authentication failed: {e:?}"))?;
			// F15：这是服务器侧唯一持有的 session_key，绝不能随普通 drop 留在内存里。
			finish_result.session_key.as_mut_slice().zeroize();
			Ok(())
		})
		.await
		.context("OPAQUE server finish blocking task failed")??;
		self.update_state(SessionState::AccountVerified);
		Ok(())
	}
}
