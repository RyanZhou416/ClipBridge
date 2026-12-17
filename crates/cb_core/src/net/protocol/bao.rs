//! `cb/blob/1` 的 16 KiB 验证组与 `bao-tree 0.16` 原始切片流（主文档 §3.5.3）。
//!
//! 发送端用 post-order outboard + `encode_ranges_validated` 输出标准切片编码流；
//! 接收端用相同 `ChunkRanges`、`size_bytes` 与根哈希逐组验证后写入临时文件。

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use bao_tree::io::outboard::{EmptyOutboard, PostOrderOutboard};
use bao_tree::io::sync::{decode_ranges, encode_ranges_validated, outboard_post_order};
use bao_tree::{BaoTree, BlockSize, ChunkNum, ChunkRanges};

use crate::net::protocol::error_code;
use crate::net::protocol::wire::{validate_chunk_ranges, ChunkRange};
use crate::util::hash::{to_bao_hash, BaoHash, Blake3Hash};

/// `bao-tree 0.16` 验证组：`BlockSize(4)` = 16 KiB（16 个 1 KiB BLAKE3 叶块）。
pub const BAO_BLOCK_SIZE: BlockSize = BlockSize::from_chunk_log(4);
/// 每个验证组的逻辑字节数。
pub const BAO_GROUP_BYTES: u64 = 16 * 1024;
const CHUNKS_PER_GROUP: u64 = 16;

/// 非空对象的总组数：`ceil(size_bytes / 16 KiB)`；0 字节对象为 0。
pub fn total_groups(size_bytes: u64) -> u64 {
	size_bytes.div_ceil(BAO_GROUP_BYTES)
}

/// 把 16 KiB 组区间换算并合并为 1 KiB chunk 的 `ChunkRanges`。
pub fn to_bao_chunk_ranges(ranges: &[ChunkRange], size_bytes: u64) -> Result<ChunkRanges, u32> {
	validate_chunk_ranges(ranges, size_bytes, true)?;
	let mut chunk_ranges = ChunkRanges::default();
	for range in ranges {
		let start = ChunkNum(range.start_group * CHUNKS_PER_GROUP);
		let end = ChunkNum((range.start_group + range.group_count) * CHUNKS_PER_GROUP);
		chunk_ranges |= ChunkRanges::from(start..end);
	}
	Ok(chunk_ranges)
}

/// 验证源文件长度 / 根哈希未变化后，输出请求区间的标准 bao-tree 原始切片流。
pub fn encode_file_ranges_to_vec(
	file_path: &Path,
	expected_hash: Blake3Hash,
	size_bytes: u64,
	ranges: &[ChunkRange],
) -> Result<Vec<u8>, u32> {
	let chunk_ranges = to_bao_chunk_ranges(ranges, size_bytes)?;
	let tree = BaoTree::new(size_bytes, BAO_BLOCK_SIZE);
	let expected_root = to_bao_hash(*expected_hash.as_bytes());
	if fs::metadata(file_path)
		.map_err(|_| error_code::BLOB_NOT_FOUND)?
		.len() != size_bytes
	{
		return Err(error_code::BLOB_SOURCE_CHANGED);
	}
	let file = File::open(file_path).map_err(|_| error_code::BLOB_NOT_FOUND)?;
	let mut outboard_bytes = Vec::new();
	let root = outboard_post_order(&file, tree, &mut outboard_bytes)
		.map_err(|_| error_code::BLOB_SOURCE_CHANGED)?;
	if root != expected_root {
		return Err(error_code::BLOB_SOURCE_CHANGED);
	}
	let outboard = PostOrderOutboard {
		root,
		tree,
		data: outboard_bytes,
	};
	let mut encoded = Vec::new();
	encode_ranges_validated(&file, &outboard, &chunk_ranges, &mut encoded)
		.map_err(|_| error_code::BLOB_SOURCE_CHANGED)?;
	if fs::metadata(file_path).ok().map(|metadata| metadata.len()) != Some(size_bytes) {
		return Err(error_code::BLOB_SOURCE_CHANGED);
	}
	Ok(encoded)
}

/// 对完整 `[0..total_groups]` 逐 16 KiB 组验证并写入 `dest_path`（临时文件 + `sync_all` + 原子替换）。
/// 任何篡改、提前 EOF 或尾随字节都删除临时文件并返回 `BLOB_VERIFY_FAILED`。
pub fn decode_and_verify_full_blob<R: Read>(
	reader: &mut R,
	expected_hash: Blake3Hash,
	size_bytes: u64,
	dest_path: &Path,
) -> Result<(), u32> {
	let groups = total_groups(size_bytes);
	let ranges = [ChunkRange {
		start_group: 0,
		group_count: groups,
	}];
	let chunk_ranges = to_bao_chunk_ranges(&ranges, size_bytes)?;
	let tree = BaoTree::new(size_bytes, BAO_BLOCK_SIZE);
	let root = to_bao_hash(*expected_hash.as_bytes());
	let temp_path = part_path(dest_path);
	match decode_to_temp(reader, &chunk_ranges, tree, root, size_bytes, &temp_path) {
		Ok(()) => {
			if fs::rename(&temp_path, dest_path).is_err() {
				let _ = fs::remove_file(&temp_path);
				return Err(error_code::BLOB_VERIFY_FAILED);
			}
			Ok(())
		}
		Err(code) => {
			let _ = fs::remove_file(&temp_path);
			Err(code)
		}
	}
}

fn decode_to_temp<R: Read>(
	reader: &mut R,
	chunk_ranges: &ChunkRanges,
	tree: BaoTree,
	root: BaoHash,
	size_bytes: u64,
	temp_path: &Path,
) -> Result<(), u32> {
	let mut file = File::create(temp_path).map_err(|_| error_code::BLOB_VERIFY_FAILED)?;
	let outboard = EmptyOutboard { tree, root };
	decode_ranges(&mut *reader, chunk_ranges, &mut file, outboard)
		.map_err(|_| error_code::BLOB_VERIFY_FAILED)?;
	let mut probe = [0u8; 1];
	if reader.read(&mut probe).unwrap_or(1) != 0 {
		return Err(error_code::BLOB_VERIFY_FAILED);
	}
	if file.metadata().ok().map(|metadata| metadata.len()) != Some(size_bytes) {
		return Err(error_code::BLOB_VERIFY_FAILED);
	}
	file.sync_all()
		.map_err(|_| error_code::BLOB_VERIFY_FAILED)?;
	Ok(())
}

fn part_path(dest_path: &Path) -> PathBuf {
	let mut name = dest_path.as_os_str().to_os_string();
	name.push(".part");
	PathBuf::from(name)
}
