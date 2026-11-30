// cb_core/src/planes/store/tests.rs
//
// t1（§4.4.2 背压）：“调用方看得见的契约”的端到端回归。
//
// 投递策略的细粒度用例在 `port.rs`（容量 1 的注入通道，确定性、不碰数据库）；
// 这里用**真执行体 + 真写连接**锁三件事：
// 1. `run_write`（54 处调用点的默认面）到点返回可重试的 `QUERY_TIMEOUT`，
//    但命令**仍在写线程上执行**（调用方放弃等待 ≠ 丢命令）；
// 2. `run_write_retryable` 在队列未满时照常执行并拿回结果；
// 3. `run_write_droppable` 在队列未满时返回 `Some`（丢弃路径由 `port.rs` 覆盖）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::StoreHost;
use crate::store::StoreReader;

/// 建一个 deadline 可注入的执行体；`TempDir` 必须活到测试结束（只读池的路径）。
///
/// 写连接来自 `testsupport` 的内存库：§4.9.8 规定 `planes/` **不得**自己
/// `Store::open`（写连接只能由 `Core::init` 打开）。
fn executor(deadline: Duration) -> (super::StoreHandle, StoreHost, tempfile::TempDir) {
	let dir = tempfile::tempdir().expect("tempdir");
	let store = crate::testsupport::store::TestStore::in_memory().store;
	let reader = Arc::new(StoreReader::with_size(dir.path(), 1));
	let (handle, host) = StoreHost::spawn_with_deadline(store, reader, deadline);
	(handle, host, dir)
}

/// §4.4.2：可靠写有调用方 deadline（到点 `QUERY_TIMEOUT`），但**绝不丢命令**。
#[test]
fn run_write_times_out_but_the_write_still_executes() {
	let (store, _host, _dir) = executor(Duration::from_millis(40));
	let executed = Arc::new(AtomicBool::new(false));
	let executed_in_command = Arc::clone(&executed);
	let error = store
		.run_write(move |_store| {
			// 模拟“写者被一条长命令占住”：比调用方 deadline 更久。
			std::thread::sleep(Duration::from_millis(150));
			executed_in_command.store(true, Ordering::Release);
			Ok(())
		})
		.expect_err("deadline 到点必须返回错误，而不是无限期挂住调用方");
	let message = format!("{error:#}");
	assert!(
		message.contains("QUERY_TIMEOUT"),
		"超时必须映射到可重试的 QUERY_TIMEOUT（实际: {message}）"
	);
	// 调用方已经放弃等待，但写线程仍把这条命令执行完。
	let give_up = Instant::now() + Duration::from_secs(5);
	while !executed.load(Ordering::Acquire) {
		assert!(
			Instant::now() < give_up,
			"命令必须仍然执行（只是调用方不再等结果）"
		);
		std::thread::sleep(Duration::from_millis(5));
	}
}

/// 可重试/观察类：队列未满时照常执行并拿回结果。
#[test]
fn run_write_retryable_executes_and_returns_the_value() {
	let (store, _host, _dir) = executor(Duration::from_secs(5));
	let value = store
		.run_write_retryable(|_store| Ok(41_u32 + 1))
		.expect("可重试类在队列未满时必须正常执行");
	assert_eq!(value, 42);
}

/// 可丢/维护类：队列未满时返回 `Some`（只有“满队列丢弃”才会返回 `None`）。
#[test]
fn run_write_droppable_returns_some_when_enqueued() {
	let (store, _host, _dir) = executor(Duration::from_secs(5));
	let value = store
		.run_write_droppable(|_store| Ok(String::from("maintenance")))
		.expect("可丢类在队列未满时必须正常执行");
	assert_eq!(value.as_deref(), Some("maintenance"));
}

/// async 版可靠写：队列未满时照常执行并拿回结果（不占 tokio worker）。
#[tokio::test]
async fn run_write_async_executes_and_returns_the_value() {
	let (store, _host, _dir) = executor(Duration::from_secs(5));
	let value = store
		.run_write_async(|_store| Ok(String::from("async")))
		.await
		.expect("async 可靠写在队列未满时必须正常执行");
	assert_eq!(value, "async");
}

/// async 版可靠写同样受调用方 deadline 约束：到点 `QUERY_TIMEOUT`，命令仍会执行。
#[tokio::test]
async fn run_write_async_times_out_but_the_write_still_executes() {
	let (store, _host, _dir) = executor(Duration::from_millis(40));
	let executed = Arc::new(AtomicBool::new(false));
	let executed_in_command = Arc::clone(&executed);
	let error = store
		.run_write_async(move |_store| {
			std::thread::sleep(Duration::from_millis(150));
			executed_in_command.store(true, Ordering::Release);
			Ok(())
		})
		.await
		.expect_err("deadline 到点必须返回错误，而不是无限期挂住调用方");
	let message = format!("{error:#}");
	assert!(
		message.contains("QUERY_TIMEOUT"),
		"超时必须映射到可重试的 QUERY_TIMEOUT（实际: {message}）"
	);
	let give_up = Instant::now() + Duration::from_secs(5);
	while !executed.load(Ordering::Acquire) {
		assert!(
			Instant::now() < give_up,
			"命令必须仍然执行（只是调用方不再等结果）"
		);
		// `_async` 路径不阻塞 worker：这里用 tokio 睡眠而不是 std 睡眠。
		tokio::time::sleep(Duration::from_millis(5)).await;
	}
}

/// §4.4.2 / §4.4.5 / §4.4.8：满队列 → 可丢类丢弃 + 计数 + **精确容量契约**。
///
/// 锁的是 `status().health` 的**唯一数据源**：`StoreHandle::queue_depth()` 与
/// `StoreHandle::dropped_commands()`（`api/core/diagnostics.rs` 只是把它们拷进
/// `queues.store_cmd` / `dropped.store`）。用**真实执行体 + 生产容量**，不调低容量：
/// 先一条 gate 命令占住写线程，再把队列顶满，随后可丢类 `try_send` 必然命中满队列。
///
/// 这里可以断言**精确值**（恰好 256 条、恰好丢弃 1 条）：本用例独占一个执行体，
/// 没有后台维护线程，也没有别的生产者 —— 与 Core 级的
/// `store_health_projection_tests` 分工不同，那边只断言契约的区间/存在性。
#[test]
fn full_queue_drops_droppable_command_and_updates_metrics() {
	use super::STORE_QUEUE_CAPACITY;

	let (store, _host, _dir) = executor(Duration::from_secs(5));

	// 1. gate：一条 `RunWrite` 进入写线程后阻塞在闭包里，写线程不再消费队列。
	let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
	let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
	let gate_store = store.clone();
	let gate = std::thread::spawn(move || {
		let _ = gate_store.run_write(move |_store| {
			let _ = entered_tx.send(());
			let _ = release_rx.recv();
			Ok(())
		});
	});
	entered_rx
		.recv_timeout(Duration::from_secs(5))
		.expect("gate 命令必须进入 cb-store 写线程");

	// 2. 填满生产容量：直接经投递口入队（不等回复）——写线程被 gate 占住，所以这些
	//    命令只会排队。返回条数就是容量契约本身：空队列 + gate 占住写线程时，恰好能
	//    入队 `STORE_QUEUE_CAPACITY` 条（本用例没有第二个生产者，所以是确定值）。
	let filled = store.fill_queue_until_full_for_test();
	assert_eq!(
		filled, STORE_QUEUE_CAPACITY,
		"空队列 + gate 占住写线程时，恰好能入队 STORE_QUEUE_CAPACITY 条（生产容量契约）"
	);
	assert_eq!(
		store.queue_depth(),
		STORE_QUEUE_CAPACITY,
		"满队列深度必须等于生产容量"
	);
	assert_eq!(store.dropped_commands(), 0, "尚未丢弃时计数必须是 0");

	// 3. 可丢/维护类（生产调用点：`reconcile_cache_presence` 的写回）：满 → 丢弃。
	let dropped = store
		.run_write_droppable(|_store| Ok(0_usize))
		.expect("可丢类在满队列时返回 Ok(None)，不是错误");
	assert_eq!(dropped, None, "满队列必须走丢弃路径（try_send 命中 Full）");
	assert_eq!(
		store.dropped_commands(),
		1,
		"丢弃必须计数（§4.4.5：绝不静默）"
	);
	assert_eq!(
		store.queue_depth(),
		STORE_QUEUE_CAPACITY,
		"丢弃不得在队列里留下占位"
	);

	// 4. 放行并排空：深度回到 0（仍是可读数值），丢弃计数只增不减（原子快照）。
	release_tx.send(()).expect("gate 闭包必须仍在等放行");
	let drain_by = Instant::now() + Duration::from_secs(5);
	while store.queue_depth() > 0 {
		assert!(
			Instant::now() < drain_by,
			"gate 放行后队列必须排空（当前深度 {}）",
			store.queue_depth()
		);
		std::thread::sleep(Duration::from_millis(2));
	}
	assert_eq!(store.dropped_commands(), 1, "快照计数只增不减");
	gate.join().expect("gate 线程不得 panic");
}

/// 回归（A2 并行负载下的时序脆性）：gate 与填充之间若**已经有**一条别的命令占了
/// 槽位，填充仍必须以“命中 `Full`”为终止条件成功顶满。
///
/// Core 级用例（`api/core/tests/startup_reconciliation.rs::store_health_projection_tests`）
/// 跑在真实 Core 上，`cb-durability-sync` 启动时那条 `SelectDurabilityPending` 会偶发
/// 在 gate 与填充之间抢到槽位：老实现固定塞 `STORE_QUEUE_CAPACITY` 条（每次 1 s
/// deadline、满则重试），会因此空转后在“测试填充必须落在容量内”上 panic。这里把那场
/// 偶发竞争**变成确定复现**——由我们自己在填充前占一个槽位。
#[test]
fn fill_queue_until_full_tolerates_a_slot_taken_before_it() {
	use super::{StoreCmd, STORE_QUEUE_CAPACITY};
	use tokio::sync::oneshot;

	let (store, _host, _dir) = executor(Duration::from_secs(5));

	// gate：与上面的用例同构（闭包阻塞在 channel 上，写线程不再消费队列）。
	let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
	let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
	let gate_store = store.clone();
	let gate = std::thread::spawn(move || {
		let _ = gate_store.run_write(move |_store| {
			let _ = entered_tx.send(());
			let _ = release_rx.recv();
			Ok(())
		});
	});
	entered_rx
		.recv_timeout(Duration::from_secs(5))
		.expect("gate 命令必须进入 cb-store 写线程");

	// 模拟“后台维护线程抢跑”：用可重试类投递（`try_send`，满即 Busy、不阻塞）先占
	// 一个槽位——等价于 Core 里 `SelectDurabilityPending` 抢先入队。
	let (reply, _rx) = oneshot::channel();
	store
		.port
		.send_retryable(StoreCmd::Health { reply })
		.expect("队列未满时这条必须入队（模拟后台生产者）");

	// 关键断言：填充以 `Full` 为终止条件，因此只会塞进“容量减一”条，而不是空转 panic。
	let filled = store.fill_queue_until_full_for_test();
	assert_eq!(
		filled,
		STORE_QUEUE_CAPACITY - 1,
		"已有一个槽位被占时，填充只能再塞容量减一条（老实现会在这里空转 1 s 后 panic）"
	);
	assert_eq!(
		store.queue_depth(),
		STORE_QUEUE_CAPACITY,
		"填充结束后队列必须满（与后台生产者抢了几个槽位无关）"
	);

	release_tx.send(()).expect("gate 闭包必须仍在等放行");
	gate.join().expect("gate 线程不得 panic");
}
