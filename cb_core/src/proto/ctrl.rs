// cb_core/src/proto/ctrl.rs
//
// 控制面消息（§4.3.1）。线格式见 [`super::codec::CBFrameCodec`]：
// `[u32 LE len][type=0x01][serde_json(CtrlMsg)]`，即控制流只承载 JSON 编码的
// [`CtrlMsg`]，文件字节一律走独立的数据流（见 [`super::transfer`]）。

use super::transfer::TransferRange;
use serde::{Deserialize, Serialize};

// 鉴权成功后的会话标记
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthSessionFlags {
	pub account_verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CtrlMsg {
	// 1. 握手：Hello
	Hello {
		msg_id: Option<String>,
		protocol_version: u32,
		device_id: String,
		account_uid: String,
		capabilities: Vec<String>,
		client_nonce: Option<String>,
		/// F4（体验债）：对端的**展示名**（设备页显示 / `PEER_ONLINE.name`）。
		///
		/// 语义：
		/// - 纯展示字段，**不参与**任何授权/身份判定（身份只认 `device_id` + TOFU 指纹）；
		/// - 可选：`#[serde(default)]` 让旧对端（无此字段）照常握手，解出 `None`；
		/// - 对端可控：消费侧必须过
		///   [`crate::proto::limits::MAX_HELLO_DEVICE_NAME_BYTES`] 与控制字符白名单，
		///   非法即丢弃（见 `session::handshake::sanitize_hello_device_name`）；
		/// - `skip_serializing_if`：本端没有名字时线格式与旧版逐字一致。
		#[serde(default, skip_serializing_if = "Option::is_none")]
		device_name: Option<String>,
		/// C1（v6）：本端通告的连接 endpoint 列表（按希望被连接/使用的顺序）。
		///
		/// 元素语义：
		/// - 非 0：本端已绑定的**数据端口**（`P+1..`），对端可以对它建立独立
		///   QUIC 连接来承载一次大传输；
		/// - `0`（见 `net::data_link` 的 `CONTROL_CONNECTION_SENTINEL`）：表示
		///   "使用已有的控制连接"（真实 UDP 端口不可能是 0）。控制连接也参与
		///   连接池的负载均衡，这样 K 个 endpoint 能被并发 peer 均匀铺满。
		///
		/// - 空列表 = 本端没有额外数据端点（`CB_QUIC_DATA_ENDPOINTS=1`）或旧对端；
		///   对端应退化为单连接（与控制连接相同的行为）。
		///
		/// `#[serde(default)]`：旧版 payload 缺少该字段时解码为空列表，不会让
		/// 解码直接失败（真正拒绝旧对端的是严格的 `protocol_version` 闸门）。
		/// `skip_serializing_if`：空列表不写进 JSON，K=1 时线格式只多出
		/// `protocol_version` 的变化（任务要求的行为等价，见 ADR C1 说明）。
		#[serde(default, skip_serializing_if = "Vec::is_empty")]
		data_ports: Vec<u16>,
	},

	// 2. 握手：HelloAck
	HelloAck {
		reply_to: Option<String>,
		server_device_id: String,
		protocol_version: u32,
		/// F4（体验债）：服务端的展示名；语义与 `Hello.device_name` 完全相同
		/// （纯展示、可选、对端可控，消费侧必须过白名单）。
		#[serde(default, skip_serializing_if = "Option::is_none")]
		device_name: Option<String>,
		/// C1（v6）：服务端通告的 endpoint 列表；server 端会按接受顺序轮转，
		/// 让并发 peer 的第 0 条连接落到自己不同的 endpoint 上。语义与
		/// `Hello.data_ports` 相同（非 0 端口 + 0 控制连接哨兵；空 = 单连接）。
		#[serde(default, skip_serializing_if = "Vec::is_empty")]
		data_ports: Vec<u16>,
	},

	// 3. 鉴权失败
	AuthFail {
		reply_to: Option<String>,
		code: String,
	},

	// --- OPAQUE 流程 (关键修改：opaque 字段改为 Vec<u8>) ---

	// KE1
	OpaqueStart {
		msg_id: Option<String>,
		reply_to: Option<String>,
		opaque: Vec<u8>, // [修改] 从 String 改为 Vec<u8> 以支持真实加密数据
	},

	// KE2
	OpaqueResponse {
		msg_id: Option<String>,
		reply_to: Option<String>,
		opaque: Vec<u8>, // [修改] Vec<u8>
	},

	// KE3
	OpaqueFinish {
		msg_id: Option<String>,
		reply_to: Option<String>,
		opaque: Vec<u8>, // [修改] Vec<u8>
	},

	// --- 鉴权成功 ---
	AuthOk {
		reply_to: Option<String>,
		session_flags: AuthSessionFlags,
	},

	// --- 业务与控制 ---
	Ping {
		msg_id: Option<String>,
		ts: i64,
	},
	Pong {
		reply_to: Option<String>,
		ts: i64,
	},

	// 元数据广播
	ItemMeta {
		msg_id: Option<String>,
		item: crate::api::ItemMeta,
	},

	/// 删除项（本地软删除 + 清理缓存）
	ItemDelete {
		msg_id: Option<String>,
		item_id: String,
	},

	// 通用错误
	Error {
		reply_to: Option<String>,
		code: String,
		message: Option<String>,
	},

	// 关闭连接
	Close {
		msg_id: Option<String>,
		reason: String,
	},

	// --- M3 新增信令 ---
	/// 请求拉取内容 (B -> A)
	ContentGet {
		msg_id: Option<String>,
		item_id: String,
		// 如果是 FileList，这里指定具体要下哪个文件；如果是 Text/Image，这里留空或忽略
		file_id: Option<String>,
		offset: Option<u64>, // 支持断点续传（预留）
	},
	/// 准备发送内容头 (A -> B)
	ContentBegin {
		req_id: String, // 对应 ContentGet.msg_id (即 transfer_id)
		item_id: String,
		file_id: Option<String>,
		total_bytes: u64,
		sha256: String,
		mime: String,
		/// B2：本传输的完整区间计划。发送端保证这些区间两两不重叠、按 `offset`
		/// 升序连续覆盖 `[ranges[0].offset, total_bytes)`；接收端在登记时校验
		/// 空洞/重叠/上限，并在 `ContentEnd` 时要求所有区间都已 FIN。
		///
		/// 空文件（`total_bytes == 0`）计划为空。该字段是 B2 新增的线格式
		/// （重置前的协议版本 5）。
		ranges: Vec<TransferRange>,
	},
	/// 内容传输结束 (A -> B)
	ContentEnd {
		req_id: String,
	},
	/// 取消传输 (双向)
	ContentCancel {
		req_id: String,
		reason: String,
	},
	/// 内容请求被策略拒绝（**非致命**：只影响本次传输，不断开会话）。
	///
	/// 与 `Error` 的区别：`Error` 在对端被视为致命并终止整个会话。用户切换
	/// `share_to_peer` 这类策略不应导致连接反复重建，所以单独用这个变体表达
	/// "这次拉取不允许"；对端应把它转成该 `req_id` 的 TRANSFER_FAILED。
	ContentDenied {
		req_id: String,
		code: String,
		message: Option<String>,
	},
}
