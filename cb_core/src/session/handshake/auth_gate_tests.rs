// cb_core/src/session/handshake/auth_gate_tests.rs
//
// SIZE-session 阶段 2（纯移动，零行为变更）：从 `session/handshake.rs` 原样搬来的
// `#[cfg(test)] mod auth_gate_tests` 模块体；模块路径与用例名完全不变。

use super::{
	ctrl_is_pre_auth_allowed, ctrl_msg_kind, hello_device_id_problem, HelloDeviceIdProblem,
};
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
			device_name: None,
			data_ports: Vec::new(),
		},
		CtrlMsg::HelloAck {
			reply_to: None,
			server_device_id: "srv".into(),
			protocol_version: PROTOCOL_VERSION,
			device_name: None,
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

// ---------------------------------------------------------------------------
// S1（P0）：服务端 Hello 不得自称本机 device_id
// ---------------------------------------------------------------------------

/// S1（P0）回归：冒充本机 id 的 Hello 必须在握手入口被拒。
///
/// 攻击链（本用例锁住第一环，也就切断了整条链）：
/// ① 服务端没有拨号目标（`PeerIdentity::with_expected(None)`），
///    `validate_hello_ack_device` 对任何自称 id 都放行；
/// ② 随后 OPAQUE + TOFU `FirstPin` 把"本机 id + 攻击者指纹"写进 `trusted_peers`；
/// ③ `ItemDelete` 的属主判定是纯相等，而本机条目的 `owner_device_id` 就是本机 id
///    → 攻击者软删本机条目并删 blob。
///
/// ②③ 之所以只能在 ① 拦截：③ 的判定本身没有"本机 id 不能来自网络"这条信息
/// （纯相等，见下面第二条断言），一旦身份被固定就再也分不出来了。
#[test]
fn hello_device_id_cannot_impersonate_local_device() {
	// ① 闸门：自称本机 → ImpersonatesLocal（不是接受）。handler 拿到
	//    `Some(problem)` 就回 AuthFail + Close 并 `bail!`（见
	//    `SessionActor::reject_invalid_hello_device`），因此这里返回 Some 等价于
	//    "Hello 被拒、会话不会进入 OPAQUE"。
	let problem = hello_device_id_problem("local-dev", "local-dev")
		.expect("冒充本机的 Hello 必须被识别并拒绝");
	assert_eq!(problem, HelloDeviceIdProblem::ImpersonatesLocal);
	assert_eq!(
		problem.as_str(),
		"impersonates_local_device",
		"拒绝原因必须可诊断（写日志/错误码用）"
	);

	// ③ 说明"为什么不能在后面拦"：属主判定是纯相等，本机 id 一旦被 TOFU 固定，
	//    ItemDelete 就会认这个冒名身份。
	assert!(
		crate::session::meta::item_delete_owner_allowed(Some("local-dev"), "local-dev"),
		"属主判定是纯相等 —— 这正是必须在 Hello 拒绝冒充的原因"
	);

	// 正常远端不受影响。
	assert_eq!(hello_device_id_problem("local-dev", "peer-dev"), None);
}

/// S1（P0）回归：同账号下的空 / 空白 / 超长 / 非法字符 id 一律拒绝。
///
/// 这些字符串会进 `trusted_peers`、日志与事件：空 id 让"谁是设备"语义塌陷，
/// 超长/控制字符污染诊断输出，路径分隔符与 `:` 与元数据 ID 白名单冲突。
#[test]
fn hello_device_id_rejects_empty_and_malformed_ids() {
	let local = "local-dev";
	for (advertised, expected) in [
		("", HelloDeviceIdProblem::Empty),
		("   ", HelloDeviceIdProblem::Empty),
		("\t\n", HelloDeviceIdProblem::Empty),
		// 超长（上限 128 = 与入站元数据 source_device_id 对齐）
		(&"x".repeat(129), HelloDeviceIdProblem::Malformed),
		// 控制字符 / 不可打印 ASCII
		("dev\u{7}", HelloDeviceIdProblem::Malformed),
		("dev\u{1b}[31m", HelloDeviceIdProblem::Malformed),
		// 路径分隔符与 `:`（与元数据 ID 白名单同一策略）
		("dev/../x", HelloDeviceIdProblem::Malformed),
		("dev\\x", HelloDeviceIdProblem::Malformed),
		("dev:1", HelloDeviceIdProblem::Malformed),
		// 首尾空白：`" local-dev"` 是"看起来像本机"的近似 id，必须拒绝
		(" local-dev", HelloDeviceIdProblem::Malformed),
		("local-dev ", HelloDeviceIdProblem::Malformed),
	] {
		assert_eq!(
			hello_device_id_problem(local, advertised),
			Some(expected),
			"非法 Hello device_id 必须被拒绝: {advertised:?}"
		);
	}

	// 边界：恰好 128 字节的合法 id 仍然放行（上限是 `<` 还是 `<=` 的回归点）。
	let max_len_id = "a".repeat(128);
	assert_eq!(hello_device_id_problem(local, &max_len_id), None);
}

/// F4（体验债）：`Hello.device_name` 是**纯展示**字段 —— 非法名字只会被丢弃
/// （`None`），绝不能让握手失败；但也不能把控制字符/超长内容放进事件与 UI。
#[test]
fn hello_device_name_is_discarded_not_fatal() {
	use super::sanitize_hello_device_name;

	// 正常名字：原样保留（含非 ASCII：设备名是用户自己的语言）。
	assert_eq!(
		sanitize_hello_device_name(Some("书房 MacBook")),
		Some("书房 MacBook".to_string())
	);
	// 首尾空白被裁掉，不整条丢弃。
	assert_eq!(
		sanitize_hello_device_name(Some("  Living Room PC  ")),
		Some("Living Room PC".to_string())
	);

	// 非法/无意义：一律 None（不拒绝握手、不截断、不猜）。
	for raw in [
		None,
		Some(""),
		Some("   "),
		Some("\u{7}bell"),
		Some("line\nbreak"),
		Some("\u{1b}[31mred"),
	] {
		assert_eq!(
			sanitize_hello_device_name(raw),
			None,
			"非法 device_name 必须整条丢弃: {raw:?}"
		);
	}

	// 上限边界：64 字节放行、65 字节丢弃（与 MAX_HELLO_DEVICE_NAME_BYTES 对齐）。
	let max_len = "a".repeat(crate::proto::limits::MAX_HELLO_DEVICE_NAME_BYTES);
	assert_eq!(
		sanitize_hello_device_name(Some(&max_len)),
		Some(max_len.clone())
	);
	let too_long = "a".repeat(crate::proto::limits::MAX_HELLO_DEVICE_NAME_BYTES + 1);
	assert_eq!(sanitize_hello_device_name(Some(&too_long)), None);
}
