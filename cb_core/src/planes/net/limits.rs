// cb_core/src/planes/net/limits.rs
//
// t34（G4b）：从 `cb_core/src/net/` 整体迁入 `planes::net`（纯移动，零行为变更）。
//
// t27（G4a）机械拆分：入站会话上限与 net runtime worker 数的常量 / 环境变量解析
// （纯函数，可 socket-free 单测）。原样搬自 `net.rs`（零行为变更）。

/// 本进程同时保留的**入站**数据会话上限。
///
/// 数据端口是公开监听的，认证前的连接也会占用一个会话槽位/一次握手 CPU。
/// 控制连接有既有上限（每设备一条 + 退避），数据连接没有天然上限，因此这里
/// 再加一道资源闸门：超过上限的新连接直接 close（不影响已有传输）。
pub(super) const MAX_INBOUND_DATA_SESSIONS: usize = 64;

/// 本进程同时保留的**入站控制**会话上限（F4.1）。
///
/// 控制端口是公开监听的：旧实现把每个 accept 到的连接无条件塞进 `sessions`，
/// 而认证前既不占数据会话配额，又能在 `Handshaking` 里停留任意久（Ping 会刷新
/// 活动时间）。攻击者因此可以开 N 条 TCP/QUIC 连接耗尽 fd/内存/握手 CPU。
/// 64 与数据会话同量级：正常家庭/办公场景的 peer 数远低于此，超出的新连接直接
/// close，已有连接与已建立的数据传输不受影响。
pub(super) const MAX_INBOUND_CONTROL_SESSIONS: usize = 64;

/// 环境变量：覆盖入站控制会话上限（`CB_MAX_CONTROL_SESSIONS`）。
pub(super) const MAX_CONTROL_SESSIONS_ENV: &str = "CB_MAX_CONTROL_SESSIONS";

/// 环境变量可配置的上限范围：0 会被夹到 1（拒绝所有新连接没有意义且会锁死
/// 网络），上限 1024 防止把保护配置成无界。
const MAX_CONTROL_SESSIONS_MIN: usize = 1;
const MAX_CONTROL_SESSIONS_MAX: usize = 1024;

/// 解析 `CB_MAX_CONTROL_SESSIONS`（纯函数，便于单测）。
///
/// 未设置 / 空串 / 非法值 → `default`；合法整数夹到
/// `[MAX_CONTROL_SESSIONS_MIN, MAX_CONTROL_SESSIONS_MAX]`。
pub(super) fn resolve_max_control_sessions(raw: Option<&str>, default: usize) -> usize {
	let Some(raw) = raw else {
		return default;
	};
	let trimmed = raw.trim();
	if trimmed.is_empty() {
		return default;
	}
	match trimmed.parse::<usize>() {
		Ok(value) => value.clamp(MAX_CONTROL_SESSIONS_MIN, MAX_CONTROL_SESSIONS_MAX),
		Err(_) => default,
	}
}

/// 入站控制会话槽位判定：当前数量达到上限后必须拒绝新连接。
pub(super) fn control_session_slot_available(current: usize, max: usize) -> bool {
	current < max
}

/// 覆盖 NetManager runtime worker 数的环境变量。
///
/// 存在的原因有两个：
/// 1. **单机多 Core 实验**：同一台机器上并行跑 hub + 多个 peer 时，每个 Core
///    默认最多 8 个 worker（5 个 Core 就是 40 个线程），线程创建/调度开销会和
///    被测传输路径混在一起，很难判断“多 endpoint 是否更快”到底是传输收益还是
///    CPU 争抢的副作用。显式固定 worker 数，才能把实验的线程预算压到相对
///    CPU 容量明显不饱和的水平，只比较传输路径本身。
/// 2. **低核设备**：需要比 `available_parallelism` 推断更保守的线程预算时，
///    可以直接固定一个更小的值。
///
/// 语义：未设置 / 空串 / 非法值 → 维持原行为
/// `available_parallelism().map_or(2, |n| n.get().clamp(2, 8))`；合法整数夹到
/// `[1, 16]`（允许 1 个 worker 的极端低功耗配置，也允许 16 作为实验上限）。
const QUIC_WORKERS_ENV: &str = "CB_QUIC_WORKERS";
const QUIC_WORKERS_MIN: usize = 1;
const QUIC_WORKERS_MAX: usize = 16;

/// 默认 worker 数：与引入 `CB_QUIC_WORKERS` 之前完全一致。
fn default_worker_threads() -> usize {
	std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 8))
}

/// 解析 `CB_QUIC_WORKERS`（纯函数，便于单测）。
///
/// `None`/空串/非法值返回 `default`（保持历史行为）；合法整数夹到
/// `[QUIC_WORKERS_MIN, QUIC_WORKERS_MAX]`。
fn resolve_worker_threads(raw: Option<&str>, default: usize) -> usize {
	let Some(raw) = raw else {
		return default;
	};
	let trimmed = raw.trim();
	if trimmed.is_empty() {
		return default;
	}
	match trimmed.parse::<usize>() {
		Ok(value) => value.clamp(QUIC_WORKERS_MIN, QUIC_WORKERS_MAX),
		Err(_) => default,
	}
}

/// 读取一次环境变量并解析；非法值 / 越界值打印一行提示，避免“配置了但没生效”
/// 却毫无线索（与 `transport::ports` 的 `CB_QUIC_DATA_ENDPOINTS` 处理风格一致）。
pub(super) fn worker_threads_from_env() -> usize {
	let default = default_worker_threads();
	let raw = std::env::var(QUIC_WORKERS_ENV).ok();
	let workers = resolve_worker_threads(raw.as_deref(), default);
	if let Some(raw) = raw.as_deref() {
		let trimmed = raw.trim();
		let parsed = trimmed.parse::<usize>().ok();
		if parsed.is_none() && !trimmed.is_empty() {
			eprintln!(
				"[NetManager] {QUIC_WORKERS_ENV}={raw:?} 不是合法整数，使用默认 {default} 个 worker"
			);
		} else if parsed.is_some_and(|value| value != workers) {
			eprintln!(
				"[NetManager] {QUIC_WORKERS_ENV}={raw:?} 已夹到 {workers}（允许范围 \
				 {QUIC_WORKERS_MIN}..={QUIC_WORKERS_MAX}）"
			);
		}
	}
	workers
}

#[cfg(test)]
mod tests {
	use super::{
		control_session_slot_available, default_worker_threads, resolve_max_control_sessions,
		resolve_worker_threads, MAX_CONTROL_SESSIONS_MAX, MAX_INBOUND_CONTROL_SESSIONS,
	};

	/// `CB_QUIC_WORKERS` 的解析契约：未设置/空串/非法值保持历史默认，
	/// 合法整数夹到 1..=16（单机多 Core 实验需要 2~3，低功耗设备可能用 1）。
	#[test]
	fn quic_workers_env_parsing_defaults_clamps_and_applies() {
		// 未设置 / 空串 / 非法值 → 调用方传入的默认值（原行为）。
		assert_eq!(resolve_worker_threads(None, 8), 8);
		assert_eq!(resolve_worker_threads(Some(""), 8), 8);
		assert_eq!(resolve_worker_threads(Some("   "), 8), 8);
		assert_eq!(resolve_worker_threads(Some("jumbo"), 8), 8);
		assert_eq!(resolve_worker_threads(Some("-1"), 8), 8);
		assert_eq!(resolve_worker_threads(Some("2.5"), 8), 8);

		// 合法值原样采用（允许前后空白）。
		assert_eq!(resolve_worker_threads(Some("1"), 8), 1);
		assert_eq!(resolve_worker_threads(Some(" 2 "), 8), 2);
		assert_eq!(resolve_worker_threads(Some("3"), 8), 3);
		assert_eq!(resolve_worker_threads(Some("16"), 8), 16);

		// 越界夹取：0 -> 1，>16 -> 16。
		assert_eq!(resolve_worker_threads(Some("0"), 8), 1);
		assert_eq!(resolve_worker_threads(Some("17"), 8), 16);
		assert_eq!(resolve_worker_threads(Some("999999"), 8), 16);

		// 默认值本身仍落在历史区间 2..=8 内（环境无关的不变量）。
		assert!((2..=8).contains(&default_worker_threads()));
	}

	/// F4.1：`CB_MAX_CONTROL_SESSIONS` 解析契约（未设置/空/非法 → 默认，
	/// 合法值夹到 1..=1024；0 不能被解释为“拒绝所有连接”）。
	#[test]
	fn max_control_sessions_env_parsing_defaults_and_clamps() {
		assert_eq!(
			resolve_max_control_sessions(None, MAX_INBOUND_CONTROL_SESSIONS),
			MAX_INBOUND_CONTROL_SESSIONS
		);
		assert_eq!(
			resolve_max_control_sessions(Some(""), MAX_INBOUND_CONTROL_SESSIONS),
			MAX_INBOUND_CONTROL_SESSIONS
		);
		assert_eq!(
			resolve_max_control_sessions(Some("  "), MAX_INBOUND_CONTROL_SESSIONS),
			MAX_INBOUND_CONTROL_SESSIONS
		);
		assert_eq!(
			resolve_max_control_sessions(Some("many"), MAX_INBOUND_CONTROL_SESSIONS),
			MAX_INBOUND_CONTROL_SESSIONS
		);
		assert_eq!(
			resolve_max_control_sessions(Some("-1"), MAX_INBOUND_CONTROL_SESSIONS),
			MAX_INBOUND_CONTROL_SESSIONS
		);

		assert_eq!(resolve_max_control_sessions(Some("1"), 64), 1);
		assert_eq!(resolve_max_control_sessions(Some(" 8 "), 64), 8);
		assert_eq!(resolve_max_control_sessions(Some("64"), 64), 64);
		// 0 与超大值都夹到安全范围：既不锁死网络，也不退化成无界。
		assert_eq!(resolve_max_control_sessions(Some("0"), 64), 1);
		assert_eq!(
			resolve_max_control_sessions(Some("999999"), 64),
			MAX_CONTROL_SESSIONS_MAX
		);
		assert_eq!(MAX_INBOUND_CONTROL_SESSIONS, 64);
	}

	/// F4.1：第 `max` 条入站控制连接必须被拒绝；死亡回收后名额重新可用。
	#[test]
	fn inbound_control_session_slot_is_capped_and_reusable() {
		let max = MAX_INBOUND_CONTROL_SESSIONS;
		for current in 0..max {
			assert!(
				control_session_slot_available(current, max),
				"已有 {current} 条入站控制会话时应允许新连接"
			);
		}
		assert!(
			!control_session_slot_available(max, max),
			"达到上限后必须拒绝新连接"
		);
		assert!(!control_session_slot_available(max + 1, max));
		// 会话死亡后计数下降，名额可复用（retain 之后 current 会变小）。
		assert!(control_session_slot_available(max - 1, max));
	}
}
