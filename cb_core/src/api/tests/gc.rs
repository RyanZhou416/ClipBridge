use super::common::*;

use crate::model::{ItemContent, ItemKind, ItemMeta, ItemPreview};

fn gc_text_meta(i: i64) -> ItemMeta {
	ItemMeta {
		ty: "ItemMeta".to_string(),
		item_id: format!("item-gc-{i:03}"),
		kind: ItemKind::Text,
		created_ts_ms: i,
		source_device_id: "peer-a".to_string(),
		source_device_name: None,
		size_bytes: 8,
		preview: ItemPreview {
			text: Some(format!("row {i}")),
			..Default::default()
		},
		content: ItemContent {
			mime: "text/plain".to_string(),
			sha256: format!("sha-gc-{i:03}"),
			total_bytes: 8,
		},
		files: Vec::new(),
		expires_ts_ms: None,
	}
}

#[test]
fn gc_evicts_lru_when_over_cap() {
	// cap = 50 bytes
	let (core, _dirs) = mk_core("gc", 1_000_000, 50);
	// 本用例的前提是“每次 ingest 都会跑一次 AfterIngest GC”（旧行为）。
	// t1 之后隐式 GC 默认按 1 s 节流，这里把间隔显式关成 0，让断言与节流解耦。
	core.probe_set_gc_after_ingest_interval_ms(0);

	let ts1 = crate::util::now_ms();
	let b1 = vec![1u8; 40];
	let sha1 = crate::util::sha256_hex(&b1);

	let _ = core
		.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Image {
			bytes: b1,
			mime: "image/png".to_string(),
			ts_ms: ts1,
		})
		.unwrap();

	let ts2 = ts1 + 1;
	let b2 = vec![2u8; 40];
	let sha2 = crate::util::sha256_hex(&b2);

	let _ = core
		.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Image {
			bytes: b2,
			mime: "image/png".to_string(),
			ts_ms: ts2,
		})
		.unwrap();

	// ingest 第二个后会触发 AfterIngest GC（你的 apply_ingest 里会 run_gc）:contentReference[oaicite:4]{index=4}
	// cap=50，总量=80，应该踢掉 LRU（第一个）
	assert!(!core.inner.cas().blob_exists(&sha1));
	assert!(core.inner.cas().blob_exists(&sha2));

	let (p1, p2) = core
		.inner
		.store()
		.run_write(move |store| {
			Ok::<_, anyhow::Error>((
				store.get_cache_present(&sha1).unwrap_or(false),
				store.get_cache_present(&sha2).unwrap_or(false),
			))
		})
		.unwrap();

	assert!(!p1);
	assert!(p2);
}

/// P3：历史行被硬删除（保留策略）之后，`run_gc` 的有界空间回收必须删掉
/// 变成孤儿的 items 与无引用的 content_cache 行，同时保留仍有 history 引用的行。
#[test]
fn run_gc_reclaims_orphans_after_history_hard_delete() {
	let (core, _dirs) = mk_core("gc-space-reclaim", 50_000, 1_i64 << 40);
	let store = core.inner.store();

	store
		.run_write(move |guard| {
			for i in 0..20 {
				guard.insert_remote_item("acct-uid-1", &gc_text_meta(i), i)?;
			}
			// 模拟历史保留：硬删除最旧的 15 行 history（items 暂成孤儿）。
			assert_eq!(guard.purge_history_oldest_excess("acct-uid-1", 15, 20)?, 15);
			Ok(())
		})
		.unwrap();
	let count = |sql: &str| -> i64 {
		let sql = sql.to_string();
		store
			.run_write(move |guard| {
				guard
					.conn
					.query_row(&sql, [], |r| r.get::<_, i64>(0))
					.map_err(anyhow::Error::from)
			})
			.unwrap()
	};
	assert_eq!(count("SELECT COUNT(*) FROM items"), 20);

	// 启动路径（reason == "Startup"）触发有界空间回收；生产环境由启动 /
	// 历史硬删除 / CAS 驱逐触发，周期兜底在后台维护线程。
	core.run_gc("Startup").unwrap();

	assert_eq!(
		count("SELECT COUNT(*) FROM items"),
		5,
		"只保留仍有 history 行引用的 5 条 items"
	);
	assert_eq!(
		count("SELECT COUNT(*) FROM content_cache"),
		5,
		"孤儿 items 的 present=0 cache 行必须一并回收"
	);
	// 存活历史仍可读（读路径走只读连接池）。
	let visible = core.list_history(100).unwrap();
	assert_eq!(visible.len(), 5, "存活历史不得被空间回收误删");

	core.shutdown();
}

// ============================================================================
// t1（ingest 性能）：`AfterIngest` 隐式 GC 的时间节流
// ============================================================================

fn ingest_probe_text(core: &crate::api::Core, tag: &str, i: i64) {
	core.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Text {
		text_utf8: format!("{tag} {i:02}"),
		ts_ms: crate::util::now_ms() + i,
	})
	.expect("ingest must succeed");
}

/// 1 s 窗口内连续 10 次 ingest 只该跑 1 次隐式 GC（**首次必须立即跑**，不能把第一次
/// 也饿掉；极慢机器上跨过一个 1 s 边界最多 2 次，但绝不允许“每次都跑”= 10）。
#[test]
fn after_ingest_gc_is_throttled_within_the_interval() {
	let (core, _dirs) = mk_core("gc-after-ingest-throttled", 50_000, 1_i64 << 40);
	// 钉死默认间隔：排障用的 `CB_GC_AFTER_INGEST_MIN_INTERVAL_MS=0` 会破坏本用例前提。
	core.probe_set_gc_after_ingest_interval_ms(
		crate::runtime::budget::GC_AFTER_INGEST_MIN_INTERVAL_MS,
	);

	let before = core.probe_gc_run_count();
	for i in 0..10_i64 {
		ingest_probe_text(&core, "throttled", i);
	}
	let runs = core.probe_gc_run_count() - before;
	assert!(
		(1..=2).contains(&runs),
		"1 s 窗口内 10 次 ingest 只该跑 1 次 AfterIngest GC（最坏 2），实际 {runs}"
	);

	core.shutdown();
}

/// `0` = 不节流（排障 / 旧行为）：10 次 ingest 必须跑 10 次 GC。
#[test]
fn after_ingest_gc_runs_on_every_ingest_when_interval_is_zero() {
	let (core, _dirs) = mk_core("gc-after-ingest-unthrottled", 50_000, 1_i64 << 40);
	core.probe_set_gc_after_ingest_interval_ms(0);

	let before = core.probe_gc_run_count();
	for i in 0..10_i64 {
		ingest_probe_text(&core, "unthrottled", i);
	}
	assert_eq!(
		core.probe_gc_run_count() - before,
		10,
		"interval=0 时每次 ingest 都必须跑 AfterIngest GC"
	);

	core.shutdown();
}

/// 节流**只**作用于 `AfterIngest` 隐式触发点：显式 `run_gc("Manual")` 不看间隔，
/// 随时都能真正跑（这里用“超限必须驱逐”证明它做了实事），且不计入隐式计数。
#[test]
fn explicit_run_gc_is_not_throttled() {
	// cap = 50 B：显式 GC 一旦真跑就会驱逐 LRU。
	let (core, _dirs) = mk_core("gc-after-ingest-explicit", 50_000, 50);
	// 1 小时窗口：除第一次 ingest 外，隐式 GC 全部被跳过。
	core.probe_set_gc_after_ingest_interval_ms(3_600_000);

	let now = crate::util::now_ms();
	let b1 = vec![1u8; 40];
	let sha1 = crate::util::sha256_hex(&b1);
	core.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Image {
		bytes: b1,
		mime: "image/png".to_string(),
		ts_ms: now,
	})
	.expect("first ingest must succeed");
	let after_first = core.probe_gc_run_count();
	assert_eq!(after_first, 1, "第一次 ingest 必须立即跑一次隐式 GC");

	let b2 = vec![2u8; 40];
	let sha2 = crate::util::sha256_hex(&b2);
	core.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Image {
		bytes: b2,
		mime: "image/png".to_string(),
		ts_ms: now + 1,
	})
	.expect("second ingest must succeed");
	assert_eq!(
		core.probe_gc_run_count(),
		after_first,
		"窗口内的第二次 ingest 必须被节流跳过"
	);
	assert!(
		core.inner.cas().blob_exists(&sha1),
		"隐式 GC 被节流挡住时（账面 80 B > cap 50 B）不该发生驱逐"
	);

	// 显式调用不受节流约束：同一窗口内也必须真的跑完整核算。
	core.run_gc("Manual").expect("explicit run_gc must succeed");
	assert!(
		!core.inner.cas().blob_exists(&sha1),
		"显式 run_gc 必须照常做完整核算并驱逐 LRU"
	);
	assert!(core.inner.cas().blob_exists(&sha2));
	assert_eq!(
		core.probe_gc_run_count(),
		after_first,
		"显式 run_gc 不计入 AfterIngest 的 runs 计数"
	);

	core.shutdown();
}

// ============================================================================
// B5：共享 blob 守卫（D1）与 GC 写回顺序（D2）
// ============================================================================

/// 指向同一份内容的文本元数据（两条 item 共享同一个 `sha256`）。
/// `total_bytes` 同时决定 `content_cache` 的账面字节数（GC 的廉价预检读它）。
fn shared_text_meta(item_id: &str, sha256: &str, created_ts_ms: i64, total_bytes: i64) -> ItemMeta {
	ItemMeta {
		ty: "ItemMeta".to_string(),
		item_id: item_id.to_string(),
		kind: ItemKind::Text,
		created_ts_ms,
		source_device_id: "peer-a".to_string(),
		source_device_name: None,
		size_bytes: total_bytes,
		preview: ItemPreview {
			text: Some(item_id.to_string()),
			..Default::default()
		},
		content: ItemContent {
			mime: "text/plain".to_string(),
			sha256: sha256.to_string(),
			total_bytes,
		},
		files: Vec::new(),
		expires_ts_ms: None,
	}
}

/// 读取 `content_cache.present`（账实标记）。
fn cache_present(core: &crate::api::Core, sha: &str) -> bool {
	let sha = sha.to_string();
	core.inner
		.store()
		.run_write(move |store| store.get_cache_present(&sha))
		.expect("read content_cache.present")
}

/// 读取 `content_cache.durable`（“blob 已落盘”标记；present=0 时必须为 0）。
fn cache_durable(core: &crate::api::Core, sha: &str) -> bool {
	let sha = sha.to_string();
	core.inner
		.store()
		.run_write(move |store| store.get_cache_durable(&sha))
		.expect("read content_cache.durable")
}

/// B5/D1（P0 回归）：本地删除必须和远程 `ItemDelete` 一样查共享引用。
///
/// 旧实现软删后**无条件** `remove_blob`：两条 item 共享同一份内容时，删掉任意一条
/// 就会把另一条还在用的 blob 一起抹掉（另一条变成“元数据在、内容已丢”，
/// `present` 也被清零）。修复后只有“除本条外没有存活引用”时才删。
#[test]
fn delete_item_local_keeps_blob_shared_by_another_live_item() {
	let (core, _dirs) = mk_core("delete-shared-blob", 50_000, 1_i64 << 40);
	let ts = crate::util::now_ms();
	let sha = core
		.inner
		.cas()
		.put_blob(b"shared payload")
		.expect("blob must be written");
	let (sha_for_a, sha_for_b, sha_for_cache) = (sha.clone(), sha.clone(), sha.clone());
	core.inner
		.store()
		.run_write(move |store| {
			store.insert_remote_item(
				"acct-uid-1",
				&shared_text_meta("item-a", &sha_for_a, ts, 8),
				ts,
			)?;
			store.insert_remote_item(
				"acct-uid-1",
				&shared_text_meta("item-b", &sha_for_b, ts + 1, 8),
				ts + 1,
			)?;
			store.mark_cache_present(&sha_for_cache, ts)?;
			Ok(())
		})
		.expect("seed two items sharing one blob");
	assert!(core.inner.cas().blob_exists(&sha), "前置：blob 必须存在");
	assert!(cache_present(&core, &sha), "前置：present 必须为 1");

	// 1) 删 item-a：item-b 仍存活 → blob 与 present 都要保留。
	core.delete_item_local("item-a").expect("delete item-a");
	assert!(
		core.inner.cas().blob_exists(&sha),
		"共享 blob 不得被删：item-b 仍引用同一 sha（旧实现会把它一起删掉）"
	);
	assert!(
		cache_present(&core, &sha),
		"共享 blob 的 present 必须保持 1（否则 item-b 变成“有元数据、无内容”）"
	);

	// 2) 删 item-b：此时已无其他存活引用 → blob 与 present 一起清掉。
	core.delete_item_local("item-b").expect("delete item-b");
	assert!(
		!core.inner.cas().blob_exists(&sha),
		"最后一个引用被删后 blob 必须清理（守卫不能变成“永不删除”）"
	);
	assert!(!cache_present(&core, &sha), "blob 删掉后 present 必须归 0");

	core.shutdown();
}

/// B5/D2（回归）：GC 必须先写回 `present=0`，再删 blob（§4.5.1 不变量）。
///
/// 故障注入：在 blob 路径上放一个**目录**（内含一个文件），`remove_blob` 必然失败
/// （Windows 取不到目录的文件身份、Unix 上 `remove_file` 对目录返回 `EISDIR`）。
/// 旧顺序“先删 blob、再写回”在删 blob 失败时直接 `break`，`present` 会停在 1 ——
/// 正是被禁止的状态（present=1 但 blob 不存在）。新顺序下写回已经发生，
/// 失败方向变成安全侧（present=0、blob 仍在），不破坏不变量。
#[test]
fn run_gc_marks_cache_missing_before_removing_blob() {
	// cap = 20 B，账面 40 B：一次显式 GC 就会进入驱逐循环。
	let (core, _dirs) = mk_core("gc-write-order", 50_000, 20);
	let ts = crate::util::now_ms();
	// 合法 64 hex（`Sha256Hex` 校验通过）；不写真实 blob，用目录占住该路径。
	let sha = "0123456789abcdef".repeat(4);
	let blob_path = core.inner.cas().blob_path(&sha).expect("valid sha256");
	std::fs::create_dir_all(&blob_path).expect("occupy the blob path with a directory");
	std::fs::write(blob_path.join("payload.bin"), [7_u8; 40]).expect("write payload");
	let (sha_for_meta, sha_for_cache) = (sha.clone(), sha.clone());
	core.inner
		.store()
		.run_write(move |store| {
			// 账面 40 B（> cap 的 90% 阈值），让显式 GC 走完整核算并进入驱逐循环。
			store.insert_remote_item(
				"acct-uid-1",
				&shared_text_meta("item-gc", &sha_for_meta, ts, 40),
				ts,
			)?;
			store.mark_cache_present(&sha_for_cache, ts)?;
			Ok(())
		})
		.expect("seed cache row");
	assert!(cache_present(&core, &sha), "前置：present 必须为 1");

	core.run_gc("Manual")
		.expect("blob 删不掉只应放弃本轮驱逐，不应让 run_gc 失败");

	assert!(
		!cache_present(&core, &sha),
		"写回必须发生在删 blob 之前：删 blob 失败时 present 必须已经是 0"
	);
	assert!(
		blob_path.exists(),
		"删 blob 失败时 blob 必须保留（安全侧：present=0 但 blob 在）"
	);

	core.shutdown();
}

// ============================================================================
// B8：删除顺序一致性（先写回 present=0，成功后才删 blob）
// ============================================================================

/// 注入 `content_cache` 写回失败：SQLite 触发器让 `UPDATE content_cache` 直接 ABORT。
///
/// 为什么用触发器（而不是关闭 store 或把写连接改成 `query_only`）：删除流程里
/// **只有** `mark_cache_missing` 会写 `content_cache`，其它写（history / items）不受
/// 影响 —— 这样才能精确地“只让写回 present 这一步失败”；读（`get_cache_present`）
/// 也照常可用，便于断言不变量。失败信息带 `injected:` 前缀，方便测试确认真的命中了。
fn inject_cache_write_back_failure(core: &crate::api::Core, enable: bool) {
	let sql = if enable {
		r"CREATE TRIGGER b8_inject_cache_write_back BEFORE UPDATE ON content_cache
          BEGIN
            SELECT RAISE(ABORT, 'injected: content_cache write-back failure');
          END"
	} else {
		"DROP TRIGGER IF EXISTS b8_inject_cache_write_back"
	};
	core.inner
		.store()
		.run_write(move |store| {
			store.conn.execute_batch(sql)?;
			Ok(())
		})
		.expect("install/remove the content_cache write-back failure trigger");
}

/// B8 回归（本地删除）：写回 `present` 失败时**不得**已经删掉 blob。
///
/// 旧顺序「先 `remove_blob`、后 `mark_cache_missing`」：写回失败 → blob 已删、
/// `present` 仍为 1（§4.5.1 不变量被破坏，且没有任何后续维护能修回来）。
/// 新顺序「先写回、成功才删」在同一注入下只留下 `present=1` + blob 在（一致），
/// 并记一条 warn；下一次删除/GC 会重试并把内容真正清掉。
#[test]
fn delete_item_local_keeps_blob_when_cache_write_back_fails() {
	let (core, _dirs) = mk_core("delete-writeback-fail", 50_000, 1_i64 << 40);
	let ts = crate::util::now_ms();
	let sha = core
		.inner
		.cas()
		.put_blob(b"must survive a failed write-back")
		.expect("write blob");
	let (sha_for_meta, sha_for_cache) = (sha.clone(), sha.clone());
	core.inner
		.store()
		.run_write(move |store| {
			store.insert_remote_item(
				"acct-uid-1",
				&shared_text_meta("item-a", &sha_for_meta, ts, 8),
				ts,
			)?;
			store.mark_cache_present(&sha_for_cache, ts)?;
			Ok(())
		})
		.expect("seed item + present cache row");
	assert!(core.inner.cas().blob_exists(&sha), "前置：blob 必须存在");
	assert!(cache_present(&core, &sha), "前置：present 必须为 1");

	inject_cache_write_back_failure(&core, true);
	core.delete_item_local("item-a")
		.expect("写回失败只应跳过 blob 删除，本地删除本身仍然成功");
	assert!(
		core.inner.cas().blob_exists(&sha),
		"写回失败时不得删 blob（旧顺序会先删掉，留下 present=1 但内容已丢）"
	);
	assert!(
		cache_present(&core, &sha),
		"写回失败时 present 必须保持 1：blob 与 present 一致"
	);
	assert!(
		cache_durable(&core, &sha),
		"写回失败时 durable 也必须保持原值（这次删除什么都没写回）"
	);

	// 恢复可写后再删一次（= “下次删除/GC 重试”）：这次必须真正清掉内容。
	inject_cache_write_back_failure(&core, false);
	core.delete_item_local("item-a").expect("重试删除必须成功");
	assert!(
		!core.inner.cas().blob_exists(&sha),
		"重试成功时必须删掉 blob（跳过删除不能变成“永远删不掉”）"
	);
	assert!(!cache_present(&core, &sha), "重试成功后 present 必须归 0");
	assert!(
		!cache_durable(&core, &sha),
		"present=0 时 durable 必须一并归 0（B8）"
	);

	core.shutdown();
}

/// B8 回归（远程 `ItemDelete` 的同一实现）：`delete_cache_entry_missing_first`
/// 必须先写回 `present=0`、成功之后才删 blob。
///
/// 远程路径的磁盘阶段是
/// `session::meta::apply_item_delete_blob_removal`，它调用的就是这个函数：写回
/// 失败时必须返回 `Err` 且**不删** blob（控制面据此记 warn 并跳过本次删除）。
#[test]
fn delete_cache_entry_missing_first_writes_present_before_removing_blob() {
	let (core, _dirs) = mk_core("cache-entry-delete-order", 50_000, 1_i64 << 40);
	let ts = crate::util::now_ms();
	let sha = core
		.inner
		.cas()
		.put_blob(b"remote item delete order")
		.expect("write blob");
	let (sha_for_meta, sha_for_cache) = (sha.clone(), sha.clone());
	core.inner
		.store()
		.run_write(move |store| {
			store.insert_remote_item(
				"acct-uid-1",
				&shared_text_meta("item-remote", &sha_for_meta, ts, 8),
				ts,
			)?;
			store.mark_cache_present(&sha_for_cache, ts)?;
			Ok(())
		})
		.expect("seed item + present cache row");

	// 1) 写回失败：返回 Err，blob 必须还在（present 仍为 1）。
	inject_cache_write_back_failure(&core, true);
	let error = crate::api::core::maintenance::delete_cache_entry_missing_first(
		core.inner.store(),
		core.inner.cas(),
		&sha,
	)
	.expect_err("写回失败必须返回 Err（调用方据此跳过删除并记 warn）");
	assert!(
		format!("{error:#}").contains("injected:"),
		"错误必须来自注入的写回失败，实际: {error:#}"
	);
	assert!(
		core.inner.cas().blob_exists(&sha),
		"写回失败时 blob 必须仍在（远程路径据此跳过删除）"
	);
	assert!(cache_present(&core, &sha), "写回失败时 present 必须保持 1");

	// 2) 写回成功：present 归 0，blob 随后删除。
	inject_cache_write_back_failure(&core, false);
	crate::api::core::maintenance::delete_cache_entry_missing_first(
		core.inner.store(),
		core.inner.cas(),
		&sha,
	)
	.expect("写回成功时函数必须返回 Ok");
	assert!(!cache_present(&core, &sha), "写回成功必须先落 present=0");
	assert!(
		!cache_durable(&core, &sha),
		"写回成功必须同时清 durable（present=0/durable=0）"
	);
	assert!(!core.inner.cas().blob_exists(&sha), "写回成功之后才删 blob");

	core.shutdown();
}
