// cb_core/src/api/commands.rs
//
// t14 机械拆分：本文件的 `impl Core` 方法块从 `api.rs` **原样搬来**（纯移动，零行为变更）。
// 归属：生命周期/状态变更类命令（有副作用、由壳主动触发）。只读查询在 `queries.rs`，
// 本地摄入/lazy-fetch/GC 在 `ingest.rs`，facade 与共享类型在 `mod.rs`。

use super::*;
use crate::store::{count_table_rows_on, vacuum_into_connection};

impl Core {
	pub fn shutdown(&self) {
		self.inner.shutdown();
	}

	/// 清空所有缓存（CAS blobs、临时文件、视图等）
	///
	/// 只清“内容”、不清“元数据”：`content_cache` 行必须保留（只把 `present` /
	/// `durable` 置 0），因为 `items`/`history` 的读取都以 INNER JOIN
	/// `content_cache` 取 `total_bytes`；删行会让整个历史记录从所有查询中消失。
	///
	/// # 顺序（B9 / §4.5.1）
	///
	/// **先**写回 `present=0/durable=0`，写回成功**之后**才删磁盘上的 blob。
	/// 顺序不可交换：旧实现先 `cas.clear_all()`，写回失败就会留下 `present=1`
	/// 但 blob 全没的账实相反状态（读路径以为内容还在缓存里，且无法自愈）。
	///
	/// 两段式语义（调用方看不到半完成状态）：
	/// - 写回失败：磁盘上一个 blob 都不删，记 warn 并返回 `Err`（命令等于没执行，
	///   直接重试即可）；
	/// - 写回成功但删盘失败：返回 `Err`，此时状态是安全侧（`present=0` 但部分
	///   blob 还在），由下一次 `clear_cache` / GC / 启动对账收敛。
	pub fn clear_cache(&self) -> anyhow::Result<()> {
		// 1) 先写回“内容已不在缓存里”。失败时**不碰磁盘**：宁可这次什么都没做，
		//    也不要留下 present=1 却没有任何 blob 的行。
		// t19：写连接只在 `cb-store` 线程里，经命令面（`run_write`）执行。
		if let Err(error) = self
			.inner
			.store()
			.run_write(crate::store::Store::mark_all_cache_missing)
		{
			self.inner.log_sink().log_warn(
				"Cache",
				&format!(
					"clear_cache skipped: cannot write back present=0/durable=0 for cache rows: {error:#}"
				),
				Some(&format!(
					"清空缓存已跳过：无法写回 present=0/durable=0（一个 blob 都没删，可直接重试）: {error:#}"
				)),
			);
			return Err(error);
		}
		// 2) 写回成功后才删磁盘内容。这里失败只留下“present=0 但 blob 还在”，
		//    属于安全侧（不破坏不变量），记 warn 后把错误交给调用方。
		if let Err(error) = self.inner.cas().clear_all() {
			self.inner.log_sink().log_warn(
				"Cache",
				&format!(
					"clear_cache wrote back present=0 but failed to remove cached files: {error:#}"
				),
				Some(&format!(
					"清空缓存已写回 present=0，但删除缓存文件失败（安全侧：present=0 而 blob 仍在，等待下次清理）: {error:#}"
				)),
			);
			return Err(error);
		}
		Ok(())
	}

	/// 把本机数据单向导出为一个备份目录（**没有恢复/导入实现**）。
	///
	/// 目录结构：
	/// ```text
	/// <dest>/
	///   core.db          -- 通过 SQLite `VACUUM INTO` 生成的一致性在线快照
	///   logs.db          -- 同上
	///   manifest.json    -- 格式/schema/版本/行数/尺寸
	///   cache/blobs/...  -- 仅 include_content=true 时复制（CAS 对象）
	///   cache/files/...  -- 仅 include_content=true 时复制（物化视图）
	///   cache/downloads/ -- 仅 include_content=true 时复制（下载视图）
	/// ```
	///
	/// 原子性：所有内容先写进同级 `<dest>.partial`，全部成功后才 `rename` 为
	/// `<dest>`；任何一步失败都会删除 partial，因此不会留下“半个备份”。
	///
	/// `include_content=false` 只备份元数据与日志（快）；`true` 会复制 CAS，可能
	/// 耗时较长。`cache/tmp` 永远不复制（那是未完成传输的临时文件）。
	pub fn export_backup(
		&self,
		dest_dir: &Path,
		include_content: bool,
	) -> anyhow::Result<BackupInfo> {
		if self.inner.is_shutting_down() {
			anyhow::bail!("core already shutdown");
		}
		if dest_dir.as_os_str().is_empty() {
			anyhow::bail!("backup destination must not be empty");
		}

		// 用 `<dest>.partial` 作为同级临时目录；file_name() 会忽略末尾分隔符。
		let file_name = dest_dir.file_name().ok_or_else(|| {
			anyhow::anyhow!(
				"backup destination has no file name: {}",
				dest_dir.display()
			)
		})?;
		let partial_dir =
			dest_dir.with_file_name(format!("{}.partial", file_name.to_string_lossy()));

		// 1) 预检：目标必须不存在，或是一个空目录。非空目录一律拒绝（不覆盖用户数据）。
		match std::fs::symlink_metadata(dest_dir) {
			Ok(meta) => {
				if !meta.file_type().is_dir() {
					anyhow::bail!(
						"backup destination exists and is not a directory: {}",
						dest_dir.display()
					);
				}
				let mut entries = std::fs::read_dir(dest_dir).map_err(|error| {
					anyhow::Error::new(error).context(format!(
						"failed to inspect backup destination: {}",
						dest_dir.display()
					))
				})?;
				if entries.next().transpose()?.is_some() {
					anyhow::bail!("backup destination is not empty: {}", dest_dir.display());
				}
			}
			Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
			Err(error) => {
				return Err(anyhow::Error::new(error).context(format!(
					"failed to inspect backup destination: {}",
					dest_dir.display()
				)));
			}
		}

		// 2) 清理上次中断可能残留的 partial；父目录按需创建（不提前创建 dest 本身）。
		remove_path_if_exists(&partial_dir)?;
		if let Some(parent) = dest_dir
			.parent()
			.filter(|parent| !parent.as_os_str().is_empty())
		{
			std::fs::create_dir_all(parent).map_err(|error| {
				anyhow::Error::new(error).context(format!(
					"failed to create backup parent: {}",
					parent.display()
				))
			})?;
		}
		std::fs::create_dir_all(&partial_dir).map_err(|error| {
			anyhow::Error::new(error).context(format!(
				"failed to create partial backup directory: {}",
				partial_dir.display()
			))
		})?;

		// 3) 在 partial 里生成内容；失败时删除 partial。
		let result = self.export_backup_into(dest_dir, &partial_dir, include_content);
		if result.is_err() {
			let _ = std::fs::remove_dir_all(&partial_dir);
			return result;
		}

		// 4) 发布：目标若存在只可能是空目录，先移除再 rename（Windows 上 rename
		//    不能覆盖已存在的目录）。此时 dest 里没有任何用户数据，移除是安全的。
		match std::fs::remove_dir(dest_dir) {
			Ok(()) => {}
			Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
			Err(error) => {
				let _ = std::fs::remove_dir_all(&partial_dir);
				return Err(anyhow::Error::new(error).context(format!(
					"failed to publish backup at {}",
					dest_dir.display()
				)));
			}
		}
		if let Err(error) = std::fs::rename(&partial_dir, dest_dir) {
			let _ = std::fs::remove_dir_all(&partial_dir);
			return Err(anyhow::Error::new(error).context(format!(
				"failed to publish backup at {}",
				dest_dir.display()
			)));
		}

		result
	}

	/// `export_backup` 的实际写入阶段（目标仍是 `<dest>.partial`）。
	fn export_backup_into(
		&self,
		dest_dir: &Path,
		partial_dir: &Path,
		include_content: bool,
	) -> anyhow::Result<BackupInfo> {
		let created_at_ms = now_ms();
		let core_db_path = partial_dir.join("core.db");
		let logs_db_path = partial_dir.join("logs.db");

		// core.db：先 VACUUM INTO，再在同一临界区（`cb-store` 写线程的
		// `run_write`）采集行数，保证快照与计数一致。
		let core_db_for_snapshot = core_db_path.clone();
		let (items, history, content_cache, trusted_peers, peer_rules) =
			self.inner.store().run_write(move |store| {
				store.vacuum_into(&core_db_for_snapshot)?;
				Ok((
					store.count_table_rows("items")?,
					store.count_table_rows("history")?,
					store.count_table_rows("content_cache")?,
					store.count_table_rows("trusted_peers")?,
					store.count_table_rows("peer_rules")?,
				))
			})?;
		let core_db_bytes = file_len(&core_db_path)?;

		// logs.db：独立连接；完成后才释放日志锁。
		let logs = {
			let log_store = self.inner.log_store().lock().unwrap();
			vacuum_into_connection(&log_store.conn, &logs_db_path)?;
			count_table_rows_on(&log_store.conn, "logs")?
		};
		let logs_db_bytes = file_len(&logs_db_path)?;

		// 可选：复制 CAS 目录（不含 cache/tmp）。
		let content_bytes = if include_content {
			self.copy_backup_content(partial_dir)?
		} else {
			0
		};

		// 测试注入点：验证“快照已写入但后续步骤失败”时 partial 会被完整清理。
		#[cfg(test)]
		if export_test_hooks::fail_after_snapshot() {
			anyhow::bail!("injected backup failure (test-only)");
		}

		let manifest = BackupManifest {
			format: BACKUP_FORMAT.to_string(),
			schema_version: crate::store::SCHEMA_VERSION,
			app_version: env!("CARGO_PKG_VERSION").to_string(),
			created_at_ms,
			include_content,
			counts: BackupCounts {
				items,
				history,
				content_cache,
				trusted_peers,
				peer_rules,
				logs,
			},
			sizes: BackupSizes {
				core_db_bytes,
				logs_db_bytes,
				content_bytes,
				total_bytes: core_db_bytes
					.saturating_add(logs_db_bytes)
					.saturating_add(content_bytes),
			},
		};
		let manifest_json = serde_json::to_vec_pretty(&manifest)?;
		std::fs::write(partial_dir.join("manifest.json"), manifest_json)
			.map_err(|error| anyhow::Error::new(error).context("failed to write manifest.json"))?;

		Ok(BackupInfo {
			dest: dest_dir.to_path_buf(),
			core_db_bytes,
			logs_db_bytes,
			content_bytes,
			items,
			history,
			created_at_ms,
		})
	}

	/// 把 `cache/{blobs,files,downloads}` 复制到备份目录；缺失的目录直接跳过。
	///
	/// 并发 GC 可能在遍历途中删掉某个 blob：`NotFound` 视为“该文件已不存在”，
	/// 跳过而不让整个备份失败；其它 IO 错误仍然向上传播并触发 partial 清理。
	fn copy_backup_content(&self, partial_dir: &Path) -> anyhow::Result<u64> {
		let cache_src = self.inner.cas().cache_dir();
		let cache_dst = partial_dir.join("cache");
		let mut content_bytes = 0_u64;
		for name in ["blobs", "files", "downloads"] {
			let src = cache_src.join(name);
			match std::fs::symlink_metadata(&src) {
				Ok(meta) => {
					if !meta.file_type().is_dir() {
						anyhow::bail!("cache content path is not a directory: {}", src.display());
					}
					let copied = copy_tree(&src, &cache_dst.join(name))?;
					content_bytes = content_bytes.saturating_add(copied);
				}
				Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
				Err(error) => {
					return Err(anyhow::Error::new(error).context(format!(
						"failed to inspect cache content directory: {}",
						src.display()
					)));
				}
			}
		}
		Ok(content_bytes)
	}

	/**
	 * 设置单个设备的共享策略。
	 *
	 * @param peer_id 对端设备 ID
	 * @param share_to 是否允许向该设备发送（None 表示不修改）
	 * @param accept_from 是否允许接收该设备的数据（None 表示不修改）
	 */
	/// 清除设备指纹（用于重新配对，解决 TLS_PIN_MISMATCH 问题）
	pub fn clear_peer_fingerprint(&self, peer_id: &str) -> anyhow::Result<()> {
		if self.inner.is_shutting_down() {
			anyhow::bail!("core already shutdown");
		}

		let account_uid = self.inner.config().account_uid.clone();
		let device_id = peer_id.to_string();
		// t19：删除指纹是写操作，经 `cb-store` 命令面执行（同一临界区）。
		self.inner
			.store()
			.run_write(move |store| store.delete_peer_fingerprint(&account_uid, &device_id))?;

		// t44：原 `peer_fingerprint_cleared` 事件已删除 —— 它不在 §4.5.6 的事件表里，
		// 全仓（Rust/FFI/C#/Kotlin/Swift）无任何消费者，且是手拼 JSON 的旧 producer（G10）。
		// 需要通知外壳时由 §4.5.6 的类型化 `CoreEvent` 承担（event-owner）。
		Ok(())
	}

	/// 清除本地证书（用于重新生成证书，需要重新配对所有设备）
	pub fn clear_local_cert(&self) -> anyhow::Result<()> {
		if self.inner.is_shutting_down() {
			anyhow::bail!("core already shutdown");
		}

		let data_dir = &self.inner.config().data_dir;
		crate::transport::cert::clear_local_cert(data_dir)?;

		// t44：原 `local_cert_cleared` 事件同 `peer_fingerprint_cleared` 一并删除（无消费者、非 §4.5.6 事件）。
		Ok(())
	}

	pub fn set_peer_policy(
		&self,
		peer_id: &str,
		share_to: Option<bool>,
		accept_from: Option<bool>,
	) -> anyhow::Result<()> {
		if self.inner.is_shutting_down() {
			anyhow::bail!("core already shutdown");
		}

		let now = now_ms();
		let account_uid = self.inner.config().account_uid.clone();
		let device_id = peer_id.to_string();

		// 获取或创建规则 + 更新 + 保存，全部在 `cb-store` 写线程的同一临界区完成
		// （t19：写连接不再跨线程共享锁）。
		let (share_to_peer, accept_from_peer) = self.inner.store().run_write(move |store| {
			let mut rule = store.get_or_create_peer_rule(&account_uid, &device_id, now)?;
			if let Some(st) = share_to {
				rule.share_to_peer = st;
			}
			if let Some(af) = accept_from {
				rule.accept_from_peer = af;
			}
			rule.updated_at_ms = now;
			store.upsert_peer_rule(&rule)?;
			Ok((rule.share_to_peer, rule.accept_from_peer))
		})?;

		// 触发 peer_changed 事件通知外壳（DB 临界区已结束）
		let event = serde_json::json!({
			"type": "peer_changed",
			"device_id": peer_id,
			"share_to_peer": share_to_peer,
			"accept_from_peer": accept_from_peer,
		});
		self.inner.emit(event.to_string());

		Ok(())
	}

	/// M3: 取消传输
	pub fn cancel_transfer(&self, transfer_id: &str) {
		if let Some(net_tx) = &self.inner.net() {
			let _ = net_tx.try_send(NetCmd::CancelTransfer {
				transfer_id: transfer_id.to_string(),
			});
		}
	}

	/// 本地删除：软删除 + （**无其它存活引用时**）从 CAS 移除 blob + 发出 item_deleted 事件
	pub fn delete_item_local(&self, item_id: &str) -> anyhow::Result<()> {
		if self.inner.is_shutting_down() {
			anyhow::bail!("core already shutdown");
		}
		let account_uid = self.inner.config().account_uid.clone();
		let item_id_owned = item_id.to_string();
		// CF1：软删的时间戳同时写进变更日志（`history_changes.changed_at_ms`）。
		let now = now_ms();
		// t19：软删除 + 读取 sha 在同一写临界区内完成。
		// B5/D1（F8 同款守卫）：blob 只有在“除本条之外没有存活条目引用同一 sha”
		// 时才可以删。旧实现无条件 `remove_blob`：两条 item 共享同一份内容
		// （复制同一段文本/图片两次、或 FileList 子文件被别的条目引用）时，
		// 删掉任意一条就会把另一条的 blob 一起抹掉，另一条变成“元数据在、
		// 内容已丢”。共享引用判定必须和软删除在同一份最新状态上完成，所以
		// 放进同一个写临界区（与远程 `ItemDelete` 路径 session/control.rs 一致）。
		let (sha256_opt, remove_blob) = self.inner.store().run_write(move |store| {
			store.soft_delete_item(&account_uid, &item_id_owned, now)?;
			let sha256 = store.get_item_sha256(&item_id_owned)?;
			let remove_blob = match sha256.as_deref() {
				Some(sha) if !sha.is_empty() => {
					!store.has_other_live_content_reference(sha, &item_id_owned)?
				}
				_ => false,
			};
			Ok((sha256, remove_blob))
		})?;
		if let Some(sha) = &sha256_opt {
			if remove_blob {
				// B8 / §4.5.1：**先**写回 `present=0`，写回成功才删 blob（与远程
				// `ItemDelete` 共用 `delete_cache_entry_missing_first`）。顺序不可交换：
				// 旧实现先删 blob，写回失败就留下 `present=1` 但内容已丢的行。
				// 写回失败时**不删 blob**（blob 与 present 保持一致），下次删除/GC 重试。
				if let Err(error) = crate::api::core::maintenance::delete_cache_entry_missing_first(
					self.inner.store(),
					self.inner.cas(),
					sha,
				) {
					self.inner.log_sink().log_warn(
						"Store",
						&format!(
							"ItemDelete skipped blob removal: cache write-back failed: item_id={item_id}, sha256={sha}, error={error:#}"
						),
						Some(&format!(
							"跳过删除 blob：缓存写回失败（blob 与 present 保持一致，等待下次删除/GC 重试）: 项目ID={item_id}，SHA256={sha}，错误={error:#}"
						)),
					);
				}
			} else {
				// 共享内容：只软删本条，保留 blob 与 present=1（另一条仍要能读）。
				self.inner.log_sink().log_debug(
					"Store",
					&format!(
						"ItemDelete kept shared blob: item_id={item_id}, sha256={sha} is still referenced by another live item"
					),
					Some(&format!(
						"保留共享 blob：项目ID={item_id}，SHA256={sha} 仍被其他未删除项目引用"
					)),
				);
			}
		}
		let evt = serde_json::json!({
			"type": "ITEM_DELETED",
			"item_id": item_id,
		});
		self.inner.emit(evt.to_string());
		Ok(())
	}

	/// 全局删除：与本地删除相同，并广播给所有连接的设备
	pub fn delete_item_global(&self, item_id: &str) -> anyhow::Result<()> {
		self.delete_item_local(item_id)?;
		if let Some(tx) = &self.inner.net() {
			let _ = tx.try_send(NetCmd::BroadcastDelete {
				item_id: item_id.to_string(),
			});
		}
		Ok(())
	}
}
