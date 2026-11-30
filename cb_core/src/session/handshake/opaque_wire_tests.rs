// cb_core/src/session/handshake/opaque_wire_tests.rs
//
// SIZE-session 阶段 2（纯移动，零行为变更）：从 `session/handshake.rs` 原样搬来的
// `#[cfg(test)] mod opaque_wire_tests` 模块体；模块路径与用例名完全不变。

use super::{opaque_decode, opaque_encode};
use crate::crypto::{
	p2p_get_server_registration, CbClientLogin, CbServerLogin, DefaultCipherSuite,
};
use opaque_ke::{ClientLoginFinishParameters, ServerLoginParameters};
use rand::rngs::OsRng;

/// 走序列化往返跑完整 OPAQUE 握手（ke1/ke2/ke3 都编码成字节再解回来），
/// 证明新的 postcard 编码能正确承载 opaque-ke 的消息类型 —— 而不只是内存里传递。
/// 这是 bincode 1.3 → 2.0.1 → postcard 两次迁移后，唯一直接覆盖该线路径的测试。
#[test]
fn opaque_handshake_through_serialization() {
	let password = "user_secret_key_123456";
	let (server_setup, server_rec) = p2p_get_server_registration(password).unwrap();

	let mut client_rng = OsRng;
	let client_start = CbClientLogin::start(&mut client_rng, password.as_bytes()).unwrap();

	// ke1: client → server
	let ke1_bytes = opaque_encode(&client_start.message).unwrap();
	let ke1: opaque_ke::CredentialRequest<DefaultCipherSuite> = opaque_decode(&ke1_bytes).unwrap();

	let mut server_rng = OsRng;
	let server_start = CbServerLogin::start(
		&mut server_rng,
		&server_setup,
		Some(server_rec),
		ke1,
		b"clipbridge-user",
		ServerLoginParameters::default(),
	)
	.expect("Server failed to start session");

	// ke2: server → client
	let ke2_bytes = opaque_encode(&server_start.message).unwrap();
	let ke2: opaque_ke::CredentialResponse<DefaultCipherSuite> = opaque_decode(&ke2_bytes).unwrap();

	let client_finish = client_start
		.state
		.finish(
			&mut client_rng,
			password.as_bytes(),
			ke2,
			ClientLoginFinishParameters::default(),
		)
		.expect("Client failed to finish session");

	// ke3: client → server
	let ke3_bytes = opaque_encode(&client_finish.message).unwrap();
	let ke3: opaque_ke::CredentialFinalization<DefaultCipherSuite> =
		opaque_decode(&ke3_bytes).unwrap();

	let server_finish = server_start
		.state
		.finish(ke3, ServerLoginParameters::default())
		.expect("Server failed to verify client");

	assert_eq!(client_finish.session_key, server_finish.session_key);

	// 同一消息重复编码必须字节稳定（否则对端校验/幂等会出问题）
	assert_eq!(
		ke1_bytes,
		opaque_encode(
			&opaque_decode::<opaque_ke::CredentialRequest<DefaultCipherSuite>>(&ke1_bytes).unwrap()
		)
		.unwrap()
	);
}

/// 覆盖 Argon2 迁移后的**线程边界**（不需要 socket）：四个 OPAQUE 阶段都按 actor 的
/// 做法把 CPU 部分放进 `spawn_blocking`，让 `ClientLogin`/`ServerLogin` 状态跨线程
/// 移入、序列化消息移出。加密数学本身由 crypto.rs 的测试覆盖，这里只验证
/// "状态是 Send、换线程后握手仍能走完"—— 正是本次改动唯一可能出错的地方。
#[tokio::test]
async fn opaque_login_phases_survive_spawn_blocking() {
	use opaque_ke::{CredentialFinalization, CredentialRequest, CredentialResponse};

	let password = "user_secret_key_123456";
	let caller_thread = std::thread::current().id();

	// 阶段 1：客户端 start（状态跨线程回到 async 侧 + KE1 字节）。
	let password_owned = password.to_string();
	let (client_state, ke1_bytes) = tokio::task::spawn_blocking(move || {
		let mut rng = OsRng;
		let start = CbClientLogin::start(&mut rng, password_owned.as_bytes()).unwrap();
		(start.state, opaque_encode(&start.message).unwrap())
	})
	.await
	.expect("client start blocking task must not panic");

	let ke1: CredentialRequest<DefaultCipherSuite> = opaque_decode(&ke1_bytes).unwrap();

	// 阶段 2：服务端 start（首次登录的注册 Argon2 + KE2 全部留在阻塞池里）。
	let password_owned = password.to_string();
	let (server_state, ke2_bytes) = tokio::task::spawn_blocking(move || {
		let (setup, rec) = p2p_get_server_registration(&password_owned).unwrap();
		let mut rng = OsRng;
		let start = CbServerLogin::start(
			&mut rng,
			&setup,
			Some(rec),
			ke1,
			b"clipbridge-user",
			ServerLoginParameters::default(),
		)
		.unwrap();
		(start.state, opaque_encode(&start.message).unwrap())
	})
	.await
	.expect("server start blocking task must not panic");

	let ke2: CredentialResponse<DefaultCipherSuite> = opaque_decode(&ke2_bytes).unwrap();

	// 阶段 3：客户端 finish（真正的 Argon2id KSF）——状态移入，只有 KE3 出来。
	let password_owned = password.to_string();
	let ke3_bytes = tokio::task::spawn_blocking(move || {
		// 阻塞池线程 ≠ 调用方 async 线程：这是 KSF 已离开 tokio worker 的直接证据。
		assert_ne!(std::thread::current().id(), caller_thread);
		let mut rng = OsRng;
		let finish = client_state
			.finish(
				&mut rng,
				password_owned.as_bytes(),
				ke2,
				ClientLoginFinishParameters::default(),
			)
			.unwrap();
		opaque_encode(&finish.message).unwrap()
	})
	.await
	.expect("client finish blocking task must not panic");

	// 阶段 4：服务端 finish —— 状态移入，会话密钥在闭包内 drop。
	let ke3: CredentialFinalization<DefaultCipherSuite> = opaque_decode(&ke3_bytes).unwrap();
	tokio::task::spawn_blocking(move || {
		server_state
			.finish(ke3, ServerLoginParameters::default())
			.expect("server must verify the client across the blocking boundary");
	})
	.await
	.expect("server finish blocking task must not panic");
}
