// cb_core/src/store/reader/tests.rs
//
// t18 机械拆分：从 `store/reader.rs` 的 `mod tests` 原样搬出的只读连接池测试（纯移动，零行为变更）。
// 断言逐字保留。

use super::*;

use crate::store::test_util::*;

// -----------------------------------------------------------------------
// Task B：只读连接池
// -----------------------------------------------------------------------

/// 池里的查询结果必须与写连接一致（同一份 SQL 实现），且池大小固定。
#[test]
fn read_pool_matches_store_query_results() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	for i in 0..20_i64 {
		let mut meta = test_item_meta(&format!("item-{i:02}"), &format!("sha-{i:02}"));
		meta.created_ts_ms = i;
		store.insert_meta_and_history("acct", &meta, i).unwrap();
	}

	let reader = StoreReader::with_size(dir.path(), 2);
	assert_eq!(reader.size(), 2);

	let from_store = store.list_history_metas("acct", 100).unwrap();
	let from_pool = reader.list_history_metas("acct", 100).unwrap();
	assert_eq!(from_store.len(), from_pool.len());
	assert_eq!(
		from_store
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>(),
		from_pool
			.iter()
			.map(|m| m.item_id.as_str())
			.collect::<Vec<_>>()
	);

	assert_eq!(
		store
			.get_item_meta_by_id("item-07")
			.unwrap()
			.unwrap()
			.item_id,
		reader
			.get_item_meta_by_id("item-07")
			.unwrap()
			.unwrap()
			.item_id
	);
	assert_eq!(
		store.sum_present_bytes().unwrap(),
		reader.sum_present_bytes().unwrap()
	);
	assert_eq!(
		store.activity_buckets(0, i64::MAX, 60_000).unwrap().len(),
		reader.activity_buckets(0, i64::MAX, 60_000).unwrap().len()
	);
}

/// 池有界：借满后新的借用必须等待归还，而不是新建连接或失败；
/// 正常返回与 panic 展开都不得泄漏连接。
#[test]
fn read_pool_is_bounded_and_does_not_leak_connections() {
	let dir = tempfile::tempdir().unwrap();
	let _store = Store::open(dir.path()).unwrap();
	let reader = StoreReader::with_size(dir.path(), 2);

	let lease1 = reader.acquire().unwrap();
	let lease2 = reader.acquire().unwrap();
	let (tx, rx) = std::sync::mpsc::channel();
	std::thread::scope(|scope| {
		scope.spawn(|| {
			reader.with_conn(|_| anyhow::Ok(())).unwrap();
			tx.send(()).unwrap();
		});
		assert!(
			rx.recv_timeout(std::time::Duration::from_millis(150))
				.is_err(),
			"池耗尽时借用必须等待，而不是无界新建连接"
		);
		drop(lease1);
		rx.recv_timeout(std::time::Duration::from_secs(2))
			.expect("归还后等待者必须被唤醒");
	});
	drop(lease2);
	// 惰性池：并发借用已经打开了 size 条连接；全部必须回到池里。
	assert_eq!(reader.created(), reader.size());
	assert_eq!(
		reader.idle.lock().unwrap().len(),
		reader.created(),
		"所有连接都必须回到池里"
	);

	// panic 展开路径同样要归还连接。
	let hook = std::panic::take_hook();
	std::panic::set_hook(Box::new(|_| {})); // 静默预期中的 panic
	let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
		let _ = reader.with_conn(|_| -> anyhow::Result<()> { panic!("injected panic") });
	}));
	std::panic::set_hook(hook);
	assert!(caught.is_err());
	assert_eq!(
		reader.idle.lock().unwrap().len(),
		reader.created(),
		"panic 展开后连接也必须归池"
	);
}

/// `query_only=ON` 必须在池连接上生效：任何写语句都必须报错。
#[test]
fn read_pool_connections_are_query_only() {
	let dir = tempfile::tempdir().unwrap();
	let _store = Store::open(dir.path()).unwrap();
	let reader = StoreReader::with_size(dir.path(), 1);

	let guard = reader.acquire().unwrap();
	let conn = guard.conn();
	assert_eq!(
		conn.pragma_query_value::<i64, _>(None, "query_only", |r| r.get(0))
			.unwrap(),
		1
	);
	let write = conn.execute(
		r"INSERT INTO items
               (item_id, kind, owner_device_id, created_ts_ms, size_bytes, mime, sha256_hex)
               VALUES ('should-fail','text','d',1,1,'text/plain','sha-should-fail')",
		[],
	);
	assert!(write.is_err(), "池连接上的写必须失败: {write:?}");
	assert_eq!(
		conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get::<_, i64>(0))
			.unwrap(),
		0
	);
}

/// 并发一致性：两个读线程在写线程持续写入期间反复查询，每次都必须是
/// 某个已提交快照（返回合法行、最新时间戳不回退），且写完后能看到全部数据。
#[test]
fn read_pool_readers_see_consistent_snapshots_while_writes_proceed() {
	use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
	use std::sync::Arc;

	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	for i in 0..100_i64 {
		let mut meta = test_item_meta(&format!("item-seed-{i:03}"), &format!("sha-s-{i:03}"));
		meta.created_ts_ms = i;
		store.insert_remote_item("acct", &meta, i).unwrap();
	}
	let reader = Arc::new(StoreReader::with_size(dir.path(), 2));
	// t19：写连接交给 `cb-store` 执行体；宿主必须活到测试结束。
	let (store, _store_host) = crate::planes::store::StoreHost::spawn(store, Arc::clone(&reader));

	let writer_store = store.clone();
	let writer = std::thread::spawn(move || {
		for i in 0..300_i64 {
			let mut meta = test_item_meta(&format!("item-w-{i:03}"), &format!("sha-w-{i:03}"));
			meta.created_ts_ms = 1_000 + i;
			writer_store
				.run_write(move |guard| guard.insert_remote_item("acct", &meta, 1_000 + i))
				.unwrap();
		}
	});

	let stop = Arc::new(AtomicBool::new(false));
	let mut readers = Vec::new();
	for _ in 0..2 {
		let reader = Arc::clone(&reader);
		let stop = Arc::clone(&stop);
		readers.push(std::thread::spawn(move || {
			let mut newest = i64::MIN;
			for _ in 0..200 {
				if stop.load(AtomicOrdering::Relaxed) {
					break;
				}
				let list = reader.list_history_metas("acct", 100).unwrap();
				assert!(!list.is_empty(), "查询不得返回空快照");
				let max_ts = list.iter().map(|m| m.created_ts_ms).max().unwrap();
				assert!(max_ts >= newest, "只读快照不得回退（{newest} -> {max_ts}）");
				newest = max_ts;
			}
		}));
	}

	writer.join().unwrap();
	stop.store(true, AtomicOrdering::Relaxed);
	for handle in readers {
		handle.join().unwrap();
	}

	let all = reader.list_history_metas("acct", 1_000).unwrap();
	assert_eq!(all.len(), 400, "写入完成后读池必须看到全部 400 条");
}

/// P5：只读池新增的信息性查询与写连接结果一致，且 `query_only` 仍然生效。
#[test]
fn read_pool_matches_informational_lookups() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	store
		.insert_remote_item("acct", &test_item_meta("item-info", "sha-info"), 1)
		.unwrap();
	store
		.upsert_peer_rule(&PeerRule {
			account_uid: "acct".to_string(),
			device_id: "peer-a".to_string(),
			share_to_peer: false,
			accept_from_peer: true,
			updated_at_ms: 7,
		})
		.unwrap();

	let reader = StoreReader::with_size(dir.path(), 1);
	assert_eq!(
		reader.get_item_owner("item-info").unwrap().as_deref(),
		Some("peer-a")
	);
	assert_eq!(
		reader.get_item_mime("item-info").unwrap().as_deref(),
		Some("text/plain")
	);
	assert_eq!(reader.get_item_owner("missing").unwrap(), None);
	assert_eq!(reader.get_item_mime("missing").unwrap(), None);
	assert!(reader.get_peer_rule("acct", "missing").unwrap().is_none());
	let rule = reader
		.get_peer_rule("acct", "peer-a")
		.unwrap()
		.expect("peer rule");
	assert!(!rule.share_to_peer);
	assert!(rule.accept_from_peer);
	assert_eq!(rule.updated_at_ms, 7);
}
