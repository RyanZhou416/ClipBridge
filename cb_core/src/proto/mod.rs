// cb_core/src/proto/mod.rs
//
// 线上协议（§4.3.1 / §4.7.4）：线格式定义与线上常量集中在这里，按子域分文件——
//
// - [`ctrl`]：控制面消息（`CtrlMsg` / `AuthSessionFlags`）
// - [`codec`]：控制流帧（`CBFrame` / `CBFrameCodec`）与通用 postcard 编解码
// - [`transfer`]：数据面区间头（`TransferRange` / `TransferHeader` 与长度前缀线格式）
// - [`limits`]：**线上常量的唯一出处**（帧/头部上限、长度前缀宽度、帧类型标记）
//
// `crate::proto::X` 是对外稳定路径（下面逐个再导出），调用方（`net` / `session` /
// `transport` / `api`）不随内部拆分变化。

pub mod codec;
pub mod ctrl;
pub mod limits;
pub mod transfer;

pub use codec::{postcard_decode, postcard_encode, CBFrame, CBFrameCodec};
pub use ctrl::{AuthSessionFlags, CtrlMsg};
pub use limits::{
	FRAME_TYPE_CTRL, MAX_FRAME_SIZE, MAX_TRANSFER_HEADER_BYTES, MIN_FRAME_LEN,
	TRANSFER_HEADER_LEN_BYTES,
};
pub use transfer::{
	decode_transfer_header_frame, encode_transfer_header_frame, TransferHeader, TransferRange,
};

/// 协议版本号（§4.7.4）。
///
/// **预 v1 阶段固定为 `1`：不承诺跨版本互通，双端必须严格同版本。**
/// 握手闸门（`session/actor.rs` 的 Hello / HelloAck）用 `!=` 直接拒绝不同版本
/// 的对端，不做任何兼容解码，因此**改动线格式不需要递增这个数字**——直接改
/// 格式、双端一起升级即可。只有需要区分"同一版本号下两种行为"时才递增，并且
/// 必须同步 §4.7.4 的版本策略与相关 ADR。
///
/// 历史：下面的编号是**重置前**的协议版本，只作变更追溯用，不再出现在线格式里。
/// - 2：bincode → postcard 之后的首个版本
/// - 3：新增 `CtrlMsg::ContentDenied`（策略拒绝改为非致命）。握手会强制比对版本，
///   老对端在 Hello/HelloAck 阶段即被拒绝，而不是卡在解码失败。
/// - 4（ADR-002 阶段 B1）：控制面/数据面分离。控制流（本条 bidi 流）只承载
///   `CBFrame::Control`；每个传输额外开一条 bidi 数据流，先写
///   `[u32 LE header_len][postcard(TransferHeader)]`，随后直接写文件字节，
///   最后 FIN。旧的 `CBFrame::Data` 帧类型从线格式中删除（版本号已 +1，
///   两端必须同版本，无需兼容旧对端）。
/// - 5（ADR-002 阶段 B2）：一个传输拆成 N 个互不重叠、连续覆盖的子区间，每个
///   子区间一条数据流。`ContentBegin` 增加 `ranges`（发送端的完整区间计划），
///   接收端据此检测缺段/重叠/未声明区间，并在 `ContentEnd` 时确认所有区间
///   都已 FIN。`TransferHeader` 的 `offset` / `length` 语义从"整文件"变为
///   "本子区间"；`sha256` 仍是整文件 hash（与 `ContentBegin.sha256` 一致）。
///   整文件的完整性在接收端 finalize 时按顺序重读临时文件校验（见 ADR-002
///   §4.2 的两种方案与 actor.rs 的注释）。两端必须同版本。
/// - 6（ADR-002 阶段 C1）：多数据端点 + 每 peer 数据连接池。`Hello` / `HelloAck`
///   新增 `data_ports`（按对端希望被连接顺序排列的已绑定数据端口；空列表 =
///   只有控制连接，即旧行为）。发送方（控制连接的 server 端）会按接受顺序
///   轮转这份列表，使并发 peer 落到自己不同的数据 endpoint 上。字段带
///   `#[serde(default)]`，所以解码旧版 payload 不会报错；真正阻止旧对端的是
///   严格相等的版本闸门（与 v3/v4/v5 的既有策略一致）。
pub const PROTOCOL_VERSION: u32 = 1;

#[cfg(test)]
mod tests {
	use super::*;

	fn sample_header(file_id: Option<&str>) -> TransferHeader {
		TransferHeader {
			req_id: "transfer-1".to_string(),
			item_id: "item-1".to_string(),
			file_id: file_id.map(ToString::to_string),
			offset: 0,
			length: 64 * 1024,
			sha256: "a".repeat(64),
			mime: "text/plain".to_string(),
		}
	}

	/// C1（v6）：`Hello` / `HelloAck` 的 `data_ports` 必须能走控制流 JSON 无损
	/// 往返；旧版 payload 缺少该字段时（`#[serde(default)]`）解码为空列表，
	/// 语义等价于"只有控制连接"。
	#[test]
	fn hello_data_ports_roundtrip_and_legacy_default_is_empty() {
		let hello = CtrlMsg::Hello {
			msg_id: Some("m1".into()),
			protocol_version: PROTOCOL_VERSION,
			device_id: "dev-a".into(),
			account_uid: "uid".into(),
			capabilities: vec!["file".into()],
			client_nonce: Some("n1".into()),
			device_name: Some("Dev A".into()),
			data_ports: vec![5001, 5002, 5003],
		};
		let json = serde_json::to_vec(&hello).expect("serialize Hello");
		let decoded: CtrlMsg = serde_json::from_slice(&json).expect("deserialize Hello");
		match decoded {
			CtrlMsg::Hello { data_ports, .. } => assert_eq!(data_ports, vec![5001, 5002, 5003]),
			other => panic!("expected Hello, got {other:?}"),
		}

		let ack = CtrlMsg::HelloAck {
			reply_to: None,
			server_device_id: "dev-b".into(),
			protocol_version: PROTOCOL_VERSION,
			device_name: None,
			data_ports: vec![6001],
		};
		let json = serde_json::to_vec(&ack).expect("serialize HelloAck");
		let decoded: CtrlMsg = serde_json::from_slice(&json).expect("deserialize HelloAck");
		match decoded {
			CtrlMsg::HelloAck { data_ports, .. } => assert_eq!(data_ports, vec![6001]),
			other => panic!("expected HelloAck, got {other:?}"),
		}

		// 旧版（v5）Hello/HelloAck 的 JSON 里没有 data_ports 字段。
		let legacy_hello = r#"{"type":"HELLO","msg_id":null,"protocol_version":5,"device_id":"dev-old","account_uid":"uid","capabilities":[],"client_nonce":null}"#;
		let decoded: CtrlMsg =
			serde_json::from_str(legacy_hello).expect("legacy Hello must decode");
		match decoded {
			CtrlMsg::Hello {
				protocol_version,
				data_ports,
				..
			} => {
				assert_eq!(protocol_version, 5);
				assert_eq!(
					data_ports,
					Vec::<u16>::new(),
					"旧 payload 必须退化为空端口列表"
				);
			}
			other => panic!("expected Hello, got {other:?}"),
		}

		let legacy_ack = r#"{"type":"HELLO_ACK","reply_to":null,"server_device_id":"dev-old","protocol_version":5}"#;
		let decoded: CtrlMsg =
			serde_json::from_str(legacy_ack).expect("legacy HelloAck must decode");
		match decoded {
			CtrlMsg::HelloAck { data_ports, .. } => {
				assert_eq!(
					data_ports,
					Vec::<u16>::new(),
					"旧 payload 必须退化为空端口列表"
				);
			}
			other => panic!("expected HelloAck, got {other:?}"),
		}

		// K=1（没有数据端点）时空列表不写进 JSON：线格式只多出协议版本的变化。
		let quiet = CtrlMsg::Hello {
			msg_id: None,
			protocol_version: PROTOCOL_VERSION,
			device_id: "dev-quiet".into(),
			account_uid: "uid".into(),
			capabilities: Vec::new(),
			client_nonce: None,
			device_name: None,
			data_ports: Vec::new(),
		};
		let json = serde_json::to_string(&quiet).expect("serialize empty-port Hello");
		assert!(
			!json.contains("data_ports"),
			"空端口列表必须从线格式中省略: {json}"
		);
	}

	/// F4（体验债）：`Hello`/`HelloAck` 的 `device_name` 走控制流 JSON 无损往返；
	/// 旧对端（无此字段）解出 `None`，本端没有名字时也不写进线格式。
	#[test]
	fn hello_device_name_roundtrip_and_legacy_default_is_none() {
		let hello = CtrlMsg::Hello {
			msg_id: None,
			protocol_version: PROTOCOL_VERSION,
			device_id: "dev-a".into(),
			account_uid: "uid".into(),
			capabilities: Vec::new(),
			client_nonce: None,
			device_name: Some("书房的笔记本".into()),
			data_ports: Vec::new(),
		};
		let json = serde_json::to_string(&hello).expect("serialize Hello");
		assert!(
			json.contains("device_name"),
			"有名字时必须写进线格式: {json}"
		);
		match serde_json::from_str::<CtrlMsg>(&json).expect("deserialize Hello") {
			CtrlMsg::Hello { device_name, .. } => {
				assert_eq!(device_name.as_deref(), Some("书房的笔记本"));
			}
			other => panic!("expected Hello, got {other:?}"),
		}

		// 旧对端（payload 里没有 device_name）：必须照常解码成 None，握手不失败。
		// 直接删掉已序列化 JSON 中的该字段来模拟旧线格式 —— 不在本文件里再写一份
		// 手写事件 JSON（G10：`"type"` 字面量只允许出现在 `api/events.rs`）。
		let mut without_name = serde_json::to_value(&hello).expect("serialize Hello to value");
		without_name
			.as_object_mut()
			.expect("Hello JSON is an object")
			.remove("device_name");
		match serde_json::from_value::<CtrlMsg>(without_name).expect("legacy Hello must decode") {
			CtrlMsg::Hello { device_name, .. } => assert_eq!(
				device_name, None,
				"缺 device_name 的旧 payload 必须解出 None（不能解码失败）"
			),
			other => panic!("expected Hello, got {other:?}"),
		}

		// 本端没有名字（None）：线格式不出现该字段（与旧版逐字一致）。
		let quiet = CtrlMsg::HelloAck {
			reply_to: None,
			server_device_id: "srv".into(),
			protocol_version: PROTOCOL_VERSION,
			device_name: None,
			data_ports: Vec::new(),
		};
		let json = serde_json::to_string(&quiet).expect("serialize quiet HelloAck");
		assert!(
			!json.contains("device_name"),
			"None 必须从线格式中省略: {json}"
		);
	}

	/// 版本号是握手闸门的一部分：§4.7.4 规定预 v1 不承诺互通，因此重置为 1，
	/// 双端必须严格同版本（真正的闸门在 `session/actor.rs` 的 `!=` 比较）。
	///
	/// 测试名沿用历史命名（C1 曾把它推到 v6）；断言值随 §4.7.4 重置，
	/// "用例集合不变"要求保留原函数名。
	#[test]
	fn protocol_version_bumped_for_c1() {
		assert_eq!(PROTOCOL_VERSION, 1);
	}

	/// `TransferHeader` 必须能通过 postcard 无损往返（含 `Option::Some/None` 两种
	/// `file_id`），且长度前缀与负载长度一致。这是 B1 数据流唯一的应用层编解码，
	/// 用 socket-free 测试覆盖。
	#[test]
	fn transfer_header_postcard_roundtrip() {
		for file_id in [None, Some("file-7")] {
			let header = sample_header(file_id);
			let frame = encode_transfer_header_frame(&header).expect("encode header");

			let declared = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
			assert_eq!(
				declared,
				frame.len() - TRANSFER_HEADER_LEN_BYTES,
				"长度前缀必须等于 postcard 负载长度"
			);

			let decoded = decode_transfer_header_frame(&frame).expect("decode header");
			assert_eq!(decoded, header);
		}
	}

	/// 头部的长度前缀是安全边界：截断/超长/零长度都必须报错，而不是分配或 panic。
	#[test]
	fn transfer_header_frame_rejects_malformed_input() {
		let frame = encode_transfer_header_frame(&sample_header(None)).unwrap();

		// 截断的长度前缀
		assert!(decode_transfer_header_frame(&frame[..2]).is_err());
		// 截断的负载
		assert!(decode_transfer_header_frame(&frame[..frame.len() - 1]).is_err());
		// 长度前缀为 0
		assert!(decode_transfer_header_frame(&0u32.to_le_bytes()).is_err());
		// 长度前缀超过上限
		let mut oversized = Vec::new();
		oversized.extend_from_slice(&((MAX_TRANSFER_HEADER_BYTES + 1) as u32).to_le_bytes());
		oversized.extend_from_slice(&[0u8; 8]);
		assert!(decode_transfer_header_frame(&oversized).is_err());
	}

	/// 控制流仍使用原有 `[u32 LE len][type=1][json]` 分帧；B1 起 TYPE=2（旧
	/// Data 帧）必须被拒绝，避免半新半旧的线格式被静默接受。
	#[test]
	fn control_stream_roundtrips_and_rejects_legacy_data_frames() {
		use bytes::BytesMut;
		use tokio_util::codec::{Decoder, Encoder};

		let msg = CtrlMsg::ContentEnd {
			req_id: "transfer-1".to_string(),
		};
		let mut codec = CBFrameCodec;
		let mut buf = BytesMut::new();
		codec
			.encode(CBFrame::Control(Box::new(msg)), &mut buf)
			.expect("encode control frame");
		assert_eq!(buf[4], FRAME_TYPE_CTRL);

		let decoded = codec.decode(&mut buf).expect("decode control frame");
		assert!(matches!(
			decoded,
			Some(CBFrame::Control(inner)) if matches!(*inner, CtrlMsg::ContentEnd { .. })
		));

		// 旧 Data 帧：Type=0x02。长度 3 = Type + 2 字节 ID 长度。
		let mut legacy = BytesMut::new();
		legacy.extend_from_slice(&3u32.to_le_bytes());
		legacy.extend_from_slice(&[0x02, 0x00, 0x00]);
		assert!(
			codec.decode(&mut legacy).is_err(),
			"legacy Data frames must be rejected on the control stream"
		);
	}

	/// F10：长度前缀为 0/1 的控制帧必须返回 Err（`len == 0` 会让后续
	/// `src[0]` / `split_off(1)` 落在空 `BytesMut` 上）；截断帧仍返回 `Ok(None)` 等更多字节。
	#[test]
	fn zero_length_and_truncated_control_frames_never_panic() {
		use bytes::BytesMut;
		use tokio_util::codec::Decoder;

		let mut codec = CBFrameCodec;

		// [u32 len = 0]：最坏情况，直接索引 `src[0]` 会 panic。
		let mut zero = BytesMut::from(&[0u8, 0, 0, 0][..]);
		assert!(
			codec.decode(&mut zero).is_err(),
			"len=0 must be a decode error, not a panic"
		);

		// len=1 只有 Type 字节，低于最小帧长度。
		let mut one = BytesMut::from(&[1u8, 0, 0, 0, FRAME_TYPE_CTRL][..]);
		assert!(
			codec.decode(&mut one).is_err(),
			"len=1 must be a decode error"
		);

		// 截断的负载：必须 Ok(None)（等待更多字节）而不是 panic。
		let mut truncated = BytesMut::from(&[5u8, 0, 0, 0, FRAME_TYPE_CTRL, b'{'][..]);
		assert!(codec.decode(&mut truncated).unwrap().is_none());

		// 长度前缀本身截断。
		let mut short_prefix = BytesMut::from(&[0u8, 0][..]);
		assert!(codec.decode(&mut short_prefix).unwrap().is_none());
	}

	/// B2 的区间计划必须能随 `ContentBegin` 走控制流 JSON 无损往返；`TransferRange`
	/// 自身的 postcard 编解码（数据流头之外的潜在用途）同样要稳定。
	#[test]
	fn content_begin_range_plan_roundtrips() {
		let ranges = vec![
			TransferRange {
				offset: 0,
				length: 1024,
			},
			TransferRange {
				offset: 1024,
				length: 2048,
			},
		];
		let msg = CtrlMsg::ContentBegin {
			req_id: "transfer-2".to_string(),
			item_id: "item-2".to_string(),
			file_id: None,
			total_bytes: 3072,
			sha256: "b".repeat(64),
			mime: "application/octet-stream".to_string(),
			ranges: ranges.clone(),
		};

		let json = serde_json::to_vec(&msg).expect("serialize ContentBegin");
		let decoded: CtrlMsg = serde_json::from_slice(&json).expect("deserialize ContentBegin");
		match decoded {
			CtrlMsg::ContentBegin {
				ranges: decoded_ranges,
				total_bytes,
				..
			} => {
				assert_eq!(decoded_ranges, ranges);
				assert_eq!(total_bytes, 3072);
			}
			other => panic!("expected ContentBegin, got {other:?}"),
		}

		let bytes = postcard_encode(&ranges).expect("postcard encode ranges");
		let decoded_ranges: Vec<TransferRange> =
			postcard_decode(&bytes).expect("postcard decode ranges");
		assert_eq!(decoded_ranges, ranges);
	}

	/// 区间重叠判定：相邻边界不算重叠、零长度区间不算重叠、包含/部分交叉都算。
	#[test]
	fn transfer_range_overlap_boundaries() {
		let a = TransferRange {
			offset: 10,
			length: 10,
		};
		assert!(!a.overlaps(&TransferRange {
			offset: 20,
			length: 10
		}));
		assert!(!a.overlaps(&TransferRange {
			offset: 0,
			length: 10
		}));
		assert!(!a.overlaps(&TransferRange {
			offset: 12,
			length: 0
		}));
		assert!(a.overlaps(&TransferRange {
			offset: 19,
			length: 2
		}));
		assert!(a.overlaps(&TransferRange {
			offset: 11,
			length: 1
		}));
		assert!(a.overlaps(&TransferRange {
			offset: 0,
			length: 100
		}));
		assert_eq!(a.end(), 20);
		assert_eq!(
			TransferRange {
				offset: u64::MAX,
				length: 1
			}
			.end(),
			u64::MAX,
			"offset+length 必须饱和，不能溢出"
		);
	}
}
