// cb_core/src/api/core/backup.rs
//
// 从 `api/mod.rs` 原样搬来（纯移动，零行为变更）：一次性备份的 DTO/格式标识、
// 备份文件工具（删除 / 字节数 / 递归复制）与导出失败注入钩子。`export_backup`
// 的流程本身仍在 `api/commands.rs`。
//
// F3 追加：**pre-init 覆盖式恢复**（[`restore_backup`]）。它不属于 `Core`（恢复
// 必须在 `cb_init` 之前发生），因此是这里的自由函数，复用同一套备份目录约定与
// 文件工具；`cb_export_backup` 的形状/语义一字未改。
use std::path::{Path, PathBuf};

use crate::api::error::RestoreReject;
use crate::store::{DbAvailability, SCHEMA_VERSION};

/// 一次性备份的格式标识（写入 `manifest.json` 的 `format` 字段）。
///
/// v1 的约定：目录内包含 `core.db`、`logs.db`、`manifest.json`；当
/// `include_content=true` 时还包含 `cache/{blobs,files,downloads}` 的镜像。
/// 恢复入口是 [`restore_backup`]（覆盖式、pre-init）；未来改变字段语义时必须换一个
/// 新标识。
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

/// `restore_backup`（F3：pre-init 覆盖式灾难恢复）的返回信息。
///
/// 与 [`BackupInfo`] 对称：`data_dir` / `cache_dir` 是**最终**目标目录（不是
/// `<data>.restore-partial`），字节数是实际落盘的量。
#[derive(Debug, Clone, serde::Serialize)]
pub struct RestoreInfo {
	pub data_dir: PathBuf,
	pub cache_dir: PathBuf,
	pub core_db_bytes: u64,
	pub logs_db_bytes: u64,
	/// 合并进 `cache_dir` 的 CAS 字节数（尽力而为，见 `copy_restored_content`）。
	pub content_bytes: u64,
	/// 目标 `data_dir` 在恢复前是否已有数据（`false` = 恢复到空/全新目录）。
	pub replaced_existing: bool,
	pub created_at_ms: i64,
}

/// **pre-init** 覆盖式灾难恢复：把备份目录原子地换到 `data_dir`（F3）。
///
/// # 为什么只能在 `cb_init` 之前执行
///
/// 恢复是**覆盖式**的（不做合并：跨设备/账号冲突没有可判定的语义），而运行中的
/// Core 已经把 `core.db` / `logs.db` 的连接、WAL 与内存投影都建好了；在那是替换
/// 文件，等于把运行中的执行体脚下的地板换掉。因此本入口不注册句柄、不启动 runtime、
/// 不发任何事件，调用方必须在 `cb_init` 之前（或 `cb_shutdown` 之后）调用。
///
/// # 顺序（每一步都保证“失败不留半成品”）
///
/// 1. **校验备份完整性**（只读）：`core.db` 能打开且 `user_version` 在
///    `1..=SCHEMA_VERSION`、`logs.db` 存在。不满足 →
///    [`RestoreReject::Incomplete`]，**目标目录一个字节都不动**。
///    `cache/`（内容镜像）**可选**：`include_content=false` 的元数据-only 备份同样
///    可以恢复——恢复出来的库会有 `present=1` 但本机没有 blob 的行，而
///    `cb_init` 的启动对账（`reconcile_cache_presence`）会把它们改回 `present=0`，
///    “有元数据、无内容”本来就是合法状态（内容可以按需从对端重新拉）。
/// 2. **目标守卫**：`data_dir` 已有数据时必须 `overwrite = true`，否则
///    [`RestoreReject::Incomplete`]（同样是零改动）。
/// 3. **并发守卫**：目标 `core.db` 正被占用 → [`RestoreReject::Busy`]（`CORE_BUSY`）。
///    只探测、不强删：探测是一次 `BEGIN EXCLUSIVE` + `ROLLBACK`（见
///    `crate::store::probe_exclusive`）。
/// 4. **staging**：把备份的 `core.db` / `logs.db` 复制到同级
///    `<data_dir>.restore-partial`；复制失败只删临时目录。
/// 5. **原子替换**：旧目录先 `rename` 成 `<data_dir>.restore-old`，再把 staging
///    `rename` 成 `data_dir`；发布失败就把旧目录 `rename` 回去（回滚点就在手上，
///    不存在“半新半旧”的目录）。
/// 6. **内容合并**：备份若带 `cache/{blobs,files,downloads}` 就尽力合并进
///    `cache_dir`（见 `copy_restored_content`）；没有内容镜像就只恢复元数据，
///    `RestoreInfo::content_bytes` 为 0。
///
/// 备份是**整目录复制**而不是逐文件覆盖：`data_dir` 里不属于备份的文件（上次崩溃
/// 留下的 `-wal`/`-shm`、旧版本的残留）不会跟着“恢复成功”一起活下来。
pub fn restore_backup(
	backup_dir: &Path,
	data_dir: &Path,
	cache_dir: &Path,
	overwrite: bool,
) -> anyhow::Result<RestoreInfo> {
	let backup = verify_backup(backup_dir)?;

	let (target_exists, replaced_existing) = inspect_target(data_dir)?;
	if replaced_existing && !overwrite {
		return Err(anyhow::Error::new(RestoreReject::incomplete(format!(
			"restore target already contains data ({}): pass \"overwrite\": true to replace it",
			data_dir.display()
		))));
	}

	// 并发守卫放在“动盘”之前、`overwrite` 判定之后：被拒绝的调用不该在目标目录里
	// 留下探测连接的痕迹（哪怕只是一个会被回收的 -wal/-shm）。
	let db_path = data_dir.join("core.db");
	if let DbAvailability::InUse(detail) = crate::store::probe_exclusive(&db_path) {
		return Err(anyhow::Error::new(RestoreReject::busy(format!(
			"restore target is in use, stop the running core first ({}): {detail}",
			data_dir.display()
		))));
	}

	let file_name = data_dir.file_name().ok_or_else(|| {
		anyhow::anyhow!(
			"restore target must have a file name (a sibling staging dir is required): {}",
			data_dir.display()
		)
	})?;
	let file_name = file_name.to_string_lossy().into_owned();
	let staged_data = data_dir.with_file_name(format!("{file_name}.restore-partial"));
	let previous = data_dir.with_file_name(format!("{file_name}.restore-old"));

	remove_path_if_exists(&staged_data)?;
	stage_restored_data(&backup, &staged_data)?;

	// 旧目录先让位（rename 不是删除：回滚点就在手上）。
	remove_path_if_exists(&previous)?;
	if target_exists {
		if let Err(error) = std::fs::rename(data_dir, &previous) {
			let _ = remove_path_if_exists(&staged_data);
			return Err(anyhow::Error::new(error).context(format!(
				"failed to move the previous data dir aside: {}",
				data_dir.display()
			)));
		}
	}
	if let Err(error) = std::fs::rename(&staged_data, data_dir) {
		// 发布失败：把旧目录放回原位，目标退回恢复前的状态。
		let rolled_back = !target_exists || std::fs::rename(&previous, data_dir).is_ok();
		let _ = remove_path_if_exists(&staged_data);
		return Err(anyhow::Error::new(error).context(format!(
			"failed to publish the restored data dir: {} (rolled_back={rolled_back})",
			data_dir.display()
		)));
	}
	// 发布已成功：旧目录是可回收垃圾。删不掉只留下一个 `*.restore-old`，
	// 不影响“恢复后的目录就是备份内容”这条正确性，因此不把它升级成失败。
	let _ = remove_path_if_exists(&previous);

	let content_bytes = copy_restored_content(&backup.cache_dir, cache_dir);

	Ok(RestoreInfo {
		data_dir: data_dir.to_path_buf(),
		cache_dir: cache_dir.to_path_buf(),
		core_db_bytes: backup.core_db_bytes,
		logs_db_bytes: backup.logs_db_bytes,
		content_bytes,
		replaced_existing,
		created_at_ms: crate::util::now_ms(),
	})
}

/// 备份完整性校验的产物（全部是已**验证存在且可读**的路径）。
struct VerifiedBackup {
	core_db: PathBuf,
	logs_db: PathBuf,
	/// `<backup>/cache`；**可能不存在**（`include_content=false` 的元数据-only 备份）。
	cache_dir: PathBuf,
	core_db_bytes: u64,
	logs_db_bytes: u64,
}

/// 校验备份目录完整性；不满足即 [`RestoreReject::Incomplete`]（**只读**，不改任何目录）。
///
/// 准入条件（两份**持久数据**缺一不可）：`core.db`（可打开 + `user_version` 在
/// `1..=SCHEMA_VERSION`）与 `logs.db`。`cache/`（内容镜像）**可选**：
///
/// - `include_content=true` 的备份带 `cache/{blobs,files,downloads}`，恢复时合并；
/// - `include_content=false` 的备份只有两个库。这**不是**不完整——“有元数据、无内容”
///   是合法状态（`content_cache.present=0` 表示内容不在本机，可按需从对端重拉），
///   而恢复后的库即使声称 `present=1`，`cb_init` 的启动对账也会把它改回 0。
///   拒绝这种备份等于让“为省体积导出的备份”永远恢复不了。
///
/// 唯一的形态要求：`cache` 若存在**必须是目录**（同名普通文件是损坏的备份）。
fn verify_backup(backup_dir: &Path) -> anyhow::Result<VerifiedBackup> {
	let reject = |message: String| anyhow::Error::new(RestoreReject::incomplete(message));

	let meta = std::fs::metadata(backup_dir)
		.map_err(|error| reject(format!("backup directory is not readable: {error}")))?;
	if !meta.is_dir() {
		return Err(reject(format!(
			"backup path is not a directory: {}",
			backup_dir.display()
		)));
	}

	let core_db = backup_dir.join("core.db");
	let logs_db = backup_dir.join("logs.db");
	let cache_dir = backup_dir.join("cache");
	if !core_db.is_file() {
		return Err(reject(format!(
			"backup is incomplete: missing core.db in {}",
			backup_dir.display()
		)));
	}
	if !logs_db.is_file() {
		return Err(reject(format!(
			"backup is incomplete: missing logs.db in {}",
			backup_dir.display()
		)));
	}
	// `cache/` 可选，但存在时必须是目录：同名普通文件意味着备份被破坏。
	if let Ok(cache_meta) = std::fs::symlink_metadata(&cache_dir) {
		if !cache_meta.file_type().is_dir() {
			return Err(reject(format!(
				"backup is corrupt: cache is not a directory in {}",
				backup_dir.display()
			)));
		}
	}

	// `core.db` 必须真的能打开，且 schema 版本在支持范围内：高于本版本的库是
	// “新 Core 的备份”，旧 Core 打开它只会就地降级/丢列，必须显式拒绝。
	let version = crate::store::read_user_version(&core_db)
		.map_err(|error| reject(format!("backup core.db is not usable: {error:#}")))?;
	if version <= 0 || version > SCHEMA_VERSION {
		return Err(reject(format!(
			"backup core.db user_version={version} is outside the supported range 1..={SCHEMA_VERSION}"
		)));
	}

	Ok(VerifiedBackup {
		core_db_bytes: file_len(&core_db)?,
		logs_db_bytes: file_len(&logs_db)?,
		core_db,
		logs_db,
		cache_dir,
	})
}

/// 目标 `data_dir` 的现状：`(是否存在, 是否已有数据)`。
fn inspect_target(data_dir: &Path) -> anyhow::Result<(bool, bool)> {
	match std::fs::symlink_metadata(data_dir) {
		Ok(meta) => {
			if !meta.file_type().is_dir() {
				anyhow::bail!(
					"restore target exists and is not a directory: {}",
					data_dir.display()
				);
			}
			let mut entries = std::fs::read_dir(data_dir).map_err(|error| {
				anyhow::Error::new(error)
					.context(format!("failed to inspect: {}", data_dir.display()))
			})?;
			Ok((true, entries.next().transpose()?.is_some()))
		}
		Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok((false, false)),
		Err(error) => {
			Err(anyhow::Error::new(error)
				.context(format!("failed to inspect: {}", data_dir.display())))
		}
	}
}

/// 把备份的两个库复制进 staging 目录；失败时只清理 staging（目标零改动）。
fn stage_restored_data(backup: &VerifiedBackup, staged_dir: &Path) -> anyhow::Result<()> {
	let staged = (|| -> anyhow::Result<()> {
		std::fs::create_dir_all(staged_dir).map_err(|error| {
			anyhow::Error::new(error).context(format!(
				"failed to create staging dir: {}",
				staged_dir.display()
			))
		})?;
		std::fs::copy(&backup.core_db, staged_dir.join("core.db"))
			.map_err(|error| anyhow::Error::new(error).context("failed to stage core.db"))?;
		std::fs::copy(&backup.logs_db, staged_dir.join("logs.db"))
			.map_err(|error| anyhow::Error::new(error).context("failed to stage logs.db"))?;
		Ok(())
	})();

	if let Err(error) = staged {
		let _ = remove_path_if_exists(staged_dir);
		return Err(error.context(format!(
			"failed to stage the backup into {}",
			staged_dir.display()
		)));
	}
	Ok(())
}

/// 把备份的 CAS 镜像（`cache/{blobs,files,downloads}`）**尽力**合并进 `cache_dir`。
///
/// 备份没有内容镜像（`include_content=false`）时这里什么都不做、返回 0：元数据-only
/// 恢复是受支持的形态，“有元数据、无内容”本身就是合法状态（`present=0`）。
///
/// 为什么内容的失败不升级成整体失败：内容是可重建的缓存，且 CAS 按 `sha256` 寻址
/// （同名即同内容，合并幂等）。最坏情况只是“元数据说 `present=1` 但 blob 不在”，
/// 而 `Core::try_init` 的启动对账（`reconcile_cache_presence`）会把这种行改回
/// `present=0`、GC 再把孤儿 blob 清掉——即**自愈到“未缓存”**，而不是坏库。
/// 拿这个去否定**已经成功的持久数据恢复**（`core.db` / `logs.db` 已原子就位）只会
/// 让调用方误以为目标目录还不可用。
fn copy_restored_content(backup_cache: &Path, cache_dir: &Path) -> u64 {
	let mut total = 0_u64;
	for sub in ["blobs", "files", "downloads"] {
		let src = backup_cache.join(sub);
		if !src.is_dir() {
			continue;
		}
		match copy_tree(&src, &cache_dir.join(sub)) {
			Ok(bytes) => total = total.saturating_add(bytes),
			Err(error) => eprintln!(
				"[restore] failed to merge cached content `{sub}` into {}: {error:#}",
				cache_dir.display()
			),
		}
	}
	total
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
