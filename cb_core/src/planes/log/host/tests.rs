// cb_core/src/planes/log/host/tests.rs
//
// t18 机械拆分：从 `planes/log/host.rs` 的 `mod tests` 原样搬出的执行体测试（纯移动，零行为变更）。
// 断言逐字保留；测试专用构造器 `LogSink::new_stalled_for_test` 也随测试一起搬来。

use std::sync::mpsc::Receiver;

use super::*;
use crate::logs::{LogStore, LOG_RETENTION_DAYS, MS_PER_DAY};

impl LogSink {
	/// 测试专用：构造一个**没有 writer** 的 sink（等效于 writer 永久停滞）。
	///
	/// 返回的 receiver 必须被测试持有，否则队列会立即变成 `Disconnected`；
	/// 持有它就能确定性地验证「第一次入队成功、后续入队因队列满而丢弃」。
	#[cfg(test)]
	fn new_stalled_for_test(capacity: usize) -> (Self, Receiver<LogCmd>) {
		let (tx, rx) = std::sync::mpsc::sync_channel(capacity.max(1));
		let sink = Self {
			inner: Arc::new(LogSinkInner {
				tx: Mutex::new(Some(tx)),
				closed: AtomicBool::new(false),
				dropped: Arc::new(AtomicU64::new(0)),
				written: Arc::new(AtomicU64::new(0)),
				queued: Arc::new(AtomicU64::new(0)),
				writer: Mutex::new(None),
			}),
		};
		(sink, rx)
	}
}

/// 队列满时 `log*` 必须立即返回并计入丢弃计数，绝不阻塞调用方。
///
/// 用一个没有 writer 的 sink（等价于 writer 永久停滞）把容量 1 的队列瞬间
/// 填满：第一次入队成功，其余全部因 `Full` 被丢弃。只要实现里出现任何
/// 阻塞式 `send` / SQLite 调用，1000 次循环就会卡住或超时。
#[test]
fn sink_never_blocks_when_writer_is_stalled() {
	let (sink, _rx) = LogSink::new_stalled_for_test(1);
	let started = Instant::now();
	for i in 0..1_000 {
		sink.log_info("SinkTest", &format!("queued message {i}"), None);
	}
	let elapsed = started.elapsed();

	assert_eq!(
		sink.dropped_count(),
		999,
		"capacity=1 只接收第一条，其余 999 条应被丢弃"
	);
	assert!(
		elapsed < Duration::from_millis(500),
		"log() 不得阻塞调用方，1000 次入队耗时 {elapsed:?}"
	);
}

/// 真实 writer：入队后 flush，记录必须全部落库且顺序/内容不变。
#[test]
fn sink_writer_commits_batches_and_flushes() {
	let dir = tempfile::tempdir().unwrap();
	let store = Arc::new(Mutex::new(LogStore::open(dir.path()).unwrap()));
	let sink = LogSink::with_capacity(Arc::clone(&store), 8);
	for i in 0..5 {
		sink.log_info("SinkTest", &format!("flush record {i}"), None);
	}

	assert!(
		sink.flush_and_join(Duration::from_secs(5)),
		"writer 必须正常退出"
	);
	assert!(
		sink.flush_and_join(Duration::from_secs(5)),
		"重复关闭必须幂等"
	);
	assert_eq!(sink.written_count(), 5);
	assert_eq!(sink.dropped_count(), 0);

	let entries = store
		.lock()
		.unwrap()
		.query_latest(0, Some("flush record"), 10, None)
		.unwrap();
	assert_eq!(entries.len(), 5, "flush 后 5 条记录都必须落库");
	for (i, entry) in entries.iter().rev().enumerate() {
		assert!(
			entry.message.contains(&format!("flush record {i}")),
			"记录顺序/内容必须保持: {}",
			entry.message
		);
	}
}

/// F12：writer 累计提交 N 条记录后必须自行触发一次 prune，且调用方
/// （`log_info`）在触发前后都不阻塞、不碰 SQLite。
#[test]
fn writer_prunes_after_written_threshold_without_blocking_callers() {
	let dir = tempfile::tempdir().unwrap();
	let store = Arc::new(Mutex::new(LogStore::open(dir.path()).unwrap()));
	let now = crate::util::now_ms();
	let expired = now - (LOG_RETENTION_DAYS + 1) * MS_PER_DAY;
	{
		let mut guard = store.lock().unwrap();
		for _ in 0..3 {
			write_at(&mut guard, expired);
		}
	}
	assert_eq!(store.lock().unwrap().stats().unwrap().count, 3);

	// 阈值 5 条：写入 5 条后 writer 必须顺带把 3 条过期记录 prune 掉。
	let sink = LogSink::with_policy_for_test(
		Arc::clone(&store),
		16,
		PruneSchedule {
			written_threshold: 5,
			interval: Duration::from_secs(3_600),
		},
	);
	let started = Instant::now();
	for i in 0..5 {
		sink.log_info("PruneTest", &format!("record {i}"), None);
	}
	let elapsed = started.elapsed();
	assert!(
		elapsed < Duration::from_millis(500),
		"log() 不得因保留策略阻塞调用方，5 次入队耗时 {elapsed:?}"
	);

	assert!(sink.flush_and_join(Duration::from_secs(5)));
	let stats = store.lock().unwrap().stats().unwrap();
	assert_eq!(
		stats.count, 5,
		"5 条新写入保留、3 条过期记录必须被 writer 线程 prune"
	);
}

/// F12：长期空闲的进程也必须按时间触发 prune（不依赖写入计数）。
#[test]
fn writer_prunes_on_timer_while_idle() {
	let dir = tempfile::tempdir().unwrap();
	let store = Arc::new(Mutex::new(LogStore::open(dir.path()).unwrap()));
	let now = crate::util::now_ms();
	let expired = now - (LOG_RETENTION_DAYS + 1) * MS_PER_DAY;
	{
		let mut guard = store.lock().unwrap();
		write_at(&mut guard, expired);
	}
	assert_eq!(store.lock().unwrap().stats().unwrap().count, 1);

	let sink = LogSink::with_policy_for_test(
		Arc::clone(&store),
		8,
		PruneSchedule {
			written_threshold: u64::MAX,
			interval: Duration::from_millis(10),
		},
	);
	// writer 空闲轮询粒度是 LOG_SINK_IDLE_POLL（500 ms）；给足 3 个周期。
	let deadline = Instant::now() + Duration::from_secs(3);
	while store.lock().unwrap().stats().unwrap().count != 0 {
		assert!(
			Instant::now() < deadline,
			"空闲 writer 未在截止时间内执行定时 prune"
		);
		std::thread::sleep(Duration::from_millis(25));
	}
	assert!(sink.flush_and_join(Duration::from_secs(5)));
}
/// 写一条固定 ts 的记录（拆分前 `logs::test_util::write_at` 的本地副本：
/// 测试辅助不跨执行体目录共享）。
fn write_at(store: &mut LogStore, ts_utc: i64) {
	store
		.write(ts_utc, 2, "Test", "Retention", "message", None, None)
		.unwrap();
}

/// §4.4.2：执行体唯一入口是命令面——写命令与查询命令都经 `LogSink`（= 执行体句柄）。
#[test]
fn command_face_roundtrips_writes_and_queries() {
	let dir = tempfile::tempdir().unwrap();
	let store: SharedStore = Arc::new(Mutex::new(LogStore::open(dir.path()).unwrap()));
	let executor = super::LogExecutor::spawn_with_capacity(Arc::clone(&store), 8);
	let sink = executor.handle();

	sink.log_info("CmdFace", "hello command face", None);
	// 命令面查询是阻塞式有界等待：写命令先落库，再回答查询。
	let entries = sink
		.query_latest(0, Some("hello command face"), 10, None)
		.expect("查询命令必须有回复");
	assert_eq!(entries.len(), 1, "写命令必须经执行体落库");
	assert_eq!(sink.stats().expect("stats reply").count, 1);
	assert!(executor.shutdown(Duration::from_secs(5)));
}

/// `health()` 走命令面：执行体活着时 `alive=true`，关闭后 `alive=false` 且不 panic。
#[test]
fn health_reports_executor_state() {
	let dir = tempfile::tempdir().unwrap();
	let store: SharedStore = Arc::new(Mutex::new(LogStore::open(dir.path()).unwrap()));
	let executor = super::LogExecutor::spawn_with_capacity(Arc::clone(&store), 8);

	let health = executor.health();
	assert!(health.alive);
	assert_eq!(health.written, 0);

	assert!(executor.shutdown(Duration::from_secs(5)));
	let health = executor.health();
	assert!(!health.alive, "关闭后 health 必须报 alive=false");
}

/// 清理/删除也走命令面（不再有跨线程直接 `LogStore` 访问）。
#[test]
fn clear_and_delete_go_through_command_face() {
	let dir = tempfile::tempdir().unwrap();
	let store: SharedStore = Arc::new(Mutex::new(LogStore::open(dir.path()).unwrap()));
	let executor = super::LogExecutor::spawn_with_capacity(Arc::clone(&store), 8);
	let sink = executor.handle();

	for i in 0..3 {
		sink.log_info("CmdFace", &format!("cleanup record {i}"), None);
	}
	// 先让执行体把 3 条写命令落库（查询命令本身会排队在写命令之后）。
	assert_eq!(sink.stats().expect("stats reply").count, 3);
	let deleted = sink
		.delete_before(crate::util::now_ms() + 1)
		.expect("delete reply");
	assert_eq!(deleted, 3);
	sink.clear_logs_db().expect("clear reply");
	assert_eq!(sink.stats().expect("stats reply").count, 0);
	assert!(executor.shutdown(Duration::from_secs(5)));
}
