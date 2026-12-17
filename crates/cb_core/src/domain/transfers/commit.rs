//! 发送端本地源文件预处理、流式 BLAKE3 哈希与接收端原子落点提交（ADR-011 §10.6）。

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use super::PreparedOutgoingFile;
use crate::api::error::CoreError;
use crate::api::transfers::types::TransferSource;
use crate::policy::types::{NameConflictPolicy, TransferPolicy};
use crate::runtime::budget::TRANSFER_MAX_FILES_HARD;
use crate::store::{mtime_ms, TempFileGuard};
use crate::util::hash::{Blake3Hash, Blake3Hasher};
use crate::util::id::new_uuid_v7;
use crate::util::path::{validate_abs_file, validate_rel_name};

const MAX_REL_NAME_BYTES: usize = 255;
const HASH_BUFFER_BYTES: usize = 64 * 1024;
const MAX_CONFLICT_SUFFIX: u32 = 10_000;

/// 校验发送端本地源文件列表与策略限额，仅读取元数据与 `(size, mtime)`，不拷贝文件。
pub fn prepare_outgoing_sources(
	sources: &[TransferSource],
	policy: &TransferPolicy,
) -> Result<Vec<PreparedOutgoingFile>, CoreError> {
	if sources.is_empty() {
		return Err(invalid_arg(
			"transfer task requires at least one source file",
		));
	}
	let max_files = (policy.max_task_files as usize).min(TRANSFER_MAX_FILES_HARD);
	if sources.len() > max_files {
		return Err(CoreError::PolicyDenied {
			reason: format!("source count {} exceeds limit {max_files}", sources.len()),
		});
	}
	let mut prepared = Vec::with_capacity(sources.len());
	let mut total_bytes = 0u64;
	for (index, source) in sources.iter().enumerate() {
		let abs_path = validate_abs_file(&source.path)
			.map_err(|reason| invalid_arg(format!("invalid source path at {index}: {reason}")))?;
		let metadata = match fs::symlink_metadata(&abs_path) {
			Ok(meta) => meta,
			Err(err) if err.kind() == ErrorKind::NotFound => {
				return Err(CoreError::NotFound {
					reason: format!("outgoing source not found: {}", abs_path.display()),
				});
			}
			Err(err) => return Err(io_err("inspect outgoing source", &abs_path, err)),
		};
		if metadata.file_type().is_symlink() || !metadata.is_file() {
			return Err(invalid_arg(format!(
				"source at {index} must be a regular file"
			)));
		}
		let rel_name = match source.rel_name.as_deref() {
			Some(name) => name.to_owned(),
			None => abs_path
				.file_name()
				.and_then(|n| n.to_str())
				.map(str::to_owned)
				.ok_or_else(|| invalid_arg("source file name is not valid UTF-8"))?,
		};
		validate_single_rel_name(&rel_name)?;
		let size_bytes = metadata.len();
		if size_bytes > policy.max_task_file_bytes {
			return Err(CoreError::TooLarge {
				limit_bytes: policy.max_task_file_bytes,
				actual_bytes: size_bytes,
			});
		}
		total_bytes = total_bytes.saturating_add(size_bytes);
		if total_bytes > policy.max_task_bytes {
			return Err(CoreError::TooLarge {
				limit_bytes: policy.max_task_bytes,
				actual_bytes: total_bytes,
			});
		}
		prepared.push(PreparedOutgoingFile {
			file_index: index as u32,
			rel_name,
			size_bytes,
			local_path: abs_path.to_string_lossy().into_owned(),
			source_mtime_ms: mtime_ms(&metadata).unwrap_or(0),
		});
	}
	Ok(prepared)
}

/// 流式读取本地文件并经 `util::hash::Blake3Hasher` 计算 BLAKE3 根哈希与字节数。
pub fn hash_file_streaming(path: &Path) -> Result<(Blake3Hash, u64), CoreError> {
	let mut file = File::open(path).map_err(|e| io_err("open file for hashing", path, e))?;
	let mut hasher = Blake3Hasher::new();
	let mut buffer = [0u8; HASH_BUFFER_BYTES];
	let mut total_bytes = 0u64;
	loop {
		let read = file
			.read(&mut buffer)
			.map_err(|e| io_err("read file for hashing", path, e))?;
		if read == 0 {
			break;
		}
		hasher.update(&buffer[..read]);
		total_bytes = total_bytes.saturating_add(read as u64);
	}
	Ok((hasher.finalize(), total_bytes))
}

/// 校验落点严格位于 `destination_root` 内（拒绝符号链接根/父目录）并按冲突策略解析目标路径。
///
/// - `NameConflictPolicy::AutoSuffix`：冲突时自动生成 `stem (1).ext`、`stem (2).ext`…；
/// - `NameConflictPolicy::Reject`：目标已存在时返回 `Ok(None)`。
pub fn resolve_commit_destination(
	destination_root: &Path,
	rel_name: &str,
	policy: NameConflictPolicy,
) -> Result<Option<PathBuf>, CoreError> {
	let canonical_root = ensure_safe_root(destination_root)?;
	let target = safe_join_no_symlink(&canonical_root, rel_name)?;
	match fs::symlink_metadata(&target) {
		Err(err) if err.kind() == ErrorKind::NotFound => Ok(Some(target)),
		Err(err) => Err(io_err("inspect destination", &target, err)),
		Ok(_) => match policy {
			NameConflictPolicy::Reject => Ok(None),
			NameConflictPolicy::AutoSuffix => {
				find_suffixed_path(&canonical_root, &target, rel_name).map(Some)
			}
		},
	}
}

/// 原子提交暂存文件到目标目录：优先同卷 `fs::rename`，跨卷回退 `.cbtmp-<uuid>` 拷贝 + `sync_all` + `rename` + 删暂存。
pub fn commit_staged_file(
	staged_path: &Path,
	destination_root: &Path,
	rel_name: &str,
	policy: NameConflictPolicy,
) -> Result<PathBuf, CoreError> {
	let staged_meta = fs::symlink_metadata(staged_path)
		.map_err(|e| io_err("inspect staged file", staged_path, e))?;
	if staged_meta.file_type().is_symlink() || !staged_meta.is_file() {
		return Err(invalid_arg(format!(
			"staged path must be a regular file: {}",
			staged_path.display()
		)));
	}
	let Some(dest) = resolve_commit_destination(destination_root, rel_name, policy)? else {
		return Err(CoreError::TaskConflict {
			task_id: String::new(),
			reason: format!("destination file already exists: {rel_name}"),
		});
	};
	let canonical_root = ensure_safe_root(destination_root)?;
	let parent = dest
		.parent()
		.ok_or_else(|| invalid_arg("destination path has no parent directory"))?;
	if !parent.exists() {
		fs::create_dir_all(parent).map_err(|e| io_err("create destination subdir", parent, e))?;
	}
	verify_dir_within_root(&canonical_root, parent)?;
	if fs::rename(staged_path, &dest).is_ok() {
		return Ok(dest);
	}
	if fs::symlink_metadata(&dest).is_ok() {
		return Err(CoreError::TaskConflict {
			task_id: String::new(),
			reason: format!("destination appeared concurrently: {}", dest.display()),
		});
	}
	let tmp_path = parent.join(format!(".cbtmp-{}", new_uuid_v7()));
	let mut guard = TempFileGuard::new(tmp_path.clone());
	copy_and_sync(staged_path, &tmp_path)?;
	fs::rename(&tmp_path, &dest).map_err(|e| io_err("atomic rename temp file", &dest, e))?;
	guard.disarm();
	let _ = fs::remove_file(staged_path);
	Ok(dest)
}

fn validate_single_rel_name(rel_name: &str) -> Result<(), CoreError> {
	if rel_name.len() > MAX_REL_NAME_BYTES {
		return Err(invalid_arg("rel_name exceeds 255 UTF-8 bytes"));
	}
	if rel_name.contains('/') || rel_name.contains('\\') {
		return Err(invalid_arg(
			"rel_name must not contain directory separators",
		));
	}
	validate_rel_name(rel_name)
		.map(|_| ())
		.map_err(|reason| invalid_arg(format!("invalid rel_name {rel_name:?}: {reason}")))
}

fn ensure_safe_root(root: &Path) -> Result<PathBuf, CoreError> {
	if root.as_os_str().is_empty() || !root.is_absolute() {
		return Err(invalid_arg("destination_root must be an absolute path"));
	}
	if root.components().any(|c| matches!(c, Component::ParentDir)) {
		return Err(invalid_arg("destination_root must not contain '..'"));
	}
	match fs::symlink_metadata(root) {
		Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {}
		Ok(_) => return Err(invalid_arg("destination_root must be a regular directory")),
		Err(err) if err.kind() == ErrorKind::NotFound => {
			fs::create_dir_all(root).map_err(|e| io_err("create destination_root", root, e))?;
			let meta = fs::symlink_metadata(root)
				.map_err(|e| io_err("inspect destination_root", root, e))?;
			if meta.file_type().is_symlink() || !meta.is_dir() {
				return Err(invalid_arg("destination_root must be a regular directory"));
			}
		}
		Err(err) => return Err(io_err("inspect destination_root", root, err)),
	}
	fs::canonicalize(root).map_err(|e| io_err("canonicalize destination_root", root, e))
}

fn safe_join_no_symlink(canonical_root: &Path, rel_name: &str) -> Result<PathBuf, CoreError> {
	if rel_name.len() > MAX_REL_NAME_BYTES {
		return Err(invalid_arg("rel_name exceeds 255 UTF-8 bytes"));
	}
	let rel_path = validate_rel_name(rel_name)
		.map_err(|reason| invalid_arg(format!("invalid rel_name {rel_name:?}: {reason}")))?;
	let components: Vec<_> = rel_path.components().collect();
	let mut cursor = canonical_root.to_path_buf();
	for (index, component) in components.iter().enumerate() {
		let Component::Normal(segment) = component else {
			return Err(invalid_arg("rel_name must contain only normal segments"));
		};
		cursor.push(segment);
		let is_last = index + 1 == components.len();
		match fs::symlink_metadata(&cursor) {
			Ok(meta) if meta.file_type().is_symlink() => {
				return Err(invalid_arg(format!(
					"destination component is a symlink: {}",
					cursor.display()
				)));
			}
			Ok(meta) if !is_last => {
				if !meta.is_dir() {
					return Err(invalid_arg("destination parent is not a directory"));
				}
				verify_dir_within_root(canonical_root, &cursor)?;
			}
			Ok(_) => {}
			Err(err) if err.kind() == ErrorKind::NotFound => {}
			Err(err) => return Err(io_err("inspect destination component", &cursor, err)),
		}
	}
	Ok(cursor)
}

fn verify_dir_within_root(canonical_root: &Path, dir: &Path) -> Result<(), CoreError> {
	let meta = fs::symlink_metadata(dir).map_err(|e| io_err("inspect directory", dir, e))?;
	if meta.file_type().is_symlink() || !meta.is_dir() {
		return Err(invalid_arg(
			"destination parent must be a non-symlink directory",
		));
	}
	let canonical = fs::canonicalize(dir).map_err(|e| io_err("canonicalize directory", dir, e))?;
	if !canonical.starts_with(canonical_root) {
		return Err(invalid_arg(format!(
			"destination escapes root: {}",
			dir.display()
		)));
	}
	Ok(())
}

fn find_suffixed_path(
	canonical_root: &Path,
	target: &Path,
	rel_name: &str,
) -> Result<PathBuf, CoreError> {
	let parent = target
		.parent()
		.ok_or_else(|| invalid_arg("destination path has no parent directory"))?;
	let stem = target
		.file_stem()
		.and_then(|s| s.to_str())
		.ok_or_else(|| invalid_arg("destination file name is not valid UTF-8"))?;
	let ext = target.extension().and_then(|e| e.to_str());
	for counter in 1..=MAX_CONFLICT_SUFFIX {
		let name = match ext {
			Some(ext) => format!("{stem} ({counter}).{ext}"),
			None => format!("{stem} ({counter})"),
		};
		let candidate = parent.join(name);
		if !candidate.starts_with(canonical_root) {
			return Err(invalid_arg("suffixed destination escapes destination_root"));
		}
		match fs::symlink_metadata(&candidate) {
			Err(err) if err.kind() == ErrorKind::NotFound => return Ok(candidate),
			Err(err) => return Err(io_err("inspect suffixed destination", &candidate, err)),
			Ok(_) => {}
		}
	}
	Err(CoreError::TaskConflict {
		task_id: String::new(),
		reason: format!("too many name conflicts for {rel_name}"),
	})
}

fn copy_and_sync(src: &Path, dst: &Path) -> Result<(), CoreError> {
	let mut reader = File::open(src).map_err(|e| io_err("open staged file", src, e))?;
	let mut writer = OpenOptions::new()
		.write(true)
		.create_new(true)
		.open(dst)
		.map_err(|e| io_err("create temp commit file", dst, e))?;
	io::copy(&mut reader, &mut writer).map_err(|e| io_err("copy staged file", dst, e))?;
	writer
		.sync_all()
		.map_err(|e| io_err("sync temp commit file", dst, e))?;
	Ok(())
}

fn io_err(ctx: &str, path: &Path, error: io::Error) -> CoreError {
	CoreError::io(format!("{ctx} {}", path.display()), error)
}

fn invalid_arg(reason: impl Into<String>) -> CoreError {
	CoreError::InvalidArgument {
		reason: reason.into(),
	}
}
