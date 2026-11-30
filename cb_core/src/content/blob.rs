// cb_core/src/content/blob.rs
//
// t25（G2）：内容从 `cas.rs` **原样搬来**（纯移动，零行为变更）。
// 归属：blob 路径解析、原子写（临时文件 → rename）、视图物化与删除。

use super::*;

use std::io::Write;

use anyhow::Context as _;

use super::sweep::{file_id, FileId};

use crate::util::hash::sha256_hex;

use crate::util::id::new_uuid_v4;

impl Cas {
	pub fn blob_path(&self, sha256_hex: &str) -> anyhow::Result<PathBuf> {
		let hash = safety::parse_sha256(sha256_hex)?;
		Ok(self.blobs_dir.join(hash.prefix()).join(hash.as_str()))
	}

	pub fn blob_exists(&self, sha256_hex: &str) -> bool {
		self.blob_path(sha256_hex).is_ok_and(|p| p.exists())
	}

	/// 返回：是否发生了“新写入”
	pub fn put_if_absent(
		&self,
		sha256_hex: &str,
		bytes: &[u8],
		tmp_name: &str,
	) -> anyhow::Result<bool> {
		use std::io;

		let dst = self.blob_path(sha256_hex)?;
		if dst.exists() {
			return Ok(false);
		}
		if let Some(parent) = dst.parent() {
			fs::create_dir_all(parent)?;
		}

		let tmp = self.tmp_dir.join(tmp_name);
		fs::write(&tmp, bytes)?;

		// 最后再查一次，减少“覆盖写”的概率（仍可能竞态，但 worst case 写入相同内容）
		if dst.exists() {
			let _ = fs::remove_file(&tmp);
			return Ok(false);
		}

		match fs::rename(&tmp, &dst) {
			Ok(()) => Ok(true),

			// 竞态：别人已经写好了（Windows 常见：AlreadyExists）
			Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
				let _ = fs::remove_file(&tmp);
				Ok(false)
			}

			// 其他错误：清理 tmp，再向上抛
			Err(e) => {
				let _ = fs::remove_file(&tmp);
				Err(e.into())
			}
		}
	}

	/// `<cache_dir>/files`：`materialize_blob` 创建的带后缀视图。
	pub(super) fn files_dir(&self) -> PathBuf {
		self.cache_dir.join("files")
	}

	/// `<cache_dir>/downloads`：`materialize_file` 创建的按传输隔离的视图。
	pub(super) fn downloads_dir(&self) -> PathBuf {
		self.cache_dir.join("downloads")
	}

	/// 删除 `files/` 下名字为 `<sha>.<ext>`（或 Windows 归一化后的 `<sha>`）的视图链接。
	fn remove_files_views(&self, sha256_hex: &str) -> anyhow::Result<()> {
		let entries = match fs::read_dir(self.files_dir()) {
			Ok(entries) => entries,
			Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
			Err(e) => return Err(e.into()),
		};
		let prefix = format!("{sha256_hex}.");
		for entry in entries {
			let entry = match entry {
				Ok(entry) => entry,
				Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
				Err(e) => return Err(e.into()),
			};
			let path = entry.path();
			if !path.is_file() {
				continue;
			}
			let name = entry.file_name();
			let name = name.to_string_lossy();
			if name == sha256_hex || name.starts_with(&prefix) {
				match fs::remove_file(&path) {
					Ok(()) => {}
					Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
					Err(e) => {
						return Err(anyhow::Error::new(e)
							.context(format!("failed to remove view link: {}", path.display())))
					}
				}
			}
		}
		Ok(())
	}

	/// 删除 `downloads/` 下与 blob 指向同一 inode 的硬链接视图。
	///
	/// 目录结构是 `downloads/<transfer_id>/<filename>`，没有持久化 sha 映射，
	/// 因此用文件身份（inode）匹配；复制回退产生的独立副本无法匹配（见 [`Cas::remove_blob`]）。
	fn remove_download_views_with_id(&self, id: FileId) -> anyhow::Result<()> {
		fn walk(dir: &Path, id: FileId) -> anyhow::Result<()> {
			let entries = match fs::read_dir(dir) {
				Ok(entries) => entries,
				Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
				Err(e) => return Err(e.into()),
			};
			for entry in entries {
				let entry = match entry {
					Ok(entry) => entry,
					Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
					Err(e) => return Err(e.into()),
				};
				let path = entry.path();
				let meta = match fs::symlink_metadata(&path) {
					Ok(meta) => meta,
					Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
					Err(e) => return Err(e.into()),
				};
				let ft = meta.file_type();
				if ft.is_dir() {
					walk(&path, id)?;
				} else if ft.is_file() && file_id(&path, &meta) == Some(id) {
					match fs::remove_file(&path) {
						Ok(()) => {}
						Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
						Err(e) => {
							return Err(anyhow::Error::new(e).context(format!(
								"failed to remove download view link: {}",
								path.display()
							)))
						}
					}
				}
			}
			Ok(())
		}
		walk(&self.downloads_dir(), id)
	}

	/// 删除 blob，并同步删除引用它的视图链接（`files/<sha>.<ext>` 与
	/// `downloads/<tid>/<name>` 中指向同一 inode 的硬链接），返回被删 blob 自身的字节数。
	///
	/// 硬链接共享 inode：只删 blob 不会真正释放磁盘（视图还持有该 inode），
	/// 所以必须先删视图、再删 blob。调用方也不能把返回值当作“已释放字节数”，
	/// GC 会在删除后用 [`Cas::total_size_bytes`] 重新核算。
	///
	/// 视图删除失败（例如 Windows 上目标文件仍被外壳打开）时返回错误且**不删除 blob**，
	/// 避免出现“blob 没了、视图还在、空间仍被占用”的半完成状态。
	///
	/// 已知限制：`downloads/` 视图没有持久化 sha 映射，只能按 inode 识别硬链接；
	/// 若创建时因文件系统不支持硬链接而退化成了复制，该副本无法被追踪，只能等
	/// `clear_all()` 清理。
	pub fn remove_blob(&self, sha256_hex: &str) -> anyhow::Result<i64> {
		let p = self.blob_path(sha256_hex)?;
		let id = match fs::symlink_metadata(&p) {
			Ok(meta) => match file_id(&p, &meta) {
				Some(id) => Some(id),
				// 取不到身份就无法确认 downloads/ 里是否还有硬链接视图，
				// 拒绝删除，避免“账面释放、实际未释放”。
				None => anyhow::bail!(
					"cannot determine file identity for blob {sha256_hex}; refusing to evict"
				),
			},
			Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
			Err(e) => return Err(e.into()),
		};

		// 1) files/ 视图按名字精确匹配
		self.remove_files_views(sha256_hex)?;

		// 2) downloads/ 视图按同一 inode 识别
		if let Some(id) = id {
			self.remove_download_views_with_id(id)?;
		}

		// 3) 最后删 blob 本身
		if !p.exists() {
			return Ok(0);
		}
		let sz = p.metadata().map_or(0, |m| m.len() as i64);
		fs::remove_file(p)?;
		Ok(sz)
	}

	/// M3: 获取一个用于传输的临时文件路径
	/// 格式: <cache_dir>/tmp/<transfer_id>
	///
	/// transfer_id 来自对端 `ContentBegin.req_id`，必须校验为单一安全分量，
	/// 否则对端可以借 `../` 写到缓存目录之外。
	pub fn get_tmp_path(&self, transfer_id: &str) -> anyhow::Result<PathBuf> {
		safety::tmp_path(&self.tmp_dir, transfer_id)
	}

	/// M3: 将临时文件“转正”为 Blob（无 fsync，保持旧行为；本地 ingest 路径使用）。
	/// 1. 检查 sha256 是否匹配 (Actor 已校验，这里主要是移动文件)
	/// 2. 移动(rename)到 blobs 目录
	///
	/// 返回: 最终的 blob 路径
	pub fn commit_tmp_file(&self, tmp_path: &Path, sha256: &str) -> anyhow::Result<PathBuf> {
		self.commit_tmp_file_inner(tmp_path, sha256)
	}

	/// 实际的 rename 逻辑（带策略与不带策略的 commit 共用）。
	///
	/// **完整性契约**：本函数信任调用方传入的 `sha256` 已由调用方验证。
	/// 接收路径（session/actor.rs）在调用前必须确认整文件 hash 已重算并匹配，
	/// 且区间计划覆盖 `[0, total_bytes)`；否则“目标 blob 已存在”会保留旧内容，
	/// 而新 tmp 会被静默删除，形成无法检测的投毒。
	fn commit_tmp_file_inner(&self, tmp_path: &Path, sha256: &str) -> anyhow::Result<PathBuf> {
		let dst = self.blob_path(sha256)?;

		// 1. 目标如果已存在，直接删除临时文件并返回成功
		if dst.exists() {
			let _ = fs::remove_file(tmp_path);
			return Ok(dst);
		}

		// 2. 确保父目录存在
		if let Some(parent) = dst.parent() {
			fs::create_dir_all(parent)?;
		}

		// 3. 原子重命名
		// 注意：跨分区 rename 可能会失败，但在 cache_dir 内部通常没问题
		match fs::rename(tmp_path, &dst) {
			Ok(()) => Ok(dst),
			Err(e) => {
				// 如果失败，清理临时文件
				let _ = fs::remove_file(tmp_path);
				Err(e.into())
			}
		}
	}

	/// 按 fsync 策略把临时文件转正。
	///
	/// 顺序契约（接收路径据此决定何时允许上报 `CONTENT_CACHED`）：
	/// - [`FsyncDecision::SyncBeforeCommit`]：先 `sync_all()`（目标已存在时同步最终
	///   blob），成功后才 rename；sync 失败直接返回错误，传输不得上报完成。
	/// - [`FsyncDecision::CommitThenSyncInBackground`]：只 rename；返回
	///   [`DurabilityOutcome::Pending`]，由调用方置 `durable=0` 并投递后台队列。
	/// - [`FsyncDecision::NoSync`]：只 rename，返回 [`DurabilityOutcome::NotSynced`]。
	pub fn commit_tmp_file_with_policy(
		&self,
		tmp_path: &Path,
		sha256: &str,
		decision: FsyncDecision,
	) -> anyhow::Result<CommitOutcome> {
		let durability = match decision {
			FsyncDecision::SyncBeforeCommit => {
				let dst = self.blob_path(sha256)?;
				// 目标已存在说明 rename 只做去重删除；此时真正要落盘的是最终 blob。
				let to_sync = if dst.exists() {
					dst.as_path()
				} else {
					tmp_path
				};
				let sync_result = self.sync_all_file(to_sync);
				if let Err(e) = sync_result {
					// fsync 失败等价于“无法保证已落盘”：commit 失败，并清掉 tmp
					// （writer Task 的 TempFileGuard 在提交前已放弃删除权）。
					let _ = fs::remove_file(tmp_path);
					return Err(anyhow::Error::new(e)).with_context(|| {
						format!("fsync before commit failed: {}", to_sync.display())
					});
				}
				DurabilityOutcome::Synced
			}
			FsyncDecision::CommitThenSyncInBackground => DurabilityOutcome::Pending,
			FsyncDecision::NoSync => DurabilityOutcome::NotSynced,
		};

		let blob_path = self.commit_tmp_file_inner(tmp_path, sha256)?;
		Ok(CommitOutcome {
			blob_path,
			durability,
		})
	}

	/// M3: 为 Blob 创建一个带后缀的“视图” (用于 Image/File)
	/// 策略：尝试硬链接，不支持则复制。文件名为 <sha256>.<ext>，放在 blobs/views/ 目录下 (或 cache_dir/files)
	pub fn materialize_blob(&self, sha256: &str, ext: &str) -> anyhow::Result<PathBuf> {
		let blob_path = self.blob_path(sha256)?;
		if !blob_path.exists() {
			anyhow::bail!("Blob not found: {sha256}");
		}

		// 构造目标路径：cache_dir/files/<sha256>.<ext>
		// 这样可以避免同一个 sha 不同后缀的冲突，且易于清理
		let views_dir = self.cache_dir.join("files");
		if !views_dir.exists() {
			fs::create_dir_all(&views_dir)?;
		}

		// 清理 ext 中的点，防止传入 ".png" 导致 "..png"
		let safe_ext = ext.trim_start_matches('.');
		let filename = format!("{sha256}.{safe_ext}");
		let target_path = views_dir.join(filename);
		safety::ensure_within_cache(&self.cache_dir, &target_path)?;

		if target_path.exists() {
			return Ok(target_path);
		}

		// 尝试硬链接 (高性能)
		if fs::hard_link(&blob_path, &target_path).is_err() {
			// 硬链接失败（可能是跨分区），回退到复制
			fs::copy(&blob_path, &target_path)?;
		}

		Ok(target_path)
	}

	/// M3-3: 为 Blob 创建指定文件名的“视图”
	/// 路径: <cache_dir>/downloads/<transfer_id>/<filename>
	/// 这样可以隔离不同传输的同名文件，且方便 Shell 访问
	pub fn materialize_file(
		&self,
		sha256: &str,
		transfer_id: &str,
		filename: &str,
	) -> anyhow::Result<PathBuf> {
		// sha256、transfer_id、filename 都来自对端（ContentBegin / ItemMeta），
		// 任一值未校验都可能把文件写出 cache_dir。
		safety::parse_sha256(sha256)?;
		safety::validate_file_name(transfer_id)?;
		safety::validate_file_name(filename)?;

		let blob_path = self.blob_path(sha256)?;
		if !blob_path.exists() {
			anyhow::bail!("Blob not found: {sha256}");
		}

		// 目录结构：cache/downloads/transfer_id/
		let download_dir = self.cache_dir.join("downloads").join(transfer_id);
		fs::create_dir_all(&download_dir)?;

		let target_path = download_dir.join(filename);
		safety::ensure_within_cache(&self.cache_dir, &target_path)?;

		// 如果文件已存在且 Hash 一致，直接返回（断点续传/幂等优化）
		if target_path.exists() {
			// 这里简略跳过 hash 校验，假设路径独占
			return Ok(target_path);
		}

		// 尝试硬链接，失败则复制
		if fs::hard_link(&blob_path, &target_path).is_err() {
			fs::copy(&blob_path, &target_path)?;
		}

		Ok(target_path)
	}

	/// 辅助方法：直接将内存数据写入 Blob，返回 sha256
	pub fn put_blob(&self, data: &[u8]) -> anyhow::Result<String> {
		// 1. 计算 Hash（唯一实现：util::hash::sha256_hex）
		let sha256 = sha256_hex(data);

		// 2. 检查是否已存在
		let target_path = self.blob_path(&sha256)?;
		if target_path.exists() {
			return Ok(sha256);
		}

		// 3. 写入临时文件
		// 使用一个随机 UUID 或简单名字做临时文件名
		let tmp_name = format!("ingest_{}", new_uuid_v4());
		let tmp_path = self.tmp_dir.join(tmp_name);

		{
			let mut file = fs::File::create(&tmp_path)?;
			file.write_all(data)?;
			file.flush()?;
		}

		// 4. Commit (复用已有的 commit_tmp_file 或直接 rename)
		// 这里直接调用我们在 Step 2 实现的 commit_tmp_file 即可
		// 注意：commit_tmp_file 可能需要 public，或者在这里直接写 rename 逻辑
		self.commit_tmp_file(&tmp_path, &sha256)?;

		Ok(sha256)
	}

	/// 清空所有缓存（删除所有 blobs 和临时文件）
	pub fn clear_all(&self) -> anyhow::Result<()> {
		// 删除 blobs 目录下的所有文件
		if self.blobs_dir.exists() {
			// 遍历所有子目录并删除文件
			fn remove_dir_contents(dir: &Path) -> anyhow::Result<()> {
				if !dir.exists() {
					return Ok(());
				}
				for entry in fs::read_dir(dir)? {
					let entry = entry?;
					let path = entry.path();
					if path.is_dir() {
						// 递归删除子目录
						remove_dir_contents(&path)?;
						let _ = fs::remove_dir(&path);
					} else {
						let _ = fs::remove_file(&path);
					}
				}
				Ok(())
			}
			remove_dir_contents(&self.blobs_dir)?;
		}

		// 删除 tmp 目录下的所有文件
		if self.tmp_dir.exists() {
			for entry in fs::read_dir(&self.tmp_dir)? {
				let entry = entry?;
				let path = entry.path();
				if path.is_file() {
					let _ = fs::remove_file(&path);
				}
			}
		}

		// 删除 files 目录（materialize_blob 创建的视图文件）
		let files_dir = self.cache_dir.join("files");
		if files_dir.exists() {
			for entry in fs::read_dir(&files_dir)? {
				let entry = entry?;
				let path = entry.path();
				if path.is_file() {
					let _ = fs::remove_file(&path);
				}
			}
		}

		// 删除 downloads 目录（materialize_file 创建的文件）
		let downloads_dir = self.cache_dir.join("downloads");
		if downloads_dir.exists() {
			fn remove_dir_recursive(dir: &Path) -> anyhow::Result<()> {
				if !dir.exists() {
					return Ok(());
				}
				for entry in fs::read_dir(dir)? {
					let entry = entry?;
					let path = entry.path();
					if path.is_dir() {
						remove_dir_recursive(&path)?;
						let _ = fs::remove_dir(&path);
					} else {
						let _ = fs::remove_file(&path);
					}
				}
				Ok(())
			}
			remove_dir_recursive(&downloads_dir)?;
		}

		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn remove_blob_removes_view_links_and_frees_bytes() {
		let dir = tempfile::tempdir().unwrap();
		let cas = Cas::new(dir.path()).unwrap();
		let data = [9u8; 256];
		let sha = cas.put_blob(&data).unwrap();

		let blob_view = cas.materialize_blob(&sha, "png").unwrap();
		let download_view = cas.materialize_file(&sha, "tid-2", "b.png").unwrap();
		assert_eq!(cas.total_size_bytes().unwrap(), 256);

		cas.remove_blob(&sha).unwrap();

		// blob 与两个视图链接都必须消失，占用归零（否则 GC 会认为已释放而实际没有）
		assert!(!cas.blob_exists(&sha));
		assert!(!blob_view.exists());
		assert!(!download_view.exists());
		assert_eq!(cas.total_size_bytes().unwrap(), 0);
	}
}
