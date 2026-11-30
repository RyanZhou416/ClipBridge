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
	let visible = core.list_history(100, None).unwrap();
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
