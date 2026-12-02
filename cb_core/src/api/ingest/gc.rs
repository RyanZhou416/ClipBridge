// cb_core/src/api/ingest/gc.rs
//
// 从 `api/ingest.rs` 原样搬来（纯移动，零行为变更）：`Core::run_gc` —— 历史行数
// 保留与 CAS 容量上限的维护窗口（`"Startup"` 无条件做一次完整的 CAS 账实核算）。

use super::super::*;

impl Core {
	/// 执行一次 GC：历史记录条数 + CAS 缓存容量。
	///
	/// `reason` 用于区分启动阶段：`"Startup"` 无条件做一次完整的 CAS 账实核算；
	/// 其他调用先查 SQL 账面估算，只有接近上限（≥ 90%）才遍历缓存目录。
	///
	/// 这样每次剪贴板摄入都不再为整个缓存目录付出 O(文件数) 的
	/// `total_size_bytes()` 成本，同时容量上限依然生效：SQL 估算只决定“要不要
	/// 做昂贵核算”，真实字节数仍由按 inode 去重硬链接的整树遍历决定。
	pub fn run_gc(&self, reason: &str) -> anyhow::Result<()> {
		if self.inner.is_shutting_down() {
			anyhow::bail!("core already shutdown");
		}

		let now = now_ms();

		// 1) History GC（F12）
		//
		// 旧的“只置 is_deleted=1”不会释放任何行：长期运行后 `history` 仍然无限增长。
		// 现在维护路径做两件事：
		// - 硬删除：只保留每个账号最新的 `history_retention_rows` 行（默认 10_000）；
		// - 软删除：保留原有 `gc_history_max_items` 的可见性上限（正常配置下
		//   retention 更小，这里通常已经是 no-op）。
		// 只做一次 COUNT(*)——维护路径每次 ingest 的查询成本恒定，不随行数增长。
		let account_uid = self.inner.config().account_uid.clone();
		let retention_rows = self.inner.history_retention_rows();
		let max_history = self.inner.config().app_config.gc_history_max_items;
		let mut purged_rows = 0_i64;
		let mut purged_from: i64 = 0;
		if retention_rows > 0 || max_history > 0 {
			let acct_for_total = account_uid.clone();
			let total = self
				.inner
				.store()
				.run_write(move |store| store.history_total_count_for_account(&acct_for_total))?;
			if retention_rows > 0 && total > retention_rows {
				let excess = total - retention_rows;
				let acct_for_purge = account_uid.clone();
				purged_rows = self.inner.store().run_write(move |store| {
					store.purge_history_oldest_excess(&acct_for_purge, excess, now)
				})?;
				purged_from = total;
			}
			// 软删除（用户可见的历史上限）仍保留原语义：按总行数判断是否超过
			// `gc_history_max_items`，再保留最新 N 行。默认 retention(10_000) <
			// max_history(50_000)，因此这条分支通常已是 no-op。
			if max_history > 0 && total > max_history {
				let acct_for_soft = account_uid.clone();
				self.inner.store().run_write(move |store| {
					store.soft_delete_history_keep_latest(&acct_for_soft, max_history, now)
				})?;
			}
		}
		if purged_rows > 0 {
			// 只记录计数，不记录任何历史内容。
			self.inner.log_sink().log_info(
				"GC",
				&format!(
					"History retention ({reason}): hard-deleted {purged_rows} row(s) beyond the newest \
                     {retention_rows} per account (was {purged_from} rows)"
				),
				Some(&format!(
					"历史保留（{reason}）：按每账号最新 {retention_rows} 条硬删除 {purged_rows} 行（原 {purged_from} 行）"
				)),
			);
		}

		// 2) Cache GC（LRU）
		let max_cas = self.inner.config().app_config.gc_cas_max_bytes;
		// P3：本轮是否真的驱逐了 CAS blob（决定要不要做一次有界的空间回收）。
		let mut cache_evicted = false;
		if max_cas > 0 {
			// 廉价预检：`SELECT SUM(total_bytes) FROM content_cache WHERE present=1`
			// 走 idx_cache_size(present,total_bytes) 索引，不打开任何文件。它只是
			// “是否值得做整树核算”的触发器，不是权威值：
			// - 真实占用始终由 total_size_bytes() 的整树遍历（blobs/files/downloads，
			//   按 inode 去重硬链接）在真正需要核算时决定；
			// - 启动阶段无条件完整核算，同时兜底修复账实漂移；
			// - 非启动路径只有账面估算达到上限的 90% 才完整核算。
			// 漂移取舍：若 present=1 的行在磁盘上已丢失，估算偏高（多触发遍历，
			// 方向安全）；若磁盘上有 content_cache 未记录的残留（present=0 的历史
			// 行、孤儿 blob、无法追踪的复制视图），估算偏低，可能在本轮少触发一次
			// 遍历。后者由启动对账 reconcile_cache_presence + 启动 GC 的完整遍历兜底。
			let do_full_accounting = if reason == "Startup" {
				true
			} else {
				let estimate = self
					.inner
					.store()
					.run_write(|store| store.sum_present_bytes())?;
				// 留 10% 安全余量：低于上限的 90% 时不遍历磁盘。
				estimate >= max_cas - max_cas / GC_CAS_ACCOUNT_TRIGGER_DIVISOR
			};

			if do_full_accounting {
				#[cfg(test)]
				self.inner
					.gc_cas_full_walks()
					.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

				// 权威值：真实占用 = blobs + files/ 视图 + downloads/ 视图（按 inode
				// 去重，硬链接共享的 inode 只计一次）。
				let mut cur = self.inner.cas().total_size_bytes()?;
				while cur > max_cas {
					let mut cands = self
						.inner
						.store()
						.run_write(|store| store.select_lru_present(1))?;
					let Some((sha, _bytes)) = cands.pop() else {
						break;
					};
					// remove_blob 先删引用同一 inode 的 files/downloads 视图硬链接，
					// 再删 blob 本身；它返回的 `i64` 是该 blob 文件的字节数，也就是
					// 这个 inode 在所有链接消失时真正释放的字节数。因此可以直接从
					// `cur` 扣减，无需再走一次整树遍历。
					// 已知不足（只会让统计偏保守）：无法追踪的“复制回退”视图
					// （非硬链接）被删掉时释放的字节不含在返回值里，于是 `cur` 只会
					// 偏高、不会偏低 —— 最坏情况是多驱逐一点，而不会在真实占用仍超限
					// 时误判为“已够小”。
					// 删除报错（如 Windows 上视图被占用）时本轮直接放弃：不做第二次
					// 整树重算，下一次完整核算（启动或再次接近上限）会重新核准。
					//
					// B5/D2（§4.5.1 不变量「present=1 ⇒ blob 存在」）：**先**写回
					// `present=0`，**再**删 blob。旧顺序是“先删 blob、再写回”：写回
					// 失败就留下 `present=1` 但 blob 已不存在的行——账实相反，读路径
					// 会认为内容仍在缓存里，而且没有任何后续维护能把它改回来。交换
					// 之后失败方向变成安全侧：`present=0` 但 blob 还在，不破坏不变量
					// （代价只是那份 blob 继续占空间，直到 `clear_cache` / 引用清理）。
					self.inner.store().mark_cache_missing(sha.clone(), now)?;
					let Ok(freed) = self.inner.cas().remove_blob(&sha) else {
						break;
					};
					cache_evicted = true;
					if freed <= 0 {
						// 账实漂移：blob 已不存在（或为空），没有可扣减的字节。
						// 不猜、不重算，交给下一次完整核算。
						break;
					}
					cur = cur.saturating_sub(freed);
				}
			}
		}

		// 3) P3 空间回收（有界）。
		//
		// 只在真正会产生孤儿行/空闲页的维护窗口执行：启动、历史硬删除、CAS 驱逐。
		// 普通 `AfterIngest` 不扫描 items（否则每次 ingest 都多一次全表维护）；
		// 周期兜底由后台维护线程（`run_history_retention`）每 60 s 执行一次。
		if reason == "Startup" || purged_rows > 0 || cache_evicted {
			let counts = self.inner.store().run_write(bounded_space_reclamation)?;
			log_space_reclamation(self.inner.log_sink(), reason, counts);
		}
		Ok(())
	}
}
