// cb_core/src/api/core/backup.rs
//
// 从 `api/mod.rs` 原样搬来（纯移动，零行为变更）：一次性备份的 DTO/格式标识、
// 备份文件工具（删除 / 字节数 / 递归复制）与导出失败注入钩子。`export_backup`
// 的流程本身仍在 `api/commands.rs`。
use std::path::{Path, PathBuf};

/// 一次性备份的格式标识（写入 `manifest.json` 的 `format` 字段）。
///
/// v1 的约定：目录内包含 `core.db`、`logs.db`、`manifest.json`；当
/// `include_content=true` 时还包含 `cache/{blobs,files,downloads}` 的镜像。
/// **单向导出，没有恢复实现**；未来改变字段语义时必须换一个新标识。
pub const BACKUP_FORMAT: &str = "clipbridge-backup-v1";

/// `Core::export_backup` 的返回信息（FFI 直接把它放进 `data` 字段）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct BackupInfo {
	/// 最终备份目录（不是 `<dest>.partial`）。
	pub dest: PathBuf,
	pub core_db_bytes: u64,
	pub logs_db_bytes: u64,
	pub content_bytes: u64,
	pub items: i64,
	pub history: i64,
	pub created_at_ms: i64,
}

/// 各表的行数快照；与 `core.db` 的 `VACUUM INTO` 在同一把锁内采集，因此一致。
#[derive(Debug, Clone, serde::Serialize)]
pub struct BackupCounts {
	pub items: i64,
	pub history: i64,
	pub content_cache: i64,
	pub trusted_peers: i64,
	pub peer_rules: i64,
	/// 来自 `logs.db` 的独立快照。
	pub logs: i64,
}

/// 备份产物的字节数。
#[derive(Debug, Clone, serde::Serialize)]
pub struct BackupSizes {
	pub core_db_bytes: u64,
	pub logs_db_bytes: u64,
	pub content_bytes: u64,
	pub total_bytes: u64,
}

/// `<dest>/manifest.json` 的内容。
#[derive(Debug, Clone, serde::Serialize)]
pub struct BackupManifest {
	pub format: String,
	/// `core.db` 的 schema 版本（[`crate::store::SCHEMA_VERSION`]）。
	pub schema_version: i64,
	pub app_version: String,
	pub created_at_ms: i64,
	pub include_content: bool,
	pub counts: BackupCounts,
	pub sizes: BackupSizes,
}

/// 删除路径（文件或目录，递归）；不存在时视为成功。
pub(crate) fn remove_path_if_exists(path: &Path) -> anyhow::Result<()> {
	match std::fs::symlink_metadata(path) {
		Ok(meta) => if meta.file_type().is_dir() {
			std::fs::remove_dir_all(path)
		} else {
			std::fs::remove_file(path)
		}
		.map_err(|error| {
			anyhow::Error::new(error)
				.context(format!("failed to remove stale path: {}", path.display()))
		}),
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
		Err(error) => Err(anyhow::Error::new(error)
			.context(format!("failed to inspect stale path: {}", path.display()))),
	}
}

/// 文件字节数；刚刚由 `VACUUM INTO` 生成的文件必须存在。
pub(crate) fn file_len(path: &Path) -> anyhow::Result<u64> {
	std::fs::metadata(path)
		.map(|meta| meta.len())
		.map_err(|error| {
			anyhow::Error::new(error)
				.context(format!("failed to stat backup file: {}", path.display()))
		})
}

/// 递归复制目录树，返回写入的字节数。
///
/// `NotFound` 视为源文件在并发 GC 中消失（跳过）；其它错误向上传播，由调用方
/// 清理 partial。符号链接不跟随（避免把缓存目录之外的任意文件带进备份）。
pub(crate) fn copy_tree(src: &Path, dst: &Path) -> anyhow::Result<u64> {
	let meta = match std::fs::symlink_metadata(src) {
		Ok(meta) => meta,
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
		Err(error) => {
			return Err(
				anyhow::Error::new(error).context(format!("failed to inspect: {}", src.display()))
			);
		}
	};

	if meta.file_type().is_symlink() {
		// 不复制链接目标：备份只包含缓存目录内真实存在的常规文件。
		return Ok(0);
	}
	if meta.is_dir() {
		std::fs::create_dir_all(dst).map_err(|error| {
			anyhow::Error::new(error).context(format!("failed to create dir: {}", dst.display()))
		})?;
		let mut total = 0_u64;
		let entries = std::fs::read_dir(src).map_err(|error| {
			anyhow::Error::new(error).context(format!("failed to read dir: {}", src.display()))
		})?;
		for entry in entries {
			let entry = entry.map_err(|error| {
				anyhow::Error::new(error)
					.context(format!("failed to read dir entry: {}", src.display()))
			})?;
			let child_src = entry.path();
			let child_dst = dst.join(entry.file_name());
			total = total.saturating_add(copy_tree(&child_src, &child_dst)?);
		}
		Ok(total)
	} else if meta.is_file() {
		if let Some(parent) = dst.parent() {
			std::fs::create_dir_all(parent).map_err(|error| {
				anyhow::Error::new(error)
					.context(format!("failed to create dir: {}", parent.display()))
			})?;
		}
		match std::fs::copy(src, dst) {
			Ok(bytes) => Ok(bytes),
			Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
			Err(error) => Err(anyhow::Error::new(error).context(format!(
				"failed to copy {} -> {}",
				src.display(),
				dst.display()
			))),
		}
	} else {
		// 设备/管道等特殊文件：缓存目录里不应出现，静默跳过。
		Ok(0)
	}
}

/// 仅测试用的导出失败注入点；thread-local 避免并行测试互相影响。
#[cfg(test)]
pub(crate) mod export_test_hooks {
	use std::cell::Cell;

	thread_local! {
		static FAIL_AFTER_SNAPSHOT: Cell<bool> = const { Cell::new(false) };
	}

	pub(crate) fn set_fail_after_snapshot(fail: bool) {
		FAIL_AFTER_SNAPSHOT.with(|flag| flag.set(fail));
	}

	pub(crate) fn fail_after_snapshot() -> bool {
		FAIL_AFTER_SNAPSHOT.with(Cell::get)
	}
}
