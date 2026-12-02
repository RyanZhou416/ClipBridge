// cb_core/src/runtime/budget.rs
//
// **本地**并发 / 超时预算的唯一出处。
//
// 归属划分（与 §4.4.6 的表格一一对应，避免同一数值散落 6 个文件）：
// - **线上格式/协议常量** → `proto/limits.rs`（后续任务收敛；本文件不定义）；
// - **QUIC/传输调参** → `transport/tuning.rs`；
// - **各执行体私有队列容量** → 留在各自模块（命令面是其私有实现细节，
//   跨层搬进本文件会造成 L2→L3 的依赖倒置）：
//   * `cb-store` 写队列 256：`planes/store/mod.rs`
//   * 事件队列 4096 / 事件泵 join：`api/sink.rs`
//   * 日志 sink 4096 / 批 256 / join：`planes/log/host.rs`、`logs.rs`
//   * 网络 runtime workers / 入站会话上限 / 拨号预算：`planes/net/limits.rs`
//   * 持久化队列 / fsync 阈值：`content/`
// - **生命周期、关闭编排、CPU 槽位、runtime 基座** → 本文件（唯一出处）。
//
// 本文件只放 `pub(crate) const`，不引入任何依赖；api/mod.rs 与 runtime/ 其它
// 子模块一律引用这里的名字，不再写字面量。

use std::sync::OnceLock;
use std::time::Duration;

// ---------------------------------------------------------------------------
// CPU 槽位（§4.4.6：SHA-256 / Argon2id 等重 CPU 任务的并发上限）
// ---------------------------------------------------------------------------

/// 同时执行 CPU 密集任务（sha256 / CAS 写盘 / Argon2id）的槽位上限。
///
/// 再高没有意义：这些任务本身是 IO/CPU 混合，且真正的并发瓶颈在下游的
/// `cb-store` 单写者。上限取 4 是为了让一次突发（例如连续复制 4 个大图）
/// 能并行算哈希，同时给事件泵/UI 留出核。4×19MiB KSF = 76MiB 内存上限
/// 也来自 §4.4.6 的取舍。
pub(crate) const CPU_SLOTS_MAX: usize = 4;

// ---------------------------------------------------------------------------
// Shutdown 六阶段（§4.4.9）：每阶段 deadline + Quiet 静默窗口
// ---------------------------------------------------------------------------

/// 六阶段总数（§4.4.9；`shutdown::report` 与测试用它做完整性断言）。
pub(crate) const SHUTDOWN_PHASE_COUNT: usize = 6;

/// 阶段 1 Seal：叫停新入口并翻 `ShuttingDown`。
///
/// 只是置位 + 发一条事件 + 给 net 投递 `Shutdown`，正常在毫秒级完成；
/// deadline 留 500ms 吸收极端调度抖动（§4.4.9 表格写“立即”，500ms 是
/// 本地保守上限，不是等待窗口）。
pub(crate) const SHUTDOWN_SEAL_DEADLINE: Duration = Duration::from_millis(500);

/// 阶段 2 Quiet：静默窗口 50–100ms（取 80ms，居中）。
///
/// 目的：让 seal 瞬间已提交的命令落地，避免“半执行”。
/// **测试可注入 0**（`shutdown::PhaseSet::with_quiet_window`）。
pub(crate) const SHUTDOWN_QUIET_WINDOW: Duration = Duration::from_millis(80);

/// 阶段 2 的 deadline：Quiet 窗口 + 余量（静默本身不做事，允许调度抖动）。
pub(crate) const SHUTDOWN_QUIET_DEADLINE: Duration = Duration::from_millis(200);

/// Quiet 窗口的**可配置上限**：`CB_SHUTDOWN_QUIET_MS` 超过它即夹到它。
///
/// 必须**严格小于**阶段 2 的 deadline（[`SHUTDOWN_QUIET_DEADLINE`]）：配一个比
/// deadline 还长的静默窗口，只会让 Quiet 阶段永远 `Timeout`（夹到 150ms 而
/// deadline 200ms，留 50ms 调度余量）。
pub(crate) const SHUTDOWN_QUIET_MAX: Duration = Duration::from_millis(150);

/// 阶段 3 Quiesce：停 accept / 反注册 mDNS / 停维护 ticker。
pub(crate) const SHUTDOWN_QUIESCE_DEADLINE: Duration = Duration::from_secs(1);

/// 阶段 4 Drain net：各会话发 Close + 等网络执行体退出。
pub(crate) const SHUTDOWN_DRAIN_NET_DEADLINE: Duration = Duration::from_secs(3);

/// 阶段 4（Drain net）内部**第一次**等待的预算：`cb-net-manager` 命令接收端关闭。
///
/// 两次等待各自留 margin：它们的**和**必须严格小于阶段 deadline
/// （[`SHUTDOWN_DRAIN_NET_DEADLINE`]），否则单阶段实际耗时就变成两者之和、
/// 直接越过阶段 deadline（1400ms + 1400ms < 3000ms）。
pub(crate) const SHUTDOWN_DRAIN_NET_WAIT: Duration = Duration::from_millis(1400);

/// 阶段 4（Drain net）内部**第二次**等待的预算：Core 任务 tracker 排空。
///
/// 与 [`SHUTDOWN_DRAIN_NET_WAIT`] 同样各留 margin，见上。
pub(crate) const SHUTDOWN_DRAIN_CORE_TASKS_WAIT: Duration = Duration::from_millis(1400);

/// init 回滚：`cb-log-writer` 回滚动作的**内部 join** 上限。
///
/// 回滚是**有界尽力**（可放弃）：内部 join 必须**小于**动作自己的 deadline
/// （[`SHUTDOWN_DRAIN_STORE_DEADLINE`] = 5s）。复用日志正常关闭的
/// [`crate::logs::LOG_SINK_JOIN_TIMEOUT`]（10s）就超过 deadline：动作会被引擎在
/// 5s 处放弃，而它内部的 join 还挂在 10s 上限上，回滚因此失去上界。
pub(crate) const INIT_ROLLBACK_LOG_JOIN_TIMEOUT: Duration = Duration::from_secs(3);

/// 阶段 5 Drain store/content：store 队列排空 + durable 队列落盘 + checkpoint。
pub(crate) const SHUTDOWN_DRAIN_STORE_DEADLINE: Duration = Duration::from_secs(5);

/// 阶段 6 Stop pump & join：事件泵发 `CORE_PHASE{Stopped}` 后 join。
pub(crate) const SHUTDOWN_STOP_PUMP_DEADLINE: Duration = Duration::from_secs(2);

/// 等待网络执行体就绪（`NetReady`）的上限：超过即 `Degraded`（网络关闭）。
///
/// 网络初始化在 `cb-net-manager` 线程里完成（bind socket + mDNS），正常
/// 在 100ms 量级；2s 足够覆盖慢盘/防火墙首启。
pub(crate) const NET_READY_TIMEOUT: Duration = Duration::from_secs(2);

// ---------------------------------------------------------------------------
// 网络自愈（F1 / `NetSupervisor`）：重建退避与放弃条件
// ---------------------------------------------------------------------------
//
// 端点死亡后 quinn 的端点无法复活，只能**重建整个 Transport**；重建也可能失败
// （端口被占 / mDNS 起不来 / 驱动又丢），因此必须有界：指数退避 + 抖动 + 连续
// 失败上限。数值归属本文件（§4.4.1 I9），`planes/net/supervisor/` 只读不写字面量。

/// 端点死亡后**第一次**重建前的等待（指数退避起点）。
///
/// 1s 足够让瞬时故障（端口释放、mDNS 反注册）落地，又不会让用户感到“网络消失了
/// 一分钟”。
pub(crate) const NET_RESTART_INITIAL_DELAY: Duration = Duration::from_secs(1);

/// 退避上限：每次 ×2 直到它（1s → 2s → 4s → … → 60s）。再长不会提升成功率。
pub(crate) const NET_RESTART_MAX_DELAY: Duration = Duration::from_secs(60);

/// 退避抖动幅度（百分比，±）：同一场故障里的多台设备必须被打散，否则会在同一秒
/// 一起抢端口 / mDNS 名字。
pub(crate) const NET_RESTART_JITTER_PERCENT: u32 = 20;

/// 连续失败多少次后**放弃**自动重建（发 `NET_UNRECOVERABLE`，保持 `Degraded`）。
///
/// 10 次按退避表约 5 分钟：够覆盖可自愈的瞬时故障，又不会让真坏环境无限重试。
pub(crate) const NET_RESTART_MAX_CONSECUTIVE_FAILURES: u32 = 10;

/// 一次平面连续运行多久之后，退避与失败计数才**重置**为初始值。
///
/// 只有跑满 60s 才算“真的恢复了”；“起来—立刻死”的循环必须继续放大退避。
pub(crate) const NET_RESTART_RESET_AFTER: Duration = Duration::from_secs(60);

/// 退避等待的关停轮询步长：等待期间必须能在有限步内看见 `shutting_down`，
/// 否则关闭会被一个 60s 的退避拖住。
pub(crate) const NET_RESTART_SHUTDOWN_POLL: Duration = Duration::from_millis(25);

/// 覆盖 [`NET_RESTART_INITIAL_DELAY`] 的环境变量（毫秒）；非法/`0` 回落默认。
pub(crate) const NET_RESTART_INITIAL_DELAY_ENV: &str = "CB_NET_RESTART_INITIAL_MS";

/// 覆盖 [`NET_RESTART_MAX_DELAY`] 的环境变量（毫秒）；非法/`0` 回落默认。
pub(crate) const NET_RESTART_MAX_DELAY_ENV: &str = "CB_NET_RESTART_MAX_MS";

// ---------------------------------------------------------------------------
// cb-store 命令面（§4.4.2 背压）：调用方 deadline + 投递轮询步长
// ---------------------------------------------------------------------------

/// `cb-store` 命令面单次调用的默认 deadline（**发送等待 + 回复等待共用一份预算**）。
///
/// 写连接只有一个、队列容量 256（§4.4.6）。没有 deadline 时，写者被一条长命令
/// 占住就会把调用方（包括 FFI/壳线程）无限期挂起；有界之后最坏是 `QUERY_TIMEOUT`
/// （可重试），而不是 UI 卡死。默认 5s：正常写是亚毫秒级，只有“写者卡死或持续
/// 积压”才会走到这个上界。
pub(crate) const STORE_CALL_DEADLINE: Duration = Duration::from_secs(5);

/// 覆盖 [`STORE_CALL_DEADLINE`] 的环境变量（毫秒）：`0` = 显式关闭 deadline。
///
/// 只在排障时使用：关闭后回到“无界阻塞”的旧语义（`blocking_send` /
/// `blocking_recv`），用来定位“是不是 deadline 把某条写判死了”。非法值按默认值处理。
pub(crate) const STORE_CALL_DEADLINE_ENV: &str = "CB_STORE_CALL_DEADLINE_MS";

/// 生效的 store 调用 deadline；`None` = 显式关闭（无界等待）。
pub(crate) fn store_call_deadline() -> Option<Duration> {
	static CACHED: OnceLock<Option<Duration>> = OnceLock::new();
	*CACHED.get_or_init(|| {
		parse_store_call_deadline(std::env::var(STORE_CALL_DEADLINE_ENV).ok().as_deref())
	})
}

/// env 值 → deadline：未设置/非法 → 默认；`0` → 关闭；其余 → 毫秒。
fn parse_store_call_deadline(raw: Option<&str>) -> Option<Duration> {
	match raw
		.map(str::trim)
		.and_then(|value| value.parse::<u64>().ok())
	{
		None => Some(STORE_CALL_DEADLINE),
		Some(0) => None,
		Some(ms) => Some(Duration::from_millis(ms)),
	}
}

/// 可靠写等待队列容量的首次轮询步长（`try_send` 命中时**不 sleep**，只用于满队列）。
pub(crate) const STORE_SEND_POLL_STEP: Duration = Duration::from_micros(50);

/// 等待回复的首次轮询步长：正常写在几十~几百微秒内完成，首轮步长必须和它同量级
/// （否则每次 store 调用都要白等一个步长）；退避翻倍可以兜住积压。
pub(crate) const STORE_REPLY_POLL_STEP: Duration = Duration::from_micros(50);

/// 轮询步长上限：积压时最多每 2ms 醒一次（5s deadline 下 ≤ 2500 次唤醒）。
pub(crate) const STORE_POLL_STEP_CAP: Duration = Duration::from_millis(2);

// ---------------------------------------------------------------------------
// 会话控制面写超时（S2）
// ---------------------------------------------------------------------------
//
// 控制面每一帧都在 `SessionActor` 主循环的 `select!` **分支体**里同步写出
// （`run_loop.rs` 的 `actor.handle_frame(frame).await`）。预认证超时只跑在另一个
// 分支（`heartbeat_ticker`），因此一次挂住的写既不会触发预认证超时，也不会让
// 心跳分支再被轮询：对端只要不读控制流，这条会话就永久卡在写里，把
// `MAX_INBOUND_CONTROL_SESSIONS`（64）个入站槽位逐个占满。所以写必须有上限，
// 超时即结束会话（`SessionActor::send_ctrl` 返回 Err）。

/// 单条控制帧写出的默认上界。
///
/// 5s 与 [`STORE_CALL_DEADLINE`] 同量级：控制帧只有几十~几百字节，正常局域网
/// 远低于 1ms；5s 足够吸收一次极端重传窗口，又能在"链路真死了"时尽快收尸。
pub(crate) const CTRL_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// 覆盖 [`CTRL_WRITE_TIMEOUT`] 的环境变量（毫秒）：`0` = 显式关闭（仅排障）。
pub(crate) const CTRL_WRITE_TIMEOUT_ENV: &str = "CB_CTRL_WRITE_TIMEOUT_MS";

/// 写超时的上界：60s。比这更大的"保护"等于没有保护（对端不读流时依旧会长期
/// 占住入站槽位），因此 env 值一律夹到这里。
const CTRL_WRITE_TIMEOUT_MAX_MS: u64 = 60_000;

/// 生效的控制面写超时；`None` = 显式关闭（回到无界等待的旧语义）。
pub(crate) fn ctrl_write_timeout() -> Option<Duration> {
	static CACHED: OnceLock<Option<Duration>> = OnceLock::new();
	*CACHED.get_or_init(|| {
		parse_ctrl_write_timeout(std::env::var(CTRL_WRITE_TIMEOUT_ENV).ok().as_deref())
	})
}

/// env 值 → 写超时：未设置/非法 → 默认；`0` → 关闭；其余 → 毫秒（夹到上限）。
fn parse_ctrl_write_timeout(raw: Option<&str>) -> Option<Duration> {
	match raw
		.map(str::trim)
		.and_then(|value| value.parse::<u64>().ok())
	{
		None => Some(CTRL_WRITE_TIMEOUT),
		Some(0) => None,
		Some(ms) => Some(Duration::from_millis(ms.min(CTRL_WRITE_TIMEOUT_MAX_MS))),
	}
}

// ---------------------------------------------------------------------------
// AfterIngest 隐式 GC 的时间节流（ingest 热路径）
// ---------------------------------------------------------------------------
//
// 事实（release 实测，`cb_core/tests/perf_probe.rs`）：`run_gc` 在 1000 行历史 /
// 288 blob 的库上均值 1.01 ms，而一次 120 B 文本 ingest 只有 4.6 ms ——每次摄入
// 都为一个“维护窗口”付 ~25%，可它的收益（历史行数保留、CAS 容量上限）是以
// **秒**为尺度的：晚 1 s 结算不会让账实漂移变大，却能把这份固定开销从热路径上
// 拿掉。于是 `api/ingest.rs` 末尾那个**隐式**触发点改成按时间节流。
//
// 边界：只有 `AfterIngest` 节流。显式调用（`cb_run_gc("Manual"|"CacheLimit"|
// "HistoryLimit")`）、启动 `"Startup"`、维护线程的周期 GC 一律直连
// `Core::run_gc`，不受本常量约束。

/// 两次 `AfterIngest` 隐式 GC 之间的最小间隔（毫秒，默认 1000）。
pub(crate) const GC_AFTER_INGEST_MIN_INTERVAL_MS: i64 = 1000;

/// 覆盖 [`GC_AFTER_INGEST_MIN_INTERVAL_MS`] 的环境变量（毫秒）。
///
/// `0` = 不节流（回到“每次 ingest 都跑 GC”的旧行为），只用于排障与 A/B 对照；
/// 未设置/空串/非法值/负数一律回落到默认值——**绝不**退化成“不节流”。
pub(crate) const GC_AFTER_INGEST_MIN_INTERVAL_ENV: &str = "CB_GC_AFTER_INGEST_MIN_INTERVAL_MS";

/// 生效的 AfterIngest GC 最小间隔（毫秒；`0` = 不节流）。
///
/// **刻意不做进程级缓存**（不同于 [`store_call_deadline`] 的 `OnceLock`）：本函数
/// 只在每个 `CoreRuntime` 构造时读一次，热路径上没有 `env::var`；“每 Core 一份
/// 快照”还让同一进程里的测试能分别注入默认值与 `0`（`cargo test` 是多线程单进程，
/// 进程级缓存会被第一个测试钉死）。代价是同一进程里的多个 Core 可能拿到不同
/// 间隔——这只影响维护节奏，不影响正确性。
pub(crate) fn gc_after_ingest_min_interval_ms() -> i64 {
	resolve_gc_after_ingest_min_interval_ms(
		std::env::var(GC_AFTER_INGEST_MIN_INTERVAL_ENV)
			.ok()
			.as_deref(),
	)
}

/// env 值 → 间隔：未设置/空串/非法/负数 → 默认；`0` → 不节流；正数 → 原值。
fn resolve_gc_after_ingest_min_interval_ms(raw: Option<&str>) -> i64 {
	match raw
		.map(str::trim)
		.and_then(|value| value.parse::<i64>().ok())
	{
		Some(ms) if ms >= 0 => ms,
		_ => GC_AFTER_INGEST_MIN_INTERVAL_MS,
	}
}

// ---------------------------------------------------------------------------
// 启动初始化（§4.4.8）
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// 维护线程（`cb-durability-sync`）：周期与唤醒预算
// ---------------------------------------------------------------------------

/// 持久化 sweep 周期（ADR-002 §3.7：队列满/重启遗留的 `durable=0` 行最迟
/// 30s 后被重新同步）。
pub(crate) const DURABILITY_SWEEP_INTERVAL: Duration = Duration::from_secs(30);

/// 周期历史保留间隔（F12：长期只收远端元数据的设备也必须定期裁剪历史）。
pub(crate) const HISTORY_RETENTION_INTERVAL: Duration = Duration::from_secs(60);

/// WAL 维护线程检查 `-wal` 大小的节奏（也是“积压时更急切”的最短周期）。
pub(crate) const WAL_CHECKPOINT_TICK: Duration = Duration::from_secs(1);

/// WAL 正常（低于阈值）时的 PASSIVE checkpoint 周期。
pub(crate) const WAL_CHECKPOINT_INTERVAL: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// CF1：变更日志（`history_changes`）的 TTL 窗口与裁剪批量
// ---------------------------------------------------------------------------
//
// 这张表是 append-only 的查询侧变更日志（不是 Transactional Outbox，见
// `store/schema/changes.rs`）：消费者按 `change_seq` 水位 pull，落后超过窗口
// 就必须重新全量拉取。窗口与批量的数值放在本文件（本地维护预算的唯一出处），
// store 层只接收算好的 `cutoff_ms` / `limit`，自己不读时钟也不定义上限。

/// `history_changes` 的保留窗口（毫秒，默认 7 天）。
///
/// 7 天足够覆盖“设备离线一周后回来”的常见场景；更长会让日志随插入/删除速率
/// 线性增长（每天几千条变更的设备一年就是百万行级）。
pub(crate) const CHANGE_LOG_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// 覆盖 [`CHANGE_LOG_TTL_MS`] 的环境变量（毫秒）。`0` = 关闭裁剪（只允许排障）；
/// 未设置/空串/非法值/负数回落到默认值。
pub(crate) const CHANGE_LOG_TTL_ENV: &str = "CB_CHANGE_LOG_TTL_MS";

/// TTL 窗口的上界：一年。误配置成超大值会退化成“无界增长”，因此夹住。
const CHANGE_LOG_TTL_CAP_MS: i64 = 365 * 24 * 60 * 60 * 1000;

/// 单次 TTL 裁剪最多删除的行数：维护线程每 [`HISTORY_RETENTION_INTERVAL`] 推进
/// 一批，避免在唯一的写连接上做无界 DELETE（与 `compact_orphan_items(limit)`
/// 同一套“有界维护”约定）。
pub(crate) const CHANGE_LOG_PRUNE_BATCH: i64 = 4096;

/// 生效的变更日志 TTL（毫秒；`0` = 显式关闭裁剪）。
///
/// env 只解析一次（`OnceLock`）：维护线程每 60 s 读一次 `std::env` 没有意义，
/// 而且运行期改 env 也不该悄悄改变保留策略。
pub(crate) fn change_log_ttl_ms() -> i64 {
	static CACHED: OnceLock<i64> = OnceLock::new();
	*CACHED.get_or_init(|| {
		resolve_change_log_ttl_ms(std::env::var(CHANGE_LOG_TTL_ENV).ok().as_deref())
	})
}

/// env 值 → TTL：未设置/空串/非法/负数 → 默认；`0` → 关闭（返回 0）；
/// 正数 → 夹到 [`CHANGE_LOG_TTL_CAP_MS`]。
fn resolve_change_log_ttl_ms(raw: Option<&str>) -> i64 {
	match raw
		.map(str::trim)
		.and_then(|value| value.parse::<i64>().ok())
	{
		Some(0) => 0,
		Some(ms) if ms > 0 => ms.min(CHANGE_LOG_TTL_CAP_MS),
		// 未设置 / 空串 / 非法值 / 负数：一律回落到默认窗口，绝不退化成“不裁剪”。
		_ => CHANGE_LOG_TTL_MS,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn shutdown_deadlines_are_ordered_and_positive() {
		let deadlines = [
			SHUTDOWN_SEAL_DEADLINE,
			SHUTDOWN_QUIET_DEADLINE,
			SHUTDOWN_QUIESCE_DEADLINE,
			SHUTDOWN_DRAIN_NET_DEADLINE,
			SHUTDOWN_DRAIN_STORE_DEADLINE,
			SHUTDOWN_STOP_PUMP_DEADLINE,
		];
		assert_eq!(deadlines.len(), SHUTDOWN_PHASE_COUNT);
		assert!(deadlines.iter().all(|d| !d.is_zero()));
		assert!(SHUTDOWN_DRAIN_STORE_DEADLINE > SHUTDOWN_DRAIN_NET_DEADLINE);
	}

	/// §4.4.9 明确 Quiet 窗口在 50–100ms：常量越界即规格回归。
	#[test]
	fn quiet_window_stays_within_documented_range() {
		assert!(SHUTDOWN_QUIET_WINDOW >= Duration::from_millis(50));
		assert!(SHUTDOWN_QUIET_WINDOW <= Duration::from_millis(100));
		assert!(SHUTDOWN_QUIET_DEADLINE > SHUTDOWN_QUIET_WINDOW);
	}

	/// L5：env 可配的 Quiet 上限必须 >= 默认窗口，且**严格小于**阶段 deadline。
	///
	/// 上限若大于 deadline，配置一个更长的静默窗口就会让 Quiet 阶段必然 `Timeout`。
	#[test]
	fn quiet_window_cap_fits_the_quiet_deadline() {
		assert!(SHUTDOWN_QUIET_MAX >= SHUTDOWN_QUIET_WINDOW);
		assert!(
			SHUTDOWN_QUIET_MAX < SHUTDOWN_QUIET_DEADLINE,
			"可配置的静默窗口上限必须严格小于阶段 deadline"
		);
	}

	/// L4：DrainNet 内部两次等待之和必须严格小于阶段 deadline（否则单阶段耗时翻倍）。
	#[test]
	fn drain_net_internal_waits_fit_inside_the_phase_deadline() {
		assert!(!SHUTDOWN_DRAIN_NET_WAIT.is_zero());
		assert!(!SHUTDOWN_DRAIN_CORE_TASKS_WAIT.is_zero());
		assert!(
			SHUTDOWN_DRAIN_NET_WAIT + SHUTDOWN_DRAIN_CORE_TASKS_WAIT < SHUTDOWN_DRAIN_NET_DEADLINE,
			"两次等待之和必须严格小于阶段 deadline，否则单阶段必然超 deadline"
		);
	}

	/// L2：init 回滚的 join 预算必须落在动作 deadline 之内（旧值 10s > 5s）。
	#[test]
	fn init_rollback_join_timeout_fits_its_action_deadline() {
		assert!(!INIT_ROLLBACK_LOG_JOIN_TIMEOUT.is_zero());
		assert!(
			INIT_ROLLBACK_LOG_JOIN_TIMEOUT < SHUTDOWN_DRAIN_STORE_DEADLINE,
			"回滚 join 必须小于动作 deadline，否则回滚失去上界"
		);
	}

	#[test]
	fn cpu_slots_are_bounded_per_spec() {
		assert_eq!(CPU_SLOTS_MAX, 4, "§4.4.6：CPU 槽位 min(4, avail)");
	}

	#[test]
	fn maintenance_intervals_are_positive() {
		assert!(!DURABILITY_SWEEP_INTERVAL.is_zero());
		assert!(!WAL_CHECKPOINT_INTERVAL.is_zero());
		assert!(!NET_READY_TIMEOUT.is_zero());
	}

	/// F1：网络自愈的退避/放弃值必须自洽（起止有序、上限有界、轮询远小于关闭预算）。
	#[test]
	fn net_restart_budget_is_ordered_and_bounded() {
		assert_eq!(NET_RESTART_INITIAL_DELAY, Duration::from_secs(1));
		assert_eq!(NET_RESTART_MAX_DELAY, Duration::from_secs(60));
		// 常量关系用 const 断言：编译期就红（也避免 clippy::assertions_on_constants）。
		// 比较 `as_millis()` 而不是 `Duration` 本身：`PartialOrd<Duration>` 不是 const fn。
		const {
			assert!(
				NET_RESTART_INITIAL_DELAY.as_millis() < NET_RESTART_MAX_DELAY.as_millis(),
				"退避必须能增长"
			);
			assert!(
				NET_RESTART_RESET_AFTER.as_millis() >= NET_RESTART_MAX_DELAY.as_millis(),
				"“稳定运行”的判定不能短于退避上限，否则重置门槛形同虚设"
			);
			assert!(NET_RESTART_JITTER_PERCENT > 0 && NET_RESTART_JITTER_PERCENT < 100);
			assert!(NET_RESTART_MAX_CONSECUTIVE_FAILURES >= 2);
			assert!(
				NET_RESTART_SHUTDOWN_POLL.as_millis() * 8 < SHUTDOWN_DRAIN_NET_WAIT.as_millis(),
				"关停轮询必须远小于阶段 4 的等待预算，否则退避会拖住关闭"
			);
		}
	}

	/// CF1：变更日志 TTL 默认 7 天、env 可覆盖且可显式关闭；任何非法值都回落默认
	/// （绝不能把“解析失败”当成“永不裁剪”）。
	#[test]
	fn change_log_ttl_is_bounded_by_default_and_env_overridable() {
		assert_eq!(CHANGE_LOG_TTL_MS, 7 * 24 * 60 * 60 * 1000);
		assert_eq!(resolve_change_log_ttl_ms(None), CHANGE_LOG_TTL_MS);
		assert_eq!(resolve_change_log_ttl_ms(Some("")), CHANGE_LOG_TTL_MS);
		assert_eq!(resolve_change_log_ttl_ms(Some(" 250 ")), 250);
		assert_eq!(
			resolve_change_log_ttl_ms(Some("0")),
			0,
			"0 = 显式关闭裁剪（只允许排障使用）"
		);
		assert_eq!(
			resolve_change_log_ttl_ms(Some("-1")),
			CHANGE_LOG_TTL_MS,
			"负数必须回落默认"
		);
		assert_eq!(
			resolve_change_log_ttl_ms(Some("not-a-number")),
			CHANGE_LOG_TTL_MS,
			"非法值必须回落默认，而不是关掉裁剪"
		);
		assert_eq!(
			resolve_change_log_ttl_ms(Some("999999999999999")),
			CHANGE_LOG_TTL_CAP_MS,
			"超大值夹到一年，避免退化成无界增长"
		);
		// 常量关系用 const 断言：编译期就红，而不是等某条测试跑到。
		const {
			assert!(CHANGE_LOG_PRUNE_BATCH > 0, "裁剪批量必须为正");
			assert!(
				CHANGE_LOG_TTL_CAP_MS > CHANGE_LOG_TTL_MS,
				"上界必须高于默认窗口"
			);
		}
	}

	/// §4.4.2 背压：store 调用 deadline 默认有界，env 可覆盖且可显式关闭。
	#[test]
	fn store_call_deadline_is_bounded_by_default_and_env_overridable() {
		assert_eq!(STORE_CALL_DEADLINE, Duration::from_secs(5));
		assert_eq!(parse_store_call_deadline(None), Some(STORE_CALL_DEADLINE));
		assert_eq!(
			parse_store_call_deadline(Some("250")),
			Some(Duration::from_millis(250))
		);
		assert_eq!(
			parse_store_call_deadline(Some(" 250 ")),
			Some(Duration::from_millis(250)),
			"env 值两侧空白必须容忍"
		);
		assert_eq!(
			parse_store_call_deadline(Some("0")),
			None,
			"0 = 显式关闭 deadline（只允许排障使用）"
		);
		assert_eq!(
			parse_store_call_deadline(Some("not-a-number")),
			Some(STORE_CALL_DEADLINE),
			"非法值必须回落到默认，而不是关掉 deadline"
		);
	}

	/// AfterIngest GC 节流：默认 1 s，env 可覆盖且可显式关成 `0`；任何非法值都
	/// 回落默认（绝不能把“解析失败”读成“不节流”）。
	#[test]
	fn after_ingest_gc_interval_is_one_second_by_default_and_env_overridable() {
		assert_eq!(GC_AFTER_INGEST_MIN_INTERVAL_MS, 1_000);
		assert_eq!(
			resolve_gc_after_ingest_min_interval_ms(None),
			GC_AFTER_INGEST_MIN_INTERVAL_MS
		);
		assert_eq!(
			resolve_gc_after_ingest_min_interval_ms(Some("")),
			GC_AFTER_INGEST_MIN_INTERVAL_MS,
			"空串必须回落默认"
		);
		assert_eq!(resolve_gc_after_ingest_min_interval_ms(Some(" 250 ")), 250);
		assert_eq!(
			resolve_gc_after_ingest_min_interval_ms(Some("0")),
			0,
			"0 = 不节流（排障 / 旧行为）"
		);
		assert_eq!(
			resolve_gc_after_ingest_min_interval_ms(Some("-1")),
			GC_AFTER_INGEST_MIN_INTERVAL_MS,
			"负数必须回落默认"
		);
		assert_eq!(
			resolve_gc_after_ingest_min_interval_ms(Some("not-a-number")),
			GC_AFTER_INGEST_MIN_INTERVAL_MS,
			"非法值必须回落默认，而不是关掉节流"
		);
		// 默认值必须为正：`0` 是显式 opt-out，不能成为默认。
		const { assert!(GC_AFTER_INGEST_MIN_INTERVAL_MS > 0, "默认间隔必须为正") };
	}

	/// 轮询步长必须为正且不超过上限（否则满队列时会退化成忙等/长睡）。
	#[test]
	fn store_poll_steps_are_ordered_and_positive() {
		assert!(!STORE_SEND_POLL_STEP.is_zero());
		assert!(!STORE_REPLY_POLL_STEP.is_zero());
		assert!(STORE_SEND_POLL_STEP <= STORE_POLL_STEP_CAP);
		assert!(STORE_REPLY_POLL_STEP <= STORE_POLL_STEP_CAP);
	}

	/// S2：控制面写超时默认有界（5s），env 可覆盖 / 可显式关闭，且被夹到 60s。
	///
	/// 这条契约是"对端不读流不能永久占住入站控制槽位"的数值依据：默认值必须
	/// 存在且为正（`0` 只能是显式排障选项），非法/超大值都不能变成"无界"。
	#[test]
	fn ctrl_write_timeout_is_bounded_by_default_and_env_overridable() {
		assert_eq!(CTRL_WRITE_TIMEOUT, Duration::from_secs(5));
		assert_eq!(parse_ctrl_write_timeout(None), Some(CTRL_WRITE_TIMEOUT));
		assert_eq!(
			parse_ctrl_write_timeout(Some("")),
			Some(CTRL_WRITE_TIMEOUT),
			"空串必须回落默认"
		);
		assert_eq!(
			parse_ctrl_write_timeout(Some(" 250 ")),
			Some(Duration::from_millis(250)),
			"env 值两侧空白必须容忍"
		);
		assert_eq!(
			parse_ctrl_write_timeout(Some("0")),
			None,
			"0 = 显式关闭写超时（只允许排障使用）"
		);
		assert_eq!(
			parse_ctrl_write_timeout(Some("not-a-number")),
			Some(CTRL_WRITE_TIMEOUT),
			"非法值必须回落到默认，而不是关掉超时"
		);
		assert_eq!(
			parse_ctrl_write_timeout(Some("999999999")),
			Some(Duration::from_millis(CTRL_WRITE_TIMEOUT_MAX_MS)),
			"超大值夹到 60s，不能退化成无界"
		);
		// 默认值必须为正：否则"对端不读流"又会变成无界等待。
		const { assert!(!CTRL_WRITE_TIMEOUT.is_zero(), "默认写超时必须为正") };
	}
}
