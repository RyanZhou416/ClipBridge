//! 规范化 CBOR、`u32be` 帧封装与整数键字段访问器（主文档 §3.4.1）。

use ciborium::Value;

use crate::api::error::CoreError;
use crate::runtime::budget::MAX_SYNC_BATCH_OPS;

const MAX_CBOR_DEPTH: usize = 32;

/// 信封 / 消息体 / 帧解码错误，对应关闭或 `Error` 映射（§3.4.1）。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WireDecodeError {
	#[error("protocol error: {0}")]
	ProtocolError(String),
	#[error("bad message: {0}")]
	BadMessage(String),
	#[error("frame too large: limit {limit_bytes} bytes, actual {actual_bytes} bytes")]
	FrameTooLarge {
		limit_bytes: usize,
		actual_bytes: usize,
	},
}

pub(crate) fn protocol(reason: impl Into<String>) -> WireDecodeError {
	WireDecodeError::ProtocolError(reason.into())
}

pub(crate) fn bad(reason: impl Into<String>) -> WireDecodeError {
	WireDecodeError::BadMessage(reason.into())
}

fn cbor_error(reason: &str) -> CoreError {
	CoreError::CorruptData {
		reason: reason.to_owned(),
	}
}

/// 规范化 CBOR 编码：整数键 map 按键升序，拒绝 tag / 浮点 / 非整数键 / 重复键。
pub fn encode_canonical_cbor(value: &Value) -> Result<Vec<u8>, CoreError> {
	let normalized = normalize_cbor(value, 0)?;
	let mut out = Vec::new();
	ciborium::ser::into_writer(&normalized, &mut out).map_err(|_| CoreError::Internal {
		reason: "canonical CBOR encoding failed".to_owned(),
	})?;
	Ok(out)
}

fn normalize_cbor(value: &Value, depth: usize) -> Result<Value, CoreError> {
	if depth > MAX_CBOR_DEPTH {
		return Err(cbor_error("CBOR nesting is too deep"));
	}
	Ok(match value {
		Value::Tag(..) => return Err(cbor_error("CBOR tags are not allowed")),
		Value::Float(..) => return Err(cbor_error("CBOR floats are not allowed")),
		Value::Array(items) => {
			let mut normalized = Vec::with_capacity(items.len());
			for item in items {
				normalized.push(normalize_cbor(item, depth + 1)?);
			}
			Value::Array(normalized)
		}
		Value::Map(entries) => {
			let mut pairs: Vec<(u64, Value)> = Vec::with_capacity(entries.len());
			for (key, item) in entries {
				pairs.push((unsigned_key(key)?, normalize_cbor(item, depth + 1)?));
			}
			pairs.sort_by_key(|(key, _)| *key);
			if pairs.windows(2).any(|pair| pair[0].0 == pair[1].0) {
				return Err(cbor_error("CBOR map contains duplicate keys"));
			}
			Value::Map(
				pairs
					.into_iter()
					.map(|(key, item)| (Value::from(key), item))
					.collect(),
			)
		}
		other => other.clone(),
	})
}

fn unsigned_key(key: &Value) -> Result<u64, CoreError> {
	key.as_integer()
		.and_then(|integer| u64::try_from(integer).ok())
		.ok_or_else(|| cbor_error("CBOR map keys must be non-negative integers"))
}

/// 严格解码：单个 CBOR 值、无尾随字节，拒绝 tag / 浮点 / 非整数键 / 重复键。
pub fn decode_strict_cbor(bytes: &[u8]) -> Result<Value, CoreError> {
	let mut remaining: &[u8] = bytes;
	let value: Value = ciborium::de::from_reader(&mut remaining)
		.map_err(|_| cbor_error("CBOR payload is malformed"))?;
	if !remaining.is_empty() {
		return Err(cbor_error("CBOR payload has trailing bytes"));
	}
	validate_cbor(&value, 0)?;
	Ok(value)
}

fn validate_cbor(value: &Value, depth: usize) -> Result<(), CoreError> {
	if depth > MAX_CBOR_DEPTH {
		return Err(cbor_error("CBOR nesting is too deep"));
	}
	match value {
		Value::Tag(..) => Err(cbor_error("CBOR tags are not allowed")),
		Value::Float(..) => Err(cbor_error("CBOR floats are not allowed")),
		Value::Array(items) => {
			for item in items {
				validate_cbor(item, depth + 1)?;
			}
			Ok(())
		}
		Value::Map(entries) => {
			let mut seen: Vec<u64> = Vec::with_capacity(entries.len());
			for (key, item) in entries {
				let key = unsigned_key(key)?;
				if seen.contains(&key) {
					return Err(cbor_error("CBOR map contains duplicate keys"));
				}
				seen.push(key);
				validate_cbor(item, depth + 1)?;
			}
			Ok(())
		}
		_ => Ok(()),
	}
}

/// 帧封装：`u32be(len) || payload`，先检查上限再分配。
pub fn encode_frame(payload: &[u8], max_bytes: usize) -> Result<Vec<u8>, CoreError> {
	if payload.len() > max_bytes {
		return Err(CoreError::TooLarge {
			limit_bytes: max_bytes as u64,
			actual_bytes: payload.len() as u64,
		});
	}
	let Ok(length) = u32::try_from(payload.len()) else {
		return Err(CoreError::TooLarge {
			limit_bytes: u32::MAX as u64,
			actual_bytes: payload.len() as u64,
		});
	};
	let mut frame = Vec::with_capacity(4 + payload.len());
	frame.extend_from_slice(&length.to_be_bytes());
	frame.extend_from_slice(payload);
	Ok(frame)
}

/// 解析完整的一帧：返回负载切片；长度超限为 `FrameTooLarge`，前缀 / 截断 / 尾随为 `ProtocolError`。
pub fn decode_frame(bytes: &[u8], max_bytes: usize) -> Result<&[u8], WireDecodeError> {
	let prefix: [u8; 4] = bytes
		.get(..4)
		.and_then(|head| head.try_into().ok())
		.ok_or_else(|| protocol("frame is shorter than its 4-byte length prefix"))?;
	let length = u32::from_be_bytes(prefix) as usize;
	if length > max_bytes {
		return Err(WireDecodeError::FrameTooLarge {
			limit_bytes: max_bytes,
			actual_bytes: length,
		});
	}
	let end = 4usize
		.checked_add(length)
		.ok_or_else(|| protocol("frame length overflows"))?;
	let payload = bytes
		.get(4..end)
		.ok_or_else(|| protocol("frame payload is truncated"))?;
	if bytes.len() != end {
		return Err(protocol("frames must not carry trailing bytes"));
	}
	Ok(payload)
}

/// 整数键 map 构造器：`None` 字段被省略（对应可选项 / 条件字段）。
pub(crate) fn vmap(pairs: Vec<(u64, Option<Value>)>) -> Value {
	Value::Map(
		pairs
			.into_iter()
			.filter_map(|(key, value)| Some((Value::from(key), value?)))
			.collect(),
	)
}

/// 版本向量 / Ack 的 Head 数量上限（§3.4.4）。
pub const MAX_VECTOR_HEADS: usize = 4096;

/// 信封中的向量头：`origin_id` 严格升序、`max_seq > 0`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireVectorHead {
	pub origin_id: [u8; 32],
	pub max_seq: u64,
}

/// `OpLogBatch` 中的一条操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireOpEntry {
	pub origin_id: [u8; 32],
	pub seq: u64,
	pub hlc_ts_ms: i64,
	pub hlc_counter: u32,
	pub ciphertext: Vec<u8>,
}

pub(crate) fn encode_heads(heads: &[WireVectorHead]) -> Value {
	Value::Array(
		heads
			.iter()
			.map(|head| {
				vmap(vec![
					(1, Some(Value::from(head.origin_id.as_slice()))),
					(2, Some(Value::from(head.max_seq))),
				])
			})
			.collect(),
	)
}

pub(crate) fn encode_ops(ops: &[WireOpEntry]) -> Value {
	Value::Array(
		ops.iter()
			.map(|op| {
				vmap(vec![
					(1, Some(Value::from(op.origin_id.as_slice()))),
					(2, Some(Value::from(op.seq))),
					(3, Some(Value::from(op.hlc_ts_ms))),
					(4, Some(Value::from(op.hlc_counter))),
					(5, Some(Value::from(op.ciphertext.as_slice()))),
				])
			})
			.collect(),
	)
}

pub(crate) fn decode_heads(value: &Value) -> Result<Vec<WireVectorHead>, WireDecodeError> {
	let Value::Array(items) = value else {
		return Err(bad("heads must be an array"));
	};
	if items.len() > MAX_VECTOR_HEADS {
		return Err(bad("too many vector heads"));
	}
	let mut heads = Vec::with_capacity(items.len());
	for item in items {
		let fields = Fields::new(item)?;
		heads.push(WireVectorHead {
			origin_id: fields.b32(1)?,
			max_seq: fields.u64(2)?,
		});
	}
	Ok(heads)
}

pub(crate) fn decode_ops(value: &Value) -> Result<Vec<WireOpEntry>, WireDecodeError> {
	let Value::Array(items) = value else {
		return Err(bad("ops must be an array"));
	};
	if items.len() > MAX_SYNC_BATCH_OPS {
		return Err(bad("too many ops"));
	}
	let mut ops = Vec::with_capacity(items.len());
	for item in items {
		let fields = Fields::new(item)?;
		ops.push(WireOpEntry {
			origin_id: fields.b32(1)?,
			seq: fields.u64(2)?,
			hlc_ts_ms: fields.i64(3)?,
			hlc_counter: fields.u32(4)?,
			ciphertext: fields.bytes(5)?,
		});
	}
	Ok(ops)
}

pub(crate) fn check_heads(heads: &[WireVectorHead]) -> Result<(), &'static str> {
	if heads.len() > MAX_VECTOR_HEADS {
		return Err("too many vector heads");
	}
	let mut previous: Option<[u8; 32]> = None;
	for head in heads {
		if head.max_seq == 0 {
			return Err("vector head max_seq must be greater than 0");
		}
		if previous.is_some_and(|previous| previous >= head.origin_id) {
			return Err("vector heads must be strictly ascending by origin_id");
		}
		previous = Some(head.origin_id);
	}
	Ok(())
}

/// 对 CBOR map 的只读字段访问器：未知整数键被忽略，缺失 / 类型错误为 `BadMessage`。
pub(crate) struct Fields<'a>(&'a [(Value, Value)]);

impl<'a> Fields<'a> {
	pub(crate) fn new(value: &'a Value) -> Result<Self, WireDecodeError> {
		match value {
			Value::Map(entries) => Ok(Self(entries.as_slice())),
			_ => Err(bad("message body must be a CBOR map")),
		}
	}

	pub(crate) fn get(&self, key: u64) -> Option<&'a Value> {
		self.0.iter().find_map(|(candidate, value)| {
			(candidate
				.as_integer()
				.and_then(|integer| u64::try_from(integer).ok())
				== Some(key))
			.then_some(value)
		})
	}

	pub(crate) fn value(&self, key: u64) -> Result<&'a Value, WireDecodeError> {
		self.get(key)
			.ok_or_else(|| bad(format!("missing field {key}")))
	}

	pub(crate) fn int<T: TryFrom<ciborium::value::Integer>>(
		&self,
		key: u64,
	) -> Result<T, WireDecodeError> {
		let integer = self
			.value(key)?
			.as_integer()
			.ok_or_else(|| bad(format!("field {key} must be an integer")))?;
		T::try_from(integer).map_err(|_| bad(format!("field {key} is out of range")))
	}

	pub(crate) fn u8(&self, key: u64) -> Result<u8, WireDecodeError> {
		self.int(key)
	}

	pub(crate) fn u32(&self, key: u64) -> Result<u32, WireDecodeError> {
		self.int(key)
	}

	pub(crate) fn u64(&self, key: u64) -> Result<u64, WireDecodeError> {
		self.int(key)
	}

	pub(crate) fn i64(&self, key: u64) -> Result<i64, WireDecodeError> {
		self.int(key)
	}

	pub(crate) fn bool(&self, key: u64) -> Result<bool, WireDecodeError> {
		self.value(key)?
			.as_bool()
			.ok_or_else(|| bad(format!("field {key} must be a bool")))
	}

	pub(crate) fn text(&self, key: u64) -> Result<String, WireDecodeError> {
		self.value(key)?
			.as_text()
			.map(str::to_owned)
			.ok_or_else(|| bad(format!("field {key} must be text")))
	}

	pub(crate) fn bytes(&self, key: u64) -> Result<Vec<u8>, WireDecodeError> {
		self.value(key)?
			.as_bytes()
			.cloned()
			.ok_or_else(|| bad(format!("field {key} must be bytes")))
	}

	pub(crate) fn fixed<const N: usize>(&self, key: u64) -> Result<[u8; N], WireDecodeError> {
		let bytes = self.bytes(key)?;
		bytes
			.as_slice()
			.try_into()
			.map_err(|_| bad(format!("field {key} must be {N} bytes")))
	}

	pub(crate) fn b32(&self, key: u64) -> Result<[u8; 32], WireDecodeError> {
		self.fixed(key)
	}

	pub(crate) fn b16(&self, key: u64) -> Result<[u8; 16], WireDecodeError> {
		self.fixed(key)
	}

	pub(crate) fn opt<T>(
		&self,
		key: u64,
		read: fn(&Self, u64) -> Result<T, WireDecodeError>,
	) -> Result<Option<T>, WireDecodeError> {
		match self.get(key) {
			None => Ok(None),
			Some(_) => read(self, key).map(Some),
		}
	}
}
