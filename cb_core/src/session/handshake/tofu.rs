// cb_core/src/session/handshake/tofu.rs
//
// SIZE-session 阶段 2（纯移动，零行为变更）：从 `session/handshake.rs` 的 `impl SessionActor`
// 原样搬来的 TOFU 校验入口与 Online 迁移。方法体逐字未改；把同一个类型拆成多个
// `impl` 块不改变任何语义。

use super::*;

use crate::api::events::CoreEvent;

impl SessionActor {
	/// 服务端在 `OpaqueFinish` 之后、提交对端身份之前执行 TOFU 校验。
	///
	/// 使用 `pending` 而不是 `committed`：身份只有在 TOFU 成功后才允许提交。
	pub(crate) async fn perform_tofu_check_async(&self) -> Result<()> {
		let did = self
			.peer_identity
			.pending()
			.context("missing peer device id before TOFU pin")?
			.to_string();
		tofu_check_and_pin(
			&self.store,
			self.config.account_uid.clone(),
			did,
			self.remote_fingerprint.clone(),
		)
		.await
	}

	pub(crate) fn transition_to_online(&mut self) {
		self.update_state(SessionState::Online);
		// C1：数据会话不对外发 PEER_ONLINE —— 同一设备仍由控制会话代表，
		// 否则外壳会看到设备反复上下线。
		if self.kind == SessionKind::Data {
			return;
		}
		if let Some(did) = self.peer_identity.committed() {
			self.log_sink.log_info(
				"Session",
				&format!("Handshake completed, session online: remote_device_id={did}"),
				Some(&format!("握手已完成，会话在线: 远程设备ID={did}")),
			);
			// 日志只入队（非阻塞），随后触发回调，不存在持锁重入问题
			// C-1：只构造类型化事件；信封/序号由事件泵补。
			// F4：`name` 是对端在 Hello/HelloAck 通告的展示名（已过白名单）；
			// 没有名字时保持省略，外壳按"未知设备"兜底。
			crate::session::events::emit(
				&self.sink,
				&CoreEvent::PeerOnline {
					device_id: did.to_string(),
					name: self.peer_device_name(),
					addr: None,
				},
			);
		}
	}
}
