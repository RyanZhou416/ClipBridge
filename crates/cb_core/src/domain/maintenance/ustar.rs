//! Minimal pure-Rust POSIX `ustar` TAR encoder and strict decoder (regular files only).

use std::collections::HashSet;

use crate::api::error::CoreError;
use crate::util::path::validate_rel_name;

const TAR_BLOCK_SIZE: usize = 512;
const TAR_EOF_BLOCKS: usize = 2;
const NAME_FIELD_LEN: usize = 100;
const PREFIX_FIELD_LEN: usize = 155;
const MAX_USTAR_PATH_LEN: usize = NAME_FIELD_LEN + 1 + PREFIX_FIELD_LEN;
const MAX_OCTAL_FILE_SIZE: u64 = (1u64 << 33) - 1;
const USTAR_MAGIC: &[u8; 6] = b"ustar\0";
const USTAR_VERSION: &[u8; 2] = b"00";

/// One regular file entry inside a `ustar` archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TarEntry {
	pub path: String,
	pub data: Vec<u8>,
}

/// Encode regular file entries into a canonical POSIX `ustar` archive terminated
/// by two 512-byte zero blocks.
pub fn write_ustar(entries: &[TarEntry]) -> Result<Vec<u8>, CoreError> {
	let mut seen = HashSet::with_capacity(entries.len());
	let mut total_size = TAR_BLOCK_SIZE * TAR_EOF_BLOCKS;
	for entry in entries {
		validate_write_path(&entry.path, &mut seen)?;
		let data_len = entry.data.len();
		if (data_len as u64) > MAX_OCTAL_FILE_SIZE {
			return Err(CoreError::InvalidArgument {
				reason: "tar entry exceeds ustar octal size limit".to_owned(),
			});
		}
		let padded = round_up_block(data_len).ok_or_else(|| CoreError::InvalidArgument {
			reason: "tar archive size overflow".to_owned(),
		})?;
		total_size = total_size
			.checked_add(TAR_BLOCK_SIZE)
			.and_then(|size| size.checked_add(padded))
			.ok_or_else(|| CoreError::InvalidArgument {
				reason: "tar archive size overflow".to_owned(),
			})?;
	}

	let mut archive = Vec::with_capacity(total_size);
	for entry in entries {
		let header = encode_header(&entry.path, entry.data.len() as u64)?;
		archive.extend_from_slice(&header);
		archive.extend_from_slice(&entry.data);
		let rem = entry.data.len() % TAR_BLOCK_SIZE;
		if rem != 0 {
			archive.resize(archive.len() + (TAR_BLOCK_SIZE - rem), 0);
		}
	}
	archive.resize(archive.len() + TAR_BLOCK_SIZE * TAR_EOF_BLOCKS, 0);
	Ok(archive)
}

/// Strictly decode a POSIX `ustar` archive, accepting only safe relative regular
/// files with valid checksums, zero padding, unique paths, and a valid EOF marker.
pub fn read_ustar_strict(bytes: &[u8]) -> Result<Vec<TarEntry>, CoreError> {
	if bytes.len() < TAR_BLOCK_SIZE * TAR_EOF_BLOCKS || !bytes.len().is_multiple_of(TAR_BLOCK_SIZE)
	{
		return Err(bundle_invalid(
			"tar archive size is not a valid 512-byte multiple",
		));
	}

	let mut entries = Vec::new();
	let mut seen = HashSet::new();
	let mut offset = 0usize;
	let mut saw_eof = false;

	while offset < bytes.len() {
		let header = &bytes[offset..offset + TAR_BLOCK_SIZE];
		if is_all_zero(header) {
			let remaining = &bytes[offset..];
			if remaining.len() < TAR_BLOCK_SIZE * TAR_EOF_BLOCKS || !is_all_zero(remaining) {
				return Err(bundle_invalid("tar archive has invalid EOF zero blocks"));
			}
			saw_eof = true;
			break;
		}

		verify_header_magic_and_checksum(header)?;
		let typeflag = header[156];
		if typeflag != b'0' && typeflag != b'\0' {
			return Err(bundle_invalid(
				"tar archive contains non-regular file entry",
			));
		}
		if !is_all_zero(&header[157..257]) {
			return Err(bundle_invalid("tar archive entry must not set linkname"));
		}

		let path = decode_and_validate_path(header, &mut seen)?;
		let size_u64 = parse_octal_field(&header[124..136])
			.ok_or_else(|| bundle_invalid("tar entry has invalid octal size"))?;
		let size = usize::try_from(size_u64)
			.map_err(|_| bundle_invalid("tar entry size overflows platform usize"))?;
		let padded =
			round_up_block(size).ok_or_else(|| bundle_invalid("tar entry padded size overflow"))?;

		let data_start = offset + TAR_BLOCK_SIZE;
		let data_end = data_start
			.checked_add(size)
			.ok_or_else(|| bundle_invalid("tar entry data range overflow"))?;
		let block_end = data_start
			.checked_add(padded)
			.ok_or_else(|| bundle_invalid("tar entry block range overflow"))?;
		if block_end > bytes.len() {
			return Err(bundle_invalid("tar entry data is truncated"));
		}
		if !is_all_zero(&bytes[data_end..block_end]) {
			return Err(bundle_invalid("tar entry padding contains non-zero bytes"));
		}

		entries.push(TarEntry {
			path,
			data: bytes[data_start..data_end].to_vec(),
		});
		offset = block_end;
	}

	if !saw_eof {
		return Err(bundle_invalid("tar archive is missing EOF zero blocks"));
	}
	Ok(entries)
}

fn validate_write_path(path: &str, seen: &mut HashSet<String>) -> Result<(), CoreError> {
	if path.len() > MAX_USTAR_PATH_LEN || path.contains('\\') {
		return Err(CoreError::InvalidArgument {
			reason: "tar entry path is invalid or exceeds ustar limit".to_owned(),
		});
	}
	validate_rel_name(path).map_err(|reason| CoreError::InvalidArgument { reason })?;
	if !seen.insert(path.to_owned()) {
		return Err(CoreError::InvalidArgument {
			reason: format!("duplicate tar entry path: {path}"),
		});
	}
	Ok(())
}

fn split_ustar_path(path: &str) -> Result<(&str, &str), CoreError> {
	if path.len() <= NAME_FIELD_LEN {
		return Ok(("", path));
	}
	let search_limit = (PREFIX_FIELD_LEN + 1).min(path.len());
	for (idx, byte) in path.as_bytes()[..search_limit].iter().enumerate().rev() {
		if *byte == b'/' && idx > 0 {
			let prefix = &path[..idx];
			let name = &path[idx + 1..];
			if !name.is_empty() && name.len() <= NAME_FIELD_LEN && prefix.len() <= PREFIX_FIELD_LEN
			{
				return Ok((prefix, name));
			}
		}
	}
	Err(CoreError::InvalidArgument {
		reason: "tar entry path cannot be split into ustar prefix and name".to_owned(),
	})
}

fn encode_header(path: &str, size: u64) -> Result<[u8; TAR_BLOCK_SIZE], CoreError> {
	let (prefix, name) = split_ustar_path(path)?;
	let mut header = [0u8; TAR_BLOCK_SIZE];
	header[0..name.len()].copy_from_slice(name.as_bytes());
	header[100..108].copy_from_slice(b"0000644\0");
	header[108..116].copy_from_slice(b"0000000\0");
	header[116..124].copy_from_slice(b"0000000\0");
	write_octal_11(&mut header[124..136], size);
	header[136..148].copy_from_slice(b"00000000000\0");
	header[148..156].fill(b' ');
	header[156] = b'0';
	header[257..263].copy_from_slice(USTAR_MAGIC);
	header[263..265].copy_from_slice(USTAR_VERSION);
	header[329..337].copy_from_slice(b"0000000\0");
	header[337..345].copy_from_slice(b"0000000\0");
	if !prefix.is_empty() {
		header[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
	}

	let checksum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
	write_octal_checksum(&mut header[148..156], checksum);
	Ok(header)
}

fn verify_header_magic_and_checksum(header: &[u8]) -> Result<(), CoreError> {
	if &header[257..263] != USTAR_MAGIC || &header[263..265] != USTAR_VERSION {
		return Err(bundle_invalid("tar entry is not valid POSIX ustar"));
	}
	let stored = parse_octal_field(&header[148..156])
		.ok_or_else(|| bundle_invalid("tar entry has invalid octal checksum"))?;
	let mut computed: u64 = 0;
	for (index, &byte) in header.iter().enumerate() {
		if (148..156).contains(&index) {
			computed += u64::from(b' ');
		} else {
			computed += u64::from(byte);
		}
	}
	if stored != computed {
		return Err(bundle_invalid("tar entry checksum mismatch"));
	}
	Ok(())
}

fn decode_and_validate_path(
	header: &[u8],
	seen: &mut HashSet<String>,
) -> Result<String, CoreError> {
	let name = read_nul_terminated_utf8(&header[0..NAME_FIELD_LEN])
		.ok_or_else(|| bundle_invalid("tar entry name is not valid UTF-8"))?;
	let prefix = read_nul_terminated_utf8(&header[345..345 + PREFIX_FIELD_LEN])
		.ok_or_else(|| bundle_invalid("tar entry prefix is not valid UTF-8"))?;
	let full_path = if prefix.is_empty() {
		name.to_owned()
	} else {
		format!("{prefix}/{name}")
	};
	if full_path.contains('\\') || full_path.starts_with('/') {
		return Err(bundle_invalid("tar entry path uses disallowed separators"));
	}
	validate_rel_name(&full_path)
		.map_err(|_| bundle_invalid("tar entry path failed safety validation"))?;
	if !seen.insert(full_path.clone()) {
		return Err(bundle_invalid("tar archive contains duplicate entry path"));
	}
	Ok(full_path)
}

fn read_nul_terminated_utf8(field: &[u8]) -> Option<&str> {
	let end = field
		.iter()
		.position(|&byte| byte == 0)
		.unwrap_or(field.len());
	std::str::from_utf8(&field[..end]).ok()
}

fn write_octal_11(dest: &mut [u8], mut value: u64) {
	for slot in dest[..11].iter_mut().rev() {
		*slot = b'0' + (value & 7) as u8;
		value >>= 3;
	}
	dest[11] = 0;
}

fn write_octal_checksum(dest: &mut [u8], mut value: u32) {
	for slot in dest[..6].iter_mut().rev() {
		*slot = b'0' + (value & 7) as u8;
		value >>= 3;
	}
	dest[6] = 0;
	dest[7] = b' ';
}

fn parse_octal_field(field: &[u8]) -> Option<u64> {
	let trimmed_end = field
		.iter()
		.rposition(|&byte| byte != 0 && byte != b' ')
		.map(|pos| pos + 1)?;
	let trimmed_start = field[..trimmed_end].iter().position(|&byte| byte != b' ')?;
	let digits = &field[trimmed_start..trimmed_end];
	if digits.is_empty() {
		return None;
	}
	let mut acc: u64 = 0;
	for &byte in digits {
		if !(b'0'..=b'7').contains(&byte) {
			return None;
		}
		acc = acc.checked_mul(8)?.checked_add(u64::from(byte - b'0'))?;
	}
	Some(acc)
}

fn round_up_block(len: usize) -> Option<usize> {
	let rem = len % TAR_BLOCK_SIZE;
	if rem == 0 {
		Some(len)
	} else {
		len.checked_add(TAR_BLOCK_SIZE - rem)
	}
}

fn is_all_zero(slice: &[u8]) -> bool {
	slice.iter().all(|&byte| byte == 0)
}

fn bundle_invalid(reason: &str) -> CoreError {
	CoreError::IdentityBundleInvalid {
		reason: reason.to_owned(),
	}
}
