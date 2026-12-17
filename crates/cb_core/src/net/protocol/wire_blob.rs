//! `cb/blob/1` 数据面请求 / 响应头的 CBOR 编解码与 16 KiB 组区间校验（主文档 §3.5.2）。

use ciborium::Value;

use crate::api::error::CoreError;
use crate::net::protocol::bao::total_groups;
use crate::net::protocol::error_code;
use crate::net::protocol::wire_cbor::{decode_strict_cbor, encode_canonical_cbor, vmap, Fields};
use crate::runtime::budget::{BAO_BLOCK_SIZE_LOG2, BLOB_MAX_CHUNK_RANGES};

const MAX_TRANSFER_ID_BYTES: usize = 128;

/// `cb/blob/1` 业务对象引用（§3.5.2）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferRef {
	ClipboardBlob {
		item_id: String,
		blob_hash: [u8; 32],
	},
	TaskFile {
		task_id: String,
		file_index: u32,
		blob_hash: [u8; 32],
	},
}

impl TransferRef {
	/// 引用内嵌的内容根哈希，必须与请求顶层 `blake3_hash` 相同。
	pub fn blob_hash(&self) -> &[u8; 32] {
		match self {
			Self::ClipboardBlob { blob_hash, .. } | Self::TaskFile { blob_hash, .. } => blob_hash,
		}
	}

	fn encode(&self) -> Value {
		match self {
			Self::ClipboardBlob { item_id, blob_hash } => vmap(vec![
				(1, Some(Value::from(0u8))),
				(2, Some(Value::from(item_id.as_str()))),
				(5, Some(Value::from(blob_hash.as_slice()))),
			]),
			Self::TaskFile {
				task_id,
				file_index,
				blob_hash,
			} => vmap(vec![
				(1, Some(Value::from(1u8))),
				(3, Some(Value::from(task_id.as_str()))),
				(4, Some(Value::from(*file_index))),
				(5, Some(Value::from(blob_hash.as_slice()))),
			]),
		}
	}

	fn decode(value: &Value) -> Result<Self, u32> {
		let fields = Fields::new(value).map_err(|_| error_code::TRANSFER_REF_INVALID)?;
		let kind = fields.u8(1).map_err(|_| error_code::TRANSFER_REF_INVALID)?;
		let blob_hash = fields
			.b32(5)
			.map_err(|_| error_code::TRANSFER_REF_INVALID)?;
		let target = match kind {
			0 => Self::ClipboardBlob {
				item_id: fields
					.text(2)
					.map_err(|_| error_code::TRANSFER_REF_INVALID)?,
				blob_hash,
			},
			1 => Self::TaskFile {
				task_id: fields
					.text(3)
					.map_err(|_| error_code::TRANSFER_REF_INVALID)?,
				file_index: fields
					.u32(4)
					.map_err(|_| error_code::TRANSFER_REF_INVALID)?,
				blob_hash,
			},
			_ => return Err(error_code::TRANSFER_REF_INVALID),
		};
		let id = match &target {
			Self::ClipboardBlob { item_id, .. } => item_id,
			Self::TaskFile { task_id, .. } => task_id,
		};
		if id.is_empty() || id.len() > MAX_TRANSFER_ID_BYTES {
			return Err(error_code::TRANSFER_REF_INVALID);
		}
		Ok(target)
	}
}

/// 16 KiB 验证组区间：`start_group` 起连续 `group_count` 组。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkRange {
	pub start_group: u64,
	pub group_count: u64,
}

fn encode_chunk_range(range: &ChunkRange) -> Value {
	vmap(vec![
		(1, Some(Value::from(range.start_group))),
		(2, Some(Value::from(range.group_count))),
	])
}

fn decode_chunk_ranges(value: &Value) -> Result<Vec<ChunkRange>, u32> {
	let Value::Array(items) = value else {
		return Err(error_code::BLOB_RANGE_INVALID);
	};
	if items.len() > BLOB_MAX_CHUNK_RANGES {
		return Err(error_code::BLOB_RANGE_INVALID);
	}
	let mut ranges = Vec::with_capacity(items.len());
	for item in items {
		let fields = Fields::new(item).map_err(|_| error_code::BLOB_RANGE_INVALID)?;
		ranges.push(ChunkRange {
			start_group: fields.u64(1).map_err(|_| error_code::BLOB_RANGE_INVALID)?,
			group_count: fields.u64(2).map_err(|_| error_code::BLOB_RANGE_INVALID)?,
		});
	}
	validate_chunk_ranges(&ranges, u64::MAX, true)?;
	Ok(ranges)
}

/// 校验 16 KiB 组区间集合（升序、互不重叠、不越界、数量合法）并返回对象总组数。
pub fn validate_chunk_ranges(
	ranges: &[ChunkRange],
	size_bytes: u64,
	multi_range_allowed: bool,
) -> Result<u64, u32> {
	if size_bytes == 0 || ranges.is_empty() || ranges.len() > BLOB_MAX_CHUNK_RANGES {
		return Err(error_code::BLOB_RANGE_INVALID);
	}
	if !multi_range_allowed && ranges.len() != 1 {
		return Err(error_code::BLOB_RANGE_INVALID);
	}
	let total = total_groups(size_bytes);
	let mut next_group = 0u64;
	for range in ranges {
		let Some(end) = range.start_group.checked_add(range.group_count) else {
			return Err(error_code::BLOB_RANGE_INVALID);
		};
		if range.group_count == 0 || range.start_group < next_group || end > total {
			return Err(error_code::BLOB_RANGE_INVALID);
		}
		next_group = end;
	}
	if !multi_range_allowed && (ranges[0].start_group != 0 || ranges[0].group_count != total) {
		return Err(error_code::BLOB_RANGE_INVALID);
	}
	Ok(total)
}

/// `cb/blob/1` 拉取请求（每个请求流一次；`encode` / `decode` 只处理 CBOR 负载，不含帧前缀）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobRequest {
	pub transfer_id: String,
	pub target: TransferRef,
	pub blake3_hash: [u8; 32],
	pub block_size: u8,
	pub chunk_ranges: Vec<ChunkRange>,
	pub session_proof: [u8; 32],
}

impl BlobRequest {
	/// 编码并校验固定字段与区间结构（越界检查由 `validate_chunk_ranges` 在知道对象大小时完成）。
	pub fn encode(&self) -> Result<Vec<u8>, CoreError> {
		let invalid = |reason: &str| CoreError::InvalidArgument {
			reason: reason.to_owned(),
		};
		if self.block_size != BAO_BLOCK_SIZE_LOG2 {
			return Err(invalid("block_size must be 4 (16 KiB groups)"));
		}
		if self.target.blob_hash() != &self.blake3_hash {
			return Err(invalid("target blob hash must equal blake3_hash"));
		}
		if !valid_transfer_id(&self.transfer_id) {
			return Err(invalid("transfer_id is invalid"));
		}
		if validate_chunk_ranges(&self.chunk_ranges, u64::MAX, true).is_err() {
			return Err(invalid("chunk_ranges are structurally invalid"));
		}
		encode_canonical_cbor(&vmap(vec![
			(1, Some(Value::from(self.transfer_id.as_str()))),
			(2, Some(self.target.encode())),
			(3, Some(Value::from(self.blake3_hash.as_slice()))),
			(4, Some(Value::from(self.block_size))),
			(
				5,
				Some(Value::Array(
					self.chunk_ranges.iter().map(encode_chunk_range).collect(),
				)),
			),
			(6, Some(Value::from(self.session_proof.as_slice()))),
		]))
	}

	/// 解码请求 CBOR 负载；错误为 §3.4.7 的 Error 码。
	pub fn decode(bytes: &[u8]) -> Result<Self, u32> {
		let value = decode_strict_cbor(bytes).map_err(|_| error_code::BAD_MESSAGE)?;
		let fields = Fields::new(&value).map_err(|_| error_code::BAD_MESSAGE)?;
		let transfer_id = fields.text(1).map_err(|_| error_code::BAD_MESSAGE)?;
		if !valid_transfer_id(&transfer_id) {
			return Err(error_code::BAD_MESSAGE);
		}
		let target = TransferRef::decode(fields.value(2).map_err(|_| error_code::BAD_MESSAGE)?)?;
		let blake3_hash = fields.b32(3).map_err(|_| error_code::BAD_MESSAGE)?;
		if target.blob_hash() != &blake3_hash {
			return Err(error_code::TRANSFER_REF_INVALID);
		}
		let block_size = fields.u8(4).map_err(|_| error_code::BAD_MESSAGE)?;
		if block_size != BAO_BLOCK_SIZE_LOG2 {
			return Err(error_code::BLOB_UNSUPPORTED_BLOCK_SIZE);
		}
		let chunk_ranges =
			decode_chunk_ranges(fields.value(5).map_err(|_| error_code::BAD_MESSAGE)?)?;
		let session_proof = fields.b32(6).map_err(|_| error_code::BAD_MESSAGE)?;
		Ok(Self {
			transfer_id,
			target,
			blake3_hash,
			block_size,
			chunk_ranges,
			session_proof,
		})
	}
}

/// `cb/blob/1` 拉取响应头（`status=0` 的成功头后紧跟原始 bao-tree 切片流）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobResponse {
	pub status: u8,
	pub code: Option<u32>,
	pub size_bytes: Option<u64>,
	pub block_size: Option<u8>,
	pub total_groups: Option<u64>,
	pub session_proof: [u8; 32],
}

impl BlobResponse {
	pub fn encode(&self) -> Result<Vec<u8>, CoreError> {
		let invalid = |reason: &str| CoreError::InvalidArgument {
			reason: reason.to_owned(),
		};
		match self.status {
			0 => {
				if self.size_bytes.is_none()
					|| self.block_size.is_none()
					|| self.total_groups.is_none()
				{
					return Err(invalid(
						"successful response requires size_bytes, block_size and total_groups",
					));
				}
				if self.block_size != Some(BAO_BLOCK_SIZE_LOG2) {
					return Err(invalid("block_size must be 4 (16 KiB groups)"));
				}
			}
			1 => {
				if self.code.is_none() {
					return Err(invalid("failed response requires code"));
				}
			}
			_ => return Err(invalid("blob response status must be 0 or 1")),
		}
		encode_canonical_cbor(&vmap(vec![
			(1, Some(Value::from(self.status))),
			(2, self.code.map(Value::from)),
			(3, self.size_bytes.map(Value::from)),
			(4, self.block_size.map(Value::from)),
			(5, self.total_groups.map(Value::from)),
			(6, Some(Value::from(self.session_proof.as_slice()))),
		]))
	}

	pub fn decode(bytes: &[u8]) -> Result<Self, u32> {
		let value = decode_strict_cbor(bytes).map_err(|_| error_code::BAD_MESSAGE)?;
		let fields = Fields::new(&value).map_err(|_| error_code::BAD_MESSAGE)?;
		let status = fields.u8(1).map_err(|_| error_code::BAD_MESSAGE)?;
		let session_proof = fields.b32(6).map_err(|_| error_code::BAD_MESSAGE)?;
		let code = fields
			.opt(2, Fields::u32)
			.map_err(|_| error_code::BAD_MESSAGE)?;
		let size_bytes = fields
			.opt(3, Fields::u64)
			.map_err(|_| error_code::BAD_MESSAGE)?;
		let block_size = fields
			.opt(4, Fields::u8)
			.map_err(|_| error_code::BAD_MESSAGE)?;
		let total_groups = fields
			.opt(5, Fields::u64)
			.map_err(|_| error_code::BAD_MESSAGE)?;
		match status {
			0 => {
				let (Some(size_bytes), Some(block_size), Some(total_groups)) =
					(size_bytes, block_size, total_groups)
				else {
					return Err(error_code::BAD_MESSAGE);
				};
				if block_size != BAO_BLOCK_SIZE_LOG2 {
					return Err(error_code::BLOB_UNSUPPORTED_BLOCK_SIZE);
				}
				if size_bytes == 0 || total_groups != super::bao::total_groups(size_bytes) {
					return Err(error_code::BAD_MESSAGE);
				}
				Ok(Self {
					status,
					code,
					size_bytes: Some(size_bytes),
					block_size: Some(block_size),
					total_groups: Some(total_groups),
					session_proof,
				})
			}
			1 => {
				if code.is_none() {
					return Err(error_code::BAD_MESSAGE);
				}
				Ok(Self {
					status,
					code,
					size_bytes,
					block_size,
					total_groups,
					session_proof,
				})
			}
			_ => Err(error_code::BAD_MESSAGE),
		}
	}
}

fn valid_transfer_id(transfer_id: &str) -> bool {
	!transfer_id.is_empty()
		&& transfer_id.len() <= MAX_TRANSFER_ID_BYTES
		&& !transfer_id.chars().any(char::is_control)
}
