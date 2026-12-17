//! `cb/ctrl/1` 信封与消息体编解码（主文档 §3.4）。底层 CBOR 见 `wire_cbor`，
//! 数据面请求 / 响应头见 `wire_blob`；两者通过本模块重导出。

use ciborium::Value;

use crate::api::error::CoreError;
use crate::identity::space::WRAPPED_ACCOUNT_LEN;
use crate::net::protocol::opaque::MAX_OPAQUE_MESSAGE_BYTES;
use crate::net::protocol::sanitize_display_text;
use crate::net::protocol::wire_cbor::{
	bad, check_heads, decode_heads, decode_ops, encode_heads, encode_ops, protocol, vmap, Fields,
};
use crate::net::protocol::wire_task::{
	check_task_message, decode_task_message, encode_task_message,
};
use crate::net::protocol::{close_code_retryable, error_code_retryable, sanitize_device_name};
use crate::runtime::budget::{CTRL_POSTAUTH_MAX_FRAME_BYTES, MAX_SYNC_BATCH_OPS};

pub use crate::net::protocol::wire_blob::{
	validate_chunk_ranges, BlobRequest, BlobResponse, ChunkRange, TransferRef,
};
pub use crate::net::protocol::wire_cbor::{
	decode_frame, decode_strict_cbor, encode_canonical_cbor, encode_frame, WireDecodeError,
	WireOpEntry, WireVectorHead, MAX_VECTOR_HEADS,
};
pub use crate::net::protocol::wire_task::{TaskControlCode, TaskFileOffer};

const MAX_DISPLAY_TEXT_BYTES: usize = 256;
const MIN_OPLOG_CIPHERTEXT_BYTES: usize = 1 + 24 + 16;
const MAX_SPACE_ID_BYTES: usize = 64;

/// 控制面信封与全部已知消息体（整数键映射见 §3.4.2–§3.4.6）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireEnvelope {
	pub id: u64,
	pub re: Option<u64>,
	pub msg: CtrlMessage,
}

/// 控制面消息体；未识别类型码统一保留为 `Unknown`，由调用方忽略并计数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CtrlMessage {
	Hello {
		min_protocol_version: u32,
		max_protocol_version: u32,
		capabilities: u64,
		device_name: String,
		nonce: [u8; 32],
		account_id_hash: [u8; 32],
		pair_ticket_nonce: Option<[u8; 32]>,
		account_key_epoch: Option<u64>,
	},
	HelloAck {
		selected_version: u32,
		capabilities: u64,
		nonce: [u8; 32],
		device_name: String,
		account_id_hash: [u8; 32],
		account_key_epoch: Option<u64>,
	},
	OpaqueMsg1(Vec<u8>),
	OpaqueMsg2(Vec<u8>),
	OpaqueMsg3(Vec<u8>),
	KeyConfirm([u8; 32]),
	Ping(u64),
	Pong(u64),
	SpaceKeyOffer {
		space_id: String,
		space_key_id: [u8; 16],
		space_epoch: u64,
		created_ms: u64,
		wrapped_by_account: Vec<u8>,
	},
	SpaceKeyAck {
		space_id: String,
		space_key_id: [u8; 16],
		space_epoch: u64,
		accepted: bool,
		code: Option<u32>,
		key_check: Option<[u8; 32]>,
	},
	OpLogVector {
		space_id: String,
		heads: Vec<WireVectorHead>,
	},
	OpLogBatch {
		space_id: String,
		space_key_id: [u8; 16],
		ops: Vec<WireOpEntry>,
	},
	OpLogAck {
		space_id: String,
		status: u8,
		heads: Vec<WireVectorHead>,
		code: Option<u32>,
	},
	SnapshotMeta,
	TaskOffer {
		task_id: String,
		files: Vec<TaskFileOffer>,
		total_bytes: u64,
		created_ts_ms: i64,
	},
	TaskReply {
		task_id: String,
		accepted: bool,
		code: Option<u32>,
		message: Option<String>,
	},
	TaskFileDone {
		task_id: String,
		file_index: u32,
		blake3_hex: String,
	},
	TaskControl {
		task_id: String,
		action: TaskControlCode,
		reason: Option<String>,
	},
	Error {
		code: u32,
		message: Option<String>,
	},
	Close {
		code: u32,
		reason: Option<String>,
	},
	Unknown {
		msg_type: u32,
	},
}

fn is_known_type(msg_type: u32) -> bool {
	matches!(
		msg_type,
		0x01..=0x08 | 0x10..=0x15 | 0x20..=0x23 | 0x7E | 0x7F
	)
}

fn check_space_id(space_id: &str) -> Result<(), &'static str> {
	if space_id.is_empty() || space_id.len() > MAX_SPACE_ID_BYTES {
		return Err("space_id must be 1..=64 UTF-8 bytes");
	}
	Ok(())
}

fn check_message(message: &CtrlMessage) -> Result<(), &'static str> {
	if let Some(result) = check_task_message(message) {
		return result;
	}
	match message {
		CtrlMessage::Hello {
			min_protocol_version,
			max_protocol_version,
			..
		} if min_protocol_version > max_protocol_version => {
			Err("hello min_protocol_version must not exceed max_protocol_version")
		}
		CtrlMessage::OpaqueMsg1(payload)
		| CtrlMessage::OpaqueMsg2(payload)
		| CtrlMessage::OpaqueMsg3(payload)
			if payload.len() > MAX_OPAQUE_MESSAGE_BYTES =>
		{
			Err("opaque payload exceeds 8192 bytes")
		}
		CtrlMessage::SpaceKeyOffer {
			space_id,
			wrapped_by_account,
			..
		} => {
			check_space_id(space_id)?;
			if wrapped_by_account.len() != WRAPPED_ACCOUNT_LEN {
				return Err("wrapped_by_account must be 73 bytes");
			}
			Ok(())
		}
		CtrlMessage::SpaceKeyAck {
			space_id,
			accepted,
			code,
			key_check,
			..
		} => {
			check_space_id(space_id)?;
			if *accepted && key_check.is_none() {
				return Err("accepted SpaceKeyAck requires key_check");
			}
			if !*accepted && code.is_none() {
				return Err("rejected SpaceKeyAck requires code");
			}
			Ok(())
		}
		CtrlMessage::OpLogVector { space_id, heads } => {
			check_space_id(space_id)?;
			check_heads(heads)
		}
		CtrlMessage::OpLogBatch { space_id, ops, .. } => {
			check_space_id(space_id)?;
			if ops.is_empty() || ops.len() > MAX_SYNC_BATCH_OPS {
				return Err("ops must contain 1..=128 entries");
			}
			for op in ops {
				if op.seq == 0 || op.ciphertext.len() < MIN_OPLOG_CIPHERTEXT_BYTES {
					return Err("op entry is invalid");
				}
			}
			Ok(())
		}
		CtrlMessage::OpLogAck {
			space_id,
			status,
			heads,
			code,
		} => {
			check_space_id(space_id)?;
			if *status > 2 {
				return Err("OpLogAck status must be 0, 1 or 2");
			}
			if *status != 0 && code.is_none() {
				return Err("non-zero OpLogAck status requires code");
			}
			check_heads(heads)
		}
		CtrlMessage::Unknown { msg_type } if is_known_type(*msg_type) => {
			Err("unknown message must not reuse a known type code")
		}
		_ => Ok(()),
	}
}

fn display_value(value: &Option<String>) -> Option<Value> {
	value
		.as_ref()
		.map(|text| Value::from(sanitize_display_text(text, MAX_DISPLAY_TEXT_BYTES)))
}

fn display_field(fields: &Fields<'_>, key: u64) -> Result<Option<String>, WireDecodeError> {
	Ok(fields
		.opt(key, Fields::text)?
		.map(|text| sanitize_display_text(&text, MAX_DISPLAY_TEXT_BYTES)))
}

fn encode_message(message: &CtrlMessage) -> Result<(u32, Value), CoreError> {
	check_message(message).map_err(|reason| CoreError::InvalidArgument {
		reason: reason.to_owned(),
	})?;
	if let Some(encoded) = encode_task_message(message) {
		return Ok(encoded);
	}
	let encoded = match message {
		CtrlMessage::Hello {
			min_protocol_version,
			max_protocol_version,
			capabilities,
			device_name,
			nonce,
			account_id_hash,
			pair_ticket_nonce,
			account_key_epoch,
		} => (
			0x01,
			vmap(vec![
				(1, Some(Value::from(*min_protocol_version))),
				(2, Some(Value::from(*max_protocol_version))),
				(3, Some(Value::from(*capabilities))),
				(4, Some(Value::from(sanitize_device_name(device_name)))),
				(5, Some(Value::from(nonce.as_slice()))),
				(6, Some(Value::from(account_id_hash.as_slice()))),
				(
					7,
					pair_ticket_nonce
						.as_ref()
						.map(|nonce| Value::from(nonce.as_slice())),
				),
				(8, account_key_epoch.map(Value::from)),
			]),
		),
		CtrlMessage::HelloAck {
			selected_version,
			capabilities,
			nonce,
			device_name,
			account_id_hash,
			account_key_epoch,
		} => (
			0x02,
			vmap(vec![
				(1, Some(Value::from(*selected_version))),
				(2, Some(Value::from(*capabilities))),
				(3, Some(Value::from(nonce.as_slice()))),
				(4, Some(Value::from(sanitize_device_name(device_name)))),
				(5, Some(Value::from(account_id_hash.as_slice()))),
				(6, account_key_epoch.map(Value::from)),
			]),
		),
		CtrlMessage::OpaqueMsg1(payload) => {
			(0x03, vmap(vec![(1, Some(Value::from(payload.as_slice())))]))
		}
		CtrlMessage::OpaqueMsg2(payload) => {
			(0x04, vmap(vec![(1, Some(Value::from(payload.as_slice())))]))
		}
		CtrlMessage::OpaqueMsg3(payload) => {
			(0x05, vmap(vec![(1, Some(Value::from(payload.as_slice())))]))
		}
		CtrlMessage::KeyConfirm(mac) => (0x06, vmap(vec![(1, Some(Value::from(mac.as_slice())))])),
		CtrlMessage::Ping(seq) => (0x07, vmap(vec![(1, Some(Value::from(*seq)))])),
		CtrlMessage::Pong(seq) => (0x08, vmap(vec![(1, Some(Value::from(*seq)))])),
		CtrlMessage::SpaceKeyOffer {
			space_id,
			space_key_id,
			space_epoch,
			created_ms,
			wrapped_by_account,
		} => (
			0x10,
			vmap(vec![
				(1, Some(Value::from(space_id.as_str()))),
				(2, Some(Value::from(space_key_id.as_slice()))),
				(3, Some(Value::from(*space_epoch))),
				(4, Some(Value::from(*created_ms))),
				(5, Some(Value::from(wrapped_by_account.as_slice()))),
			]),
		),
		CtrlMessage::SpaceKeyAck {
			space_id,
			space_key_id,
			space_epoch,
			accepted,
			code,
			key_check,
		} => (
			0x11,
			vmap(vec![
				(1, Some(Value::from(space_id.as_str()))),
				(2, Some(Value::from(space_key_id.as_slice()))),
				(3, Some(Value::from(*space_epoch))),
				(4, Some(Value::from(*accepted))),
				(5, code.map(Value::from)),
				(
					6,
					key_check
						.as_ref()
						.map(|value| Value::from(value.as_slice())),
				),
			]),
		),
		CtrlMessage::OpLogVector { space_id, heads } => (
			0x12,
			vmap(vec![
				(1, Some(Value::from(space_id.as_str()))),
				(2, Some(encode_heads(heads))),
			]),
		),
		CtrlMessage::OpLogBatch {
			space_id,
			space_key_id,
			ops,
		} => (
			0x13,
			vmap(vec![
				(1, Some(Value::from(space_id.as_str()))),
				(2, Some(Value::from(space_key_id.as_slice()))),
				(3, Some(encode_ops(ops))),
			]),
		),
		CtrlMessage::OpLogAck {
			space_id,
			status,
			heads,
			code,
		} => (
			0x14,
			vmap(vec![
				(1, Some(Value::from(space_id.as_str()))),
				(2, Some(Value::from(*status))),
				(3, Some(encode_heads(heads))),
				(4, code.map(Value::from)),
			]),
		),
		CtrlMessage::SnapshotMeta => (0x15, vmap(Vec::new())),
		CtrlMessage::TaskOffer { .. }
		| CtrlMessage::TaskReply { .. }
		| CtrlMessage::TaskFileDone { .. }
		| CtrlMessage::TaskControl { .. } => unreachable!("handled by encode_task_message"),
		CtrlMessage::Error { code, message } => (
			0x7E,
			vmap(vec![
				(1, Some(Value::from(*code))),
				(2, display_value(message)),
				(3, Some(Value::from(error_code_retryable(*code)))),
			]),
		),
		CtrlMessage::Close { code, reason } => (
			0x7F,
			vmap(vec![
				(1, Some(Value::from(*code))),
				(2, display_value(reason)),
				(3, Some(Value::from(close_code_retryable(*code)))),
			]),
		),
		CtrlMessage::Unknown { msg_type } => (*msg_type, vmap(Vec::new())),
	};
	Ok(encoded)
}

fn decode_message(msg_type: u32, body: &Value) -> Result<CtrlMessage, WireDecodeError> {
	if let Some(decoded) = decode_task_message(msg_type, body) {
		return decoded;
	}
	let fields = Fields::new(body)?;
	let message = match msg_type {
		0x01 => CtrlMessage::Hello {
			min_protocol_version: fields.u32(1)?,
			max_protocol_version: fields.u32(2)?,
			capabilities: fields.u64(3)?,
			device_name: sanitize_device_name(&fields.text(4)?),
			nonce: fields.b32(5)?,
			account_id_hash: fields.b32(6)?,
			pair_ticket_nonce: fields.opt(7, Fields::b32)?,
			account_key_epoch: fields.opt(8, Fields::u64)?,
		},
		0x02 => CtrlMessage::HelloAck {
			selected_version: fields.u32(1)?,
			capabilities: fields.u64(2)?,
			nonce: fields.b32(3)?,
			device_name: sanitize_device_name(&fields.text(4)?),
			account_id_hash: fields.b32(5)?,
			account_key_epoch: fields.opt(6, Fields::u64)?,
		},
		0x03 => CtrlMessage::OpaqueMsg1(fields.bytes(1)?),
		0x04 => CtrlMessage::OpaqueMsg2(fields.bytes(1)?),
		0x05 => CtrlMessage::OpaqueMsg3(fields.bytes(1)?),
		0x06 => CtrlMessage::KeyConfirm(fields.b32(1)?),
		0x07 => CtrlMessage::Ping(fields.u64(1)?),
		0x08 => CtrlMessage::Pong(fields.u64(1)?),
		0x10 => CtrlMessage::SpaceKeyOffer {
			space_id: fields.text(1)?,
			space_key_id: fields.b16(2)?,
			space_epoch: fields.u64(3)?,
			created_ms: fields.u64(4)?,
			wrapped_by_account: fields.bytes(5)?,
		},
		0x11 => CtrlMessage::SpaceKeyAck {
			space_id: fields.text(1)?,
			space_key_id: fields.b16(2)?,
			space_epoch: fields.u64(3)?,
			accepted: fields.bool(4)?,
			code: fields.opt(5, Fields::u32)?,
			key_check: fields.opt(6, Fields::b32)?,
		},
		0x12 => CtrlMessage::OpLogVector {
			space_id: fields.text(1)?,
			heads: decode_heads(fields.value(2)?)?,
		},
		0x13 => CtrlMessage::OpLogBatch {
			space_id: fields.text(1)?,
			space_key_id: fields.b16(2)?,
			ops: decode_ops(fields.value(3)?)?,
		},
		0x14 => CtrlMessage::OpLogAck {
			space_id: fields.text(1)?,
			status: fields.u8(2)?,
			heads: decode_heads(fields.value(3)?)?,
			code: fields.opt(4, Fields::u32)?,
		},
		0x15 => CtrlMessage::SnapshotMeta,
		0x7E => CtrlMessage::Error {
			code: fields.u32(1)?,
			message: display_field(&fields, 2)?,
		},
		0x7F => CtrlMessage::Close {
			code: fields.u32(1)?,
			reason: display_field(&fields, 2)?,
		},
		_ => return Ok(CtrlMessage::Unknown { msg_type }),
	};
	if let Err(reason) = check_message(&message) {
		return Err(bad(reason));
	}
	Ok(message)
}

/// 编码完整信封：`{1: t, 2: id, 3?: re, 4: body}`。
pub fn encode_envelope(envelope: &WireEnvelope) -> Result<Vec<u8>, CoreError> {
	if envelope.id == 0 {
		return Err(CoreError::InvalidArgument {
			reason: "envelope id must be >= 1".to_owned(),
		});
	}
	let (msg_type, body) = encode_message(&envelope.msg)?;
	encode_canonical_cbor(&vmap(vec![
		(1, Some(Value::from(msg_type))),
		(2, Some(Value::from(envelope.id))),
		(3, envelope.re.map(Value::from)),
		(4, Some(body)),
	]))
}

/// 解码单个 CBOR 信封负载（不含 4 字节帧前缀）；绝对上限为认证后 256 KiB。
pub fn decode_envelope(bytes: &[u8]) -> Result<WireEnvelope, WireDecodeError> {
	if bytes.len() > CTRL_POSTAUTH_MAX_FRAME_BYTES {
		return Err(WireDecodeError::FrameTooLarge {
			limit_bytes: CTRL_POSTAUTH_MAX_FRAME_BYTES,
			actual_bytes: bytes.len(),
		});
	}
	let value = decode_strict_cbor(bytes)
		.map_err(|error| protocol(format!("invalid envelope CBOR: {error}")))?;
	let fields = Fields::new(&value).map_err(|_| protocol("envelope must be a CBOR map"))?;
	let msg_type = fields
		.u32(1)
		.map_err(|_| protocol("envelope is missing a u32 message type"))?;
	let id = fields
		.u64(2)
		.map_err(|_| protocol("envelope is missing a u64 id"))?;
	if id == 0 {
		return Err(protocol("envelope id must be >= 1"));
	}
	let re = fields
		.opt(3, Fields::u64)
		.map_err(|_| protocol("envelope re must be a u64"))?;
	let body = fields
		.value(4)
		.map_err(|_| protocol("envelope is missing body"))?;
	if !matches!(body, Value::Map(_)) {
		return Err(protocol("envelope body must be a CBOR map"));
	}
	let msg = decode_message(msg_type, body)?;
	Ok(WireEnvelope { id, re, msg })
}
