// cb_core/src/api/ingest/tests.rs
//
// ingest 管线的**分阶段计时**测量（`#[ignore]`，显式跑才执行）。
//
// 为什么不写进 `cb_core/tests/perf_probe.rs`：那是独立 crate，只能看到 `pub` 项，
// 为让它看得见就得把计时入口推上公开面（第 8 个 `#[doc(hidden)]`）——而
// `l3_test_hook_surface_only_shrinks` 的意图正是「公开面的测试钩子只减不增」。
// `#[cfg(test)] pub(crate)` 已经够用：
//
// ```text
// cargo test -p cb_core --release --lib ingest_phase -- --ignored --nocapture
// ```
//
// ============================================================================
// 测量方法学
// ============================================================================
//
// 1) **「改前 N 轮 / 改后 N 轮」在这台机器上会骗人。**
//    会话中期机器负载会漂移 ~±8%（同一份代码，隔一段时间能测出 2.00ms 与
//    2.45ms 的 total p50）。按常规「改前跑一轮、改后跑一轮」对照，会得到
//    「`apply·db` 降了 31% 但 total 净收益 0」这类**误导结论**——足以把一个
//    真实的优化判成无效并改回去。
//
// 2) **正确做法：存两份 release 二进制 + 同会话交错跑。**
//    - `cargo test --release --lib` 会产出 `target/release/deps/cb_core-*.exe`
//      （测试 harness 本身就能直接跑）；改代码**前后各存一份**，例如
//      `target/t4_ab/before.exe` / `after.exe`；
//    - 两个二进制**交替**跑同一探针（A B A B …，各 ≥4 轮），**逐轮**比较，
//      每个字段取「轮间中位数」；
//    - 本次留证：`target/t4_ab/ab_{before,after}_{1..4}.log`
//      （before.exe sha256 47A69827… / after.exe 3E9E182D…）。
//    交错对照下，每轮 after 的 `apply·db` 与 `total` 都低于同轮 before，这才把
//    「改动效果」与「机器漂移」分开。
//
// 3) **判据优先用 p50，mean 只作参考。**
//    偶发的 ~20ms 进程级停顿会把 mean 拉偏；对照测量里见过 60ms / 190ms 的单次
//    离群值（独立复核时还见过 217ms）——它们只值一行 `max`，不该左右结论。
//    尾部归因只看逐阶段分解：它落在当时占墙钟比例最大的那一段，不是某条慢路径。
//    为了看得清尾巴，探针每次都打印「最慢样本的逐阶段分解」「尾部样本落在哪一段」
//    和尾部样本在本次测量里的**时间位置**（后者用来分辨“偶发调度噪声”与
//    “周期性维护，如每秒一次的 WAL checkpoint”）。
//
// ============================================================================
// 观察记录（**后续参考，未实施**）：`apply·cas` 是现在的大头
// ============================================================================
//
// `apply·cas` ≈ 68% 的 `apply`（120 B p50 ≈ 1054µs）。成本不在字节 IO
// （120 B 的写入量可忽略），而在 Windows 的文件元操作链：
// `exists → 写 tmp → exists → rename`（外加一次写后的 `blob_exists` 复核）。
// 三个候选省法及各自代价，**均已裁决，不要重新提议**：
//
// 1. 去掉写后的 `blob_exists` 复核 —— 省一次 stat（约 5%），但丢一道
//    「文件写成功却被 AV 隔离/不可读」的护栏。**裁决：否**（拿正确性换 5% 不划算）。
// 2. 小文本免 tmp+rename、直接写目标 —— 省一次 rename，但破坏「要么旧要么新、
//    绝不读到半个」的原子写约定。**裁决：否**（剪贴板内容恰恰最易被并发读）。
// 3. 小文本不落 CAS、内联进 DB —— 能把 120 B 的 p50 从 ~2.0ms 砍到 ~1.0ms
//    （约 50%，这批里收益最大），但动的是「内容统一住 CAS」这条不变量
//    （去重、GC、导出、对端拉取、备份都依赖它），需要独立设计
//    （双读路径？阈值多少？导出怎么统一？）。**裁决：记录，待专门评估**，
//    不在性能任务里顺手做。
//
// 实现侧的计时边界与阶段语义见 `api/ingest/phases.rs` 顶部注释。

#![allow(
	clippy::cast_precision_loss,
	reason = "性能探针只做统计展示；微秒级样本的 f64 53 bit 精度绰绰有余"
)]

use std::sync::Arc;
use std::time::Instant;

use super::IngestPhases;
use crate::api::{AppConfig, Core, CoreConfig, CoreEventSink};
use crate::clipboard::ClipboardSnapshot;

/// 探针用的空事件 sink（本仓 `api/core/tests/gc_walk.rs` 同款）。
struct NoopSink;
impl CoreEventSink for NoopSink {
	fn emit(&self, _event_json: String) {}
}

fn make_core(root: &std::path::Path) -> Core {
	let cfg = CoreConfig {
		device_id: "dev-ingest-phases".to_string(),
		device_name: "dev".to_string(),
		account_uid: "acct-ingest-phases".to_string(),
		account_password: "test_password".to_string(),
		data_dir: root.join("data").to_string_lossy().into_owned(),
		cache_dir: root.join("cache").to_string_lossy().into_owned(),
		app_config: AppConfig {
			// 探针期间不允许 GC 因条数/容量删数据，否则耗时会被回收动作污染。
			gc_history_max_items: 50_000,
			gc_cas_max_bytes: 1_i64 << 40,
			..Default::default()
		},
		disable_network: true,
	};
	Core::try_init(cfg, Arc::new(NoopSink)).expect("probe Core must initialize")
}

/// 单阶段统计（微秒）。
struct Stats {
	p50: f64,
	p95: f64,
	p99: f64,
	max: f64,
	mean: f64,
}

impl Stats {
	fn from_samples(mut samples: Vec<f64>) -> Self {
		assert!(!samples.is_empty(), "at least one sample is required");
		samples.sort_by(f64::total_cmp);
		let n = samples.len();
		let mean = samples.iter().sum::<f64>() / n as f64;
		// 最近秩（nearest-rank）：idx = ceil(q*n)-1，再夹到 [0, n-1]。
		let percentile = |q: f64| {
			let idx = ((q * n as f64).ceil() as usize)
				.saturating_sub(1)
				.min(n - 1);
			samples[idx]
		};
		Self {
			p50: percentile(0.50),
			p95: percentile(0.95),
			p99: percentile(0.99),
			max: samples[n - 1],
			mean,
		}
	}
}

/// 一个样本：`at_ms` = 相对本节起点的毫秒偏移（用来判断尾巴是否周期性）。
type Sample = (f64, IngestPhases);

/// 一个打印列：名字 + 取值器。
type Picker = (&'static str, fn(&IngestPhases) -> f64);

/// 顶层五段（判据与占比只看这五段）。
const TOP_LEVEL: [Picker; 5] = [
	("dispatch_wait", ph_dispatch),
	("plan", ph_plan),
	("apply", ph_apply),
	("gc", ph_gc),
	("emit", ph_emit),
];

/// 全部打印列：顶层五段 + `apply` 的内部分解 + total。
const PICKERS: [Picker; 8] = [
	("dispatch_wait", ph_dispatch),
	("plan", ph_plan),
	("apply", ph_apply),
	("apply·db", ph_apply_db),
	("apply·cas", ph_apply_cas),
	("gc", ph_gc),
	("emit", ph_emit),
	("total", ph_total),
];

fn ph_dispatch(p: &IngestPhases) -> f64 {
	p.dispatch_wait_us
}
fn ph_plan(p: &IngestPhases) -> f64 {
	p.plan_us
}
fn ph_apply(p: &IngestPhases) -> f64 {
	p.apply_us
}
fn ph_apply_db(p: &IngestPhases) -> f64 {
	p.apply_db_us
}
fn ph_apply_cas(p: &IngestPhases) -> f64 {
	p.apply_cas_us
}
fn ph_gc(p: &IngestPhases) -> f64 {
	p.gc_us
}
fn ph_emit(p: &IngestPhases) -> f64 {
	p.emit_us
}
fn ph_total(p: &IngestPhases) -> f64 {
	p.total_us
}

/// 最慢的那一段叫什么（尾部样本归因；只看顶层五段）。
fn dominant_phase(p: &IngestPhases) -> &'static str {
	let mut best = ("dispatch_wait", p.dispatch_wait_us);
	for (name, pick) in TOP_LEVEL {
		if pick(p) > best.1 {
			best = (name, pick(p));
		}
	}
	best.0
}

/// `apply` 内部谁更大（db=store 写线程，cas=文件系统）。
fn dominant_sub_phase(p: &IngestPhases) -> &'static str {
	if p.apply_db_us >= p.apply_cas_us {
		"apply·db（store 写线程）"
	} else {
		"apply·cas（CAS 落盘）"
	}
}

fn print_sample(prefix: &str, at_ms: f64, p: &IngestPhases) {
	println!(
		"[phase]     {prefix}at={at_ms:.0}ms  total={:.0}µs  dispatch_wait={:.0}  plan={:.0}  apply={:.0}(db={:.0} cas={:.0})  gc={:.0}  emit={:.0}  → 最大段={} / {}",
		p.total_us,
		p.dispatch_wait_us,
		p.plan_us,
		p.apply_us,
		p.apply_db_us,
		p.apply_cas_us,
		p.gc_us,
		p.emit_us,
		dominant_phase(p),
		dominant_sub_phase(p)
	);
}

/// 打印一个尺寸的全部阶段统计 + 占比 + 尾部归因。
fn report(label: &str, samples: &[Sample], section_ms: f64) {
	let stats: Vec<(&str, Stats)> = PICKERS
		.iter()
		.map(|(name, pick)| {
			(
				*name,
				Stats::from_samples(samples.iter().map(|(_, p)| pick(p)).collect()),
			)
		})
		.collect();
	let p50_of = |name: &str| {
		stats
			.iter()
			.find(|(n, _)| *n == name)
			.map_or(f64::EPSILON, |(_, s)| s.p50.max(f64::EPSILON))
	};

	println!();
	println!(
		"[phase] {label}: n={} （判据用 p50；mean 只作参考）",
		samples.len()
	);
	println!(
		"{:<16} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10}",
		"phase", "p50(µs)", "p95(µs)", "p99(µs)", "max(µs)", "mean(µs)", "p50 占比"
	);
	let five_sum: f64 = TOP_LEVEL
		.iter()
		.map(|(name, _)| p50_of(name))
		.sum::<f64>()
		.max(f64::EPSILON);
	for (name, s) in &stats {
		let (share, unit) = match *name {
			"total" => (100.0, "% of 5"),
			"apply·db" | "apply·cas" => (s.p50 / p50_of("apply") * 100.0, "% of apply"),
			_ => (s.p50 / five_sum * 100.0, "% of 5"),
		};
		println!(
			"{:<16} {:>10.0} {:>10.0} {:>10.0} {:>10.0} {:>10.0} {:>7.1}% {}",
			name, s.p50, s.p95, s.p99, s.max, s.mean, share, unit
		);
	}

	println!(
		"[phase]   占比（p50）: dispatch_wait={:.1}%  plan={:.1}%  apply={:.1}%  gc={:.1}%  emit={:.1}%  | apply 内: db={:.1}% cas={:.1}%",
		p50_of("dispatch_wait") / five_sum * 100.0,
		p50_of("plan") / five_sum * 100.0,
		p50_of("apply") / five_sum * 100.0,
		p50_of("gc") / five_sum * 100.0,
		p50_of("emit") / five_sum * 100.0,
		p50_of("apply·db") / p50_of("apply") * 100.0,
		p50_of("apply·cas") / p50_of("apply") * 100.0
	);

	// 尾部归因：total > 3×p50 的样本落在哪一段、在本次测量的什么时刻。
	let p50_total = p50_of("total");
	let mut tail: Vec<&Sample> = samples
		.iter()
		.filter(|(_, p)| p.total_us > p50_total * 3.0)
		.collect();
	tail.sort_by(|a, b| b.1.total_us.total_cmp(&a.1.total_us));
	println!(
		"[phase]   尾部样本（total > 3×p50={:.0}µs）: {} 个 / n={}（{:.2}%）",
		p50_total * 3.0,
		tail.len(),
		samples.len(),
		tail.len() as f64 / samples.len() as f64 * 100.0
	);
	for (at_ms, p) in tail.iter().take(8) {
		print_sample("  ", *at_ms, p);
	}
	// 尾部落在哪个顶层段 / 哪个 apply 子段（计数）。
	if !tail.is_empty() {
		let mut by_phase: Vec<(&str, usize)> = Vec::new();
		for (_, p) in &tail {
			let name = dominant_phase(p);
			match by_phase.iter_mut().find(|(n, _)| *n == name) {
				Some((_, count)) => *count += 1,
				None => by_phase.push((name, 1)),
			}
		}
		let mut by_sub: Vec<(&str, usize)> = Vec::new();
		for (_, p) in &tail {
			let name = dominant_sub_phase(p);
			match by_sub.iter_mut().find(|(n, _)| *n == name) {
				Some((_, count)) => *count += 1,
				None => by_sub.push((name, 1)),
			}
		}
		println!("[phase]   尾部归因（顶层）: {by_phase:?}；apply 内: {by_sub:?}");
	}
	let gc_runs = samples.iter().filter(|(_, p)| p.gc_us > 100.0).count();
	println!(
		"[phase]   GC 真正跑过（>100µs）的样本: {gc_runs}/{} —— 其余被 t1 的时间节流跳过",
		samples.len()
	);
	println!("[phase]   本节墙钟: {section_ms:.0} ms");
}

/// 精确长度的文本（保证 120 B / 64 KiB 两种载荷的字节数稳定）。
fn text_of(len: usize, tag: &str, i: usize) -> String {
	let head = format!("{tag}-{i:04}:");
	if head.len() >= len {
		return head;
	}
	let mut out = head;
	out.push_str(&"x".repeat(len - out.len()));
	out
}

/// 主探针：对 120 B 与 64 KiB 各采 N 次，打印分阶段 p50/p95/p99 与尾部归因。
#[test]
#[ignore = "性能探针：cargo test -p cb_core --release --lib ingest_phase -- --ignored --nocapture"]
fn ingest_phase_profile_120b_and_64k() {
	const N_120B: usize = 400;
	const N_64K: usize = 100;
	const WARMUP: usize = 5;

	let root = tempfile::tempdir().expect("tempdir");
	let core = make_core(root.path());
	let ts_base = crate::util::now_ms();

	for (label, payload_len, samples_wanted) in [
		("text 120 B", 120_usize, N_120B),
		("text 64 KiB", 64 * 1024, N_64K),
	] {
		let mut samples: Vec<Sample> = Vec::with_capacity(samples_wanted);
		let section_started = Instant::now();
		for i in 0..samples_wanted + WARMUP {
			let (meta, phases) = core
				.ingest_local_copy_blocking_profiled(
					ClipboardSnapshot::Text {
						text_utf8: text_of(payload_len, label, i),
						ts_ms: ts_base + i as i64,
					},
					false,
				)
				.expect("ingest must succeed");
			assert!(!meta.item_id.is_empty(), "ingest must return a meta");
			if i >= WARMUP {
				let at_ms = section_started.elapsed().as_nanos() as f64 / 1_000_000.0;
				samples.push((at_ms, phases));
			}
		}
		let section_ms = section_started.elapsed().as_nanos() as f64 / 1_000_000.0;
		report(label, &samples, section_ms);
	}

	core.shutdown();
}

/// 并发 burst 探针：`THREADS` 个线程同时 ingest（CPU 槽位只有 `min(cpus-1,4)` 个）。
///
/// 单线程探针永远看不到 `dispatch_wait` 的真实上限——没有第二个线程抢槽位。
/// 这个用例专门回答「尾部是不是 CPU 槽位/阻塞池排队」：如果并发下 `dispatch_wait`
/// 的 p99 顶到毫秒级、并且尾部样本的最大段变成它，那才是并发度问题。
#[test]
#[ignore = "性能探针：cargo test -p cb_core --release --lib ingest_phase_concurrent -- --ignored --nocapture"]
fn ingest_phase_profile_concurrent_burst() {
	const THREADS: usize = 8;
	const PER_THREAD: usize = 25;

	let root = tempfile::tempdir().expect("tempdir");
	let core = make_core(root.path());
	let ts_base = crate::util::now_ms();

	let barrier = Arc::new(std::sync::Barrier::new(THREADS));
	// 共享同一个墙钟起点：每个样本的 `at_ms` 都是「burst 开始后多久完成」，
	// 于是 8 条线程的样本落在同一条时间轴上（尾巴是否周期性看得出来）。
	let burst_started = Instant::now();
	let mut handles = Vec::new();
	for t in 0..THREADS {
		let core = core.clone();
		let barrier = Arc::clone(&barrier);
		handles.push(std::thread::spawn(move || {
			barrier.wait();
			let mut out = Vec::with_capacity(PER_THREAD);
			for i in 0..PER_THREAD {
				let (_, phases) = core
					.ingest_local_copy_blocking_profiled(
						ClipboardSnapshot::Text {
							text_utf8: text_of(120, &format!("burst-{t}"), i),
							ts_ms: ts_base + (t * PER_THREAD + i) as i64,
						},
						false,
					)
					.expect("ingest must succeed");
				out.push((
					burst_started.elapsed().as_nanos() as f64 / 1_000_000.0,
					phases,
				));
			}
			out
		}));
	}

	let mut samples: Vec<Sample> = Vec::with_capacity(THREADS * PER_THREAD);
	for handle in handles {
		samples.extend(handle.join().expect("burst thread must not panic"));
	}
	let section_ms = burst_started.elapsed().as_nanos() as f64 / 1_000_000.0;
	report(
		&format!("burst {THREADS}×{PER_THREAD} text 120 B（并发抢 CPU 槽位）"),
		&samples,
		section_ms,
	);

	core.shutdown();
}
