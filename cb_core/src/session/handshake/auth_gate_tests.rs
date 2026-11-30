// cb_core/src/session/handshake/auth_gate_tests.rs
//
// SIZE-session 阶段 2（纯移动，零行为变更）：从 `session/handshake.rs` 原样搬来的
// `#[cfg(test)] mod auth_gate_tests` 模块体；模块路径与用例名完全不变。

use super::{ctrl_is_pre_auth_allowed, ctrl_msg_kind};
use crate::proto::{AuthSessionFlags, CtrlMsg, TransferRange, PROTOCOL_VERSION};

/// 未完成 OPAQUE 之前，任何业务消息都必须被认证闸门拒绝。
#[test]
fn business_messages_are_not_allowed_before_auth() {
	let business = [
		CtrlMsg::ItemDelete {
			msg_id: None,
			item_id: "item-1".into(),
		},
		CtrlMsg::ContentGet {
			msg_id: Some("t-1".into()),
			item_id: "item-1".into(),
			file_id: None,
			offset: None,
		},
		CtrlMsg::ContentBegin {
			req_id: "t-1".into(),
			item_id: "item-1".into(),
			file_id: None,
			total_bytes: 1,
			sha256: "00".into(),
			mime: "text/plain".into(),
			ranges: vec![TransferRange {
				offset: 0,
				length: 1,
			}],
		},
		CtrlMsg::ContentEnd {
			req_id: "t-1".into(),
		},
		CtrlMsg::ContentCancel {
			req_id: "t-1".into(),
			reason: "test".into(),
		},
		// 策略拒绝属于业务面：未认证时同样必须被认证闸门拦下
		CtrlMsg::ContentDenied {
			req_id: "t-1".into(),
			code: "PEER_POLICY_DENIED".into(),
			message: None,
		},
	];
	for msg in business {
		assert!(
			!ctrl_is_pre_auth_allowed(&msg),
			"{} 必须在认证前被拒绝",
			ctrl_msg_kind(&msg)
		);
	}
}

/// 握手/协议控制消息在认证前必须放行，否则 OPAQUE 流程无法完成。
#[test]
fn handshake_messages_are_allowed_before_auth() {
	let handshake = [
		CtrlMsg::Hello {
			msg_id: None,
			protocol_version: PROTOCOL_VERSION,
			device_id: "dev".into(),
			account_uid: "uid".into(),
			capabilities: Vec::new(),
			client_nonce: None,
			data_ports: Vec::new(),
		},
		CtrlMsg::HelloAck {
			reply_to: None,
			server_device_id: "srv".into(),
			protocol_version: PROTOCOL_VERSION,
			data_ports: Vec::new(),
		},
		CtrlMsg::OpaqueStart {
			msg_id: None,
			reply_to: None,
			opaque: Vec::new(),
		},
		CtrlMsg::OpaqueResponse {
			msg_id: None,
			reply_to: None,
			opaque: Vec::new(),
		},
		CtrlMsg::OpaqueFinish {
			msg_id: None,
			reply_to: None,
			opaque: Vec::new(),
		},
		CtrlMsg::AuthOk {
			reply_to: None,
			session_flags: AuthSessionFlags {
				account_verified: true,
			},
		},
		CtrlMsg::AuthFail {
			reply_to: None,
			code: "test".into(),
		},
		CtrlMsg::Ping {
			msg_id: None,
			ts: 0,
		},
		CtrlMsg::Pong {
			reply_to: None,
			ts: 0,
		},
		CtrlMsg::Error {
			reply_to: None,
			code: "test".into(),
			message: None,
		},
		CtrlMsg::Close {
			msg_id: None,
			reason: "test".into(),
		},
	];
	for msg in handshake {
		assert!(
			ctrl_is_pre_auth_allowed(&msg),
			"{} 必须允许在认证前处理",
			ctrl_msg_kind(&msg)
		);
	}
}
