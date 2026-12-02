//! H4（洞④）第二件：传输生命周期收口的 **model-based** 回归 —— 公共面那一半。
//!
//! # 覆盖的设计不变量
//!
//! | 不变量 | 本文件怎么证 |
//! |---|---|
//! | **I6「所有传输结束只有一个出口 `finish_transfer`」** | 对同一 `transfer_id` 的任意结束路径序列，**最多只有一条**生效（返回 `true`），其余全部 no-op；不存在「两条路径各做一半收尾」 |
//! | **I6 的效果契约** | 生效那条路径决定且仅决定一次效果：`failed` → 一条 `TRANSFER_FAILED` + `present=0`；`cancelled` → 一条 `TRANSFER_CANCELLED` + `present=0`；`committed` → `present=1` 且**不**发传输事件（该路径在公共面不可达，见下） |
//! | **§4.4.10 终态不再接受迁移** | 已收口后再来任何结论都是 `false`，不重复发事件、不重复改缓存 |
//! | **§4.7.1 错误码/非法输入** | 未知 `outcome` 字符串必须返回 `false` 且**不消耗**槽位（不能把一次误调用当成"已收口"） |
//!
//! # 本文件同时钉住的一处**公共面边界**（值得单独说）
//!
//! `Core::__test_transfer_finish` 首次见到一个 id 时按 `Planned` 登记。而按 §4.4.10
//! 的转移表，`Planned → Committed` **非法**（`Committed` 只允许从 `Finalizing` 一步
//! 过来）。于是「成功提交」这条结束路径**在公共测试面上不可达**：`"committed"` 永远
//! 返回 `false`，成功侧的效果（`present=1`）也就无法从集成层观测。
//!
//! 这不是本测试的疏忽，而是钩子的形状造成的：它只登记 `Planned`，没有推进到
//! `Finalizing` 的入口。见 [`committed_cannot_win_through_the_public_hook`]——
//! 该用例把这个边界**显式锁住**：哪天钩子长出"推进到 Finalizing"的能力，它会红，
//! 逼着把成功路径的断言补上。成功路径本身由 crate 内的
//! `cb_core/src/session/transfer/tests/state_model.rs` 覆盖（那里能一路走到 `Finalizing`）。
//!
//! # 为什么叫 model-based
//!
//! 断言不写死某一条序列，而是先写一个**参考模型**（[`FinishModel`]：状态
//! `未收口 → 已收口`，外加"哪些结论在公共面合法"），再拿**穷举出的命令序列**去跑
//! 实现，逐条比对「返回值」与「效果」。序列集合是 3 个结论的 3 步笛卡尔积（27 条），
//! 覆盖「任意位置 × 任意结论」；另外两条用例补并发撞车与非法输入。
//!
//! # 与 `cb_core/tests/transfer_cancel.rs` 的分工
//!
//! 那边断言的是**一条**写死的序列（cancelled → committed/failed/...）；这里断言
//! **整个序列空间**都符合模型。
//!
//! # 确定性
//!
//! 没有 `sleep` 赌时序：事件泵是**单线程 FIFO**，所以每条用例末尾先对一条
//! **屏障传输**（不同 id）做有界等待，再断言被测 id 的事件条数 —— 屏障事件到达即
//! 意味着被测 id 若产生过事件必然已在缓冲区里（见 [`event_barrier`]）。

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use cb_core::api::{AppConfig, Core, CoreConfig, CoreEventSink};
use cb_core::clipboard::ClipboardSnapshot;

/// 有界等待的上界（正常路径是亚毫秒级；取大值只为慢机不假红）。
const DEADLINE: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// 事件收集（§4.5.6 信封：{instance_id, seq, ts_ms, type, payload}）
// ---------------------------------------------------------------------------

#[derive(Default)]
struct CollectSink {
	events: Mutex<Vec<Value>>,
}

impl CollectSink {
	fn events(&self) -> Vec<Value> {
		self.events.lock().unwrap().clone()
	}
}

impl CoreEventSink for CollectSink {
	fn emit(&self, event_json: String) {
		if let Ok(value) = serde_json::from_str::<Value>(&event_json) {
			self.events.lock().unwrap().push(value);
		}
	}
}

fn core_in(dir: &Path, sink: Arc<CollectSink>) -> Core {
	let cfg = CoreConfig {
		device_id: "dev-transfer-model".to_string(),
		device_name: "model".to_string(),
		account_uid: "acct-transfer-model".to_string(),
		account_password: "pw-transfer-model".to_string(),
		data_dir: dir.join("data").to_string_lossy().into_owned(),
		cache_dir: dir.join("cache").to_string_lossy().into_owned(),
		app_config: AppConfig::default(),
		// 无网络：本文件断言的是「唯一收口」本身，不需要任何 socket。
		disable_network: true,
	};
	let sink: Arc<dyn CoreEventSink> = sink;
	Core::try_init(cfg, sink).expect("Core must initialize")
}

// ---------------------------------------------------------------------------
// 参考模型
// ---------------------------------------------------------------------------

/// 一条传输可以收到的三种结束结论（= `TransferOutcome` 的三个形态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
	Committed,
	Failed,
	Cancelled,
}

impl Outcome {
	const ALL: [Self; 3] = [Self::Committed, Self::Failed, Self::Cancelled];

	/// 公共钩子用的线格式字符串（`Core::__test_transfer_finish` 的入参）。
	fn wire(self) -> &'static str {
		match self {
			Self::Committed => "committed",
			Self::Failed => "failed",
			Self::Cancelled => "cancelled",
		}
	}

	/// 参考模型的效果一半：这种结论**必须**产生哪些事件（成功侧不发传输事件）。
	fn expected_events(self) -> &'static [&'static str] {
		match self {
			Self::Committed => &[],
			Self::Failed => &["TRANSFER_FAILED"],
			Self::Cancelled => &["TRANSFER_CANCELLED"],
		}
	}

	/// 参考模型的效果另一半：收口后 `content_cache.present` 的期望值。
	fn expected_present(self) -> bool {
		matches!(self, Self::Committed)
	}
}

/// §4.4.10 的转移表里，**从 `Planned` 出发**能落的终态只有 `Failed` / `Cancelled`
/// （`Committed` 只允许从 `Finalizing` 过来）。公共钩子总是登记在 `Planned`，
/// 所以这就是"公共面合法结论"的全体。
const LEGAL_FROM_PLANNED: [Outcome; 2] = [Outcome::Failed, Outcome::Cancelled];

/// 参考模型：`finish_transfer` 的公共语义 = 「最多一次生效，之后全部 no-op」。
#[derive(Debug, Default)]
struct FinishModel {
	winner: Option<Outcome>,
}

impl FinishModel {
	/// 喂一个结论，返回**模型期望的**返回值。
	fn expect(&mut self, outcome: Outcome) -> bool {
		if self.winner.is_some() || !LEGAL_FROM_PLANNED.contains(&outcome) {
			return false;
		}
		self.winner = Some(outcome);
		true
	}
}

/// 3 个结论的 `length` 步笛卡尔积（穷举命令序列）。
fn sequences(length: usize) -> Vec<Vec<Outcome>> {
	let mut acc = vec![Vec::new()];
	for _ in 0..length {
		let mut next = Vec::with_capacity(acc.len() * Outcome::ALL.len());
		for prefix in &acc {
			for outcome in Outcome::ALL {
				let mut sequence = prefix.clone();
				sequence.push(outcome);
				next.push(sequence);
			}
		}
		acc = next;
	}
	acc
}

// ---------------------------------------------------------------------------
// 断言夹具
// ---------------------------------------------------------------------------

fn wait_until(within: Duration, mut predicate: impl FnMut() -> bool) -> bool {
	let deadline = Instant::now() + within;
	loop {
		if predicate() {
			return true;
		}
		if Instant::now() >= deadline {
			return false;
		}
		std::thread::sleep(Duration::from_millis(5));
	}
}

fn count_event(sink: &CollectSink, kind: &str, transfer_id: &str) -> usize {
	sink.events()
		.iter()
		.filter(|event| {
			event["type"] == kind && event["payload"]["transfer_id"].as_str() == Some(transfer_id)
		})
		.count()
}

/// 屏障：对一条**其它** id 触发一次失败收口并有界等待它的事件。
///
/// 事件泵是单线程 FIFO，所以屏障事件一旦到达，就说明「在此之前入队的所有事件」都已
/// 交付给 sink —— 于是对被测 id 的「没有多余事件」可以**确定性地**断言，不需要
/// 靠 `sleep` 开一个时间窗口去“赌”。
fn event_barrier(core: &Core, sink: &CollectSink) {
	static BARRIERS: AtomicUsize = AtomicUsize::new(0);
	let seq = BARRIERS.fetch_add(1, Ordering::Relaxed);
	let id = format!("barrier-{seq}");
	assert!(
		core.__test_transfer_finish(&id, "failed", None),
		"屏障收口必须生效（id={id}）"
	);
	assert!(
		wait_until(DEADLINE, || count_event(sink, "TRANSFER_FAILED", &id) == 1),
		"事件泵屏障超时（{DEADLINE:?}）：TRANSFER_FAILED{{{id}}} 未到达"
	);
}

/// 摄入一条独立的内容，返回它 `present=1` 的 cache 键（每条用例独立，互不污染）。
fn fresh_cached_sha(core: &Core, tag: &str) -> String {
	let meta = core
		.ingest_local_copy_blocking(ClipboardSnapshot::Text {
			text_utf8: format!("transfer-state-model {tag}"),
			ts_ms: cb_core::util::now_ms(),
		})
		.expect("本地摄入必须成功");
	let sha = meta.content.sha256;
	let probe = sha.clone();
	let present = core
		.probe_store_write(move |store| store.get_cache_present(&probe))
		.expect("读 content_cache 失败");
	assert!(present, "测试前提：本机摄入后该内容 present=1");
	sha
}

fn cache_present(core: &Core, sha: &str) -> bool {
	let probe = sha.to_string();
	core.probe_store_write(move |store| store.get_cache_present(&probe))
		.expect("读 content_cache 失败")
}

/// 断言某条 `transfer_id` 的效果恰好等于「没有生效路径」或「winner 的效果」。
fn assert_effects(
	core: &Core,
	sink: &CollectSink,
	cache_sha: &str,
	transfer_id: &str,
	winner: Option<Outcome>,
	context: &str,
) {
	let failed = count_event(sink, "TRANSFER_FAILED", transfer_id);
	let cancelled = count_event(sink, "TRANSFER_CANCELLED", transfer_id);
	let present = cache_present(core, cache_sha);

	match winner {
		None => {
			assert_eq!(
				(failed, cancelled),
				(0, 0),
				"{context}：没有任何结束路径生效时不得产生传输事件"
			);
			assert!(
				present,
				"{context}：没有被收口过，`present` 必须保持原值（true）"
			);
		}
		Some(winner) => {
			let expected = winner.expected_events();
			assert_eq!(
				(failed, cancelled),
				(
					usize::from(expected.contains(&"TRANSFER_FAILED")),
					usize::from(expected.contains(&"TRANSFER_CANCELLED"))
				),
				"{context}：winner={winner:?} 的事件条数不符（failed={failed}, cancelled={cancelled}）"
			);
			assert_eq!(
				present,
				winner.expected_present(),
				"{context}：winner={winner:?} 之后 content_cache.present 不符"
			);
		}
	}
}

// ---------------------------------------------------------------------------
// 用例
// ---------------------------------------------------------------------------

/// 穷举 3^3 = 27 条结束路径序列：每一条都必须与「最多一次生效」模型逐项一致。
#[test]
fn every_sequence_of_end_paths_matches_the_first_wins_model() {
	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(CollectSink::default());
	let core = core_in(dir.path(), Arc::clone(&sink));

	let all = sequences(3);
	assert_eq!(all.len(), 27, "3 个结论的 3 步序列共 27 条");

	let mut with_winner = 0;
	for (index, sequence) in all.iter().enumerate() {
		let tag = format!("seq-{index}");
		let cache_sha = fresh_cached_sha(&core, &tag);
		let transfer_id = format!("model-{tag}");

		let mut model = FinishModel::default();
		for (step, outcome) in sequence.iter().enumerate() {
			let wire = outcome.wire();
			let expected = model.expect(*outcome);
			let actual = core.__test_transfer_finish(&transfer_id, wire, Some(&cache_sha));
			assert_eq!(
				actual, expected,
				"{tag}：第 {step} 步（{wire}）返回值与参考模型不符（序列 {sequence:?}）"
			);
		}
		if model.winner.is_some() {
			with_winner += 1;
		}

		event_barrier(&core, &sink);
		assert_effects(
			&core,
			&sink,
			&cache_sha,
			&transfer_id,
			model.winner,
			&format!("{tag}（序列 {sequence:?}）"),
		);
	}

	// 27 条里只有「全 committed」（1 条）不会生效；其余 26 条必有一条 failed/cancelled
	// 落在第一次出现的位置上。
	assert_eq!(
		with_winner, 26,
		"27 条序列中应只有 1 条（全 committed）没有生效路径"
	);
}

/// 六个结束路径（生产里 6 条独立代码路径）**真的同时撞进来**也只有一条生效。
///
/// 用 6 个线程同时调同一个 `transfer_id`：恰好一个返回 `true`，效果按那个结论执行。
#[test]
fn six_end_paths_colliding_across_threads_apply_exactly_once() {
	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(CollectSink::default());
	let core = core_in(dir.path(), Arc::clone(&sink));

	let cache_sha = fresh_cached_sha(&core, "race");
	let transfer_id = String::from("model-race");

	// 生产里 6 条结束路径：正常提交 / 对端取消 / 本地取消 / 超时 / 写盘失败 / 越界。
	let paths = [
		Outcome::Committed,
		Outcome::Cancelled,
		Outcome::Cancelled,
		Outcome::Failed,
		Outcome::Failed,
		Outcome::Committed,
	];

	let winners: Vec<Outcome> = std::thread::scope(|scope| {
		let handles: Vec<_> = paths
			.iter()
			.map(|outcome| {
				let core = core.clone();
				let transfer_id = transfer_id.clone();
				let cache_sha = cache_sha.clone();
				let wire = outcome.wire();
				let outcome = *outcome;
				scope.spawn(move || {
					core.__test_transfer_finish(&transfer_id, wire, Some(cache_sha.as_str()))
						.then_some(outcome)
				})
			})
			.collect();
		handles
			.into_iter()
			.filter_map(|handle| handle.join().expect("收口线程不得 panic"))
			.collect()
	});

	assert_eq!(
		winners.len(),
		1,
		"6 条结束路径撞一起只能有一条生效，实际生效的是 {winners:?}"
	);

	event_barrier(&core, &sink);
	assert_effects(
		&core,
		&sink,
		&cache_sha,
		&transfer_id,
		Some(winners[0]),
		"6 线程撞车",
	);
}

/// 非法 `outcome` 必须被拒绝，且**不许消耗槽位**（否则一次误调用会静默吞掉真实收口）。
#[test]
fn unknown_outcome_is_rejected_without_consuming_the_slot() {
	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(CollectSink::default());
	let core = core_in(dir.path(), Arc::clone(&sink));
	let cache_sha = fresh_cached_sha(&core, "unknown");
	let transfer_id = "model-unknown";

	for bogus in [
		"",
		"Committed",
		"COMMITTED",
		"commit",
		"failed ",
		"cancelled\n",
		"unknown-outcome",
	] {
		assert!(
			!core.__test_transfer_finish(transfer_id, bogus, None),
			"非法 outcome {bogus:?} 必须返回 false"
		);
	}

	// 槽位没被消耗：真正的那条结束路径仍然生效。
	assert!(
		core.__test_transfer_finish(transfer_id, "cancelled", Some(&cache_sha)),
		"非法 outcome 不得消耗槽位：随后的 cancelled 必须仍然生效"
	);

	event_barrier(&core, &sink);
	assert_eq!(
		count_event(&sink, "TRANSFER_CANCELLED", transfer_id),
		1,
		"非法 outcome 不得伪造事件"
	);
	assert_eq!(count_event(&sink, "TRANSFER_FAILED", transfer_id), 0);
	assert_effects(
		&core,
		&sink,
		&cache_sha,
		transfer_id,
		Some(Outcome::Cancelled),
		"非法 outcome 之后",
	);
}

/// 公共面的**已知边界**（不是期望语义）：`"committed"` 永远不生效。
///
/// 因为钩子把新 id 登记为 `Planned`，而 §4.4.10 的转移表只允许
/// `Finalizing → Committed`。于是成功侧的收口（`present=1`）无法从集成层观测。
///
/// 这条用例的价值是**把边界钉住**：哪天 `Core::__test_transfer_finish` 长出了"推进到
/// `Finalizing`"的能力（或改登记为 `Finalizing`），它会立刻红，提醒把成功路径的断言
/// 从 crate 内那份（`state_model.rs`）搬到公共面来。
#[test]
fn committed_cannot_win_through_the_public_hook() {
	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(CollectSink::default());
	let core = core_in(dir.path(), Arc::clone(&sink));
	let cache_sha = fresh_cached_sha(&core, "committed-boundary");
	let transfer_id = "model-committed-boundary";

	for attempt in 0..3 {
		assert!(
			!core.__test_transfer_finish(transfer_id, "committed", Some(&cache_sha)),
			"第 {attempt} 次：公共钩子登记在 Planned，Planned -> Committed 非法，必须拒绝"
		);
	}

	event_barrier(&core, &sink);
	assert_eq!(
		(
			count_event(&sink, "TRANSFER_FAILED", transfer_id),
			count_event(&sink, "TRANSFER_CANCELLED", transfer_id)
		),
		(0, 0),
		"被拒绝的提交不得产生传输事件"
	);
	assert!(
		cache_present(&core, &cache_sha),
		"被拒绝的提交不得改动 present"
	);
}
