// cb_core/src/session/dial_policy.rs
//
// §4.4.10 会话骨架：**拨号决策的唯一状态机**（纯逻辑，不做任何 I/O）。
//
// 迁移背景：拨号状态以前散落在 `NetManager` 的三个字段里 ——
//   `pending_dials: HashSet<String>`（防并发拨号）、
//   `backoff_map: HashMap<String, BackoffState>`（失败次数 + 下次重试时间）、
//   `known_peers: HashMap<String, PeerCandidate>`（地址簿）。
// 三者必须一起读才敢决定"这次要不要拨"，于是判定逻辑被复制到了
// `handle_discovery_event` / `maintain_sessions` / `perform_dial` 三处。
// 本模块把三者合并成 `DialPolicy`：**所有**拨号决策都从它的方法里出。
//
// 与历史行为相比只有两条语义变化，都是 §4.4.10 要求的：
//   1. 退避改为 `min(base·2^n, cap) × (1 ± 20% jitter)`（原来是精确的 2^n 秒），
//      抖动避免多端在同一毫秒同时重连（重连风暴）；
//   2. 连续失败达到阈值即**熔断**：不再自动重试，转 `Offline` 并让上层发
//      `PEER_REQUIRES_ATTENTION`（外壳提示用户查网络/策略）。mDNS 再次发现该
//      peer 视为"新时机"（半开）：清熔断、保留失败计数、放行一次拨号。
//
// 地址簿类型是本模块的泛型参数 `C`：`session` 层不允许反向依赖 `net`（`net` 依赖
// `session`，反向引用会成环），因此候选地址由 `net` 侧的 `PeerCandidate` 直接填充。

#![allow(dead_code)] // t18 只交付模块，接线由 net 波次执行；接线完成后删除本行。

use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// 退避基值：首次失败后等待 1 s（与历史行为一致）。
pub(crate) const DEFAULT_BACKOFF_BASE: Duration = Duration::from_secs(1);

/// 退避上限：64 s（历史行为里的 `2^6`）。
pub(crate) const DEFAULT_BACKOFF_CAP: Duration = Duration::from_secs(64);

/// 抖动幅度：`±20%`（§4.4.10）。
pub(crate) const DEFAULT_JITTER_RATIO: f64 = 0.2;

/// 连续失败达到该次数即熔断（转 `Offline` + `PEER_REQUIRES_ATTENTION`）。
///
/// 取 8：退避序列 1/2/4/8/16/32/64/64 s 累计约 191 s，足够覆盖 wifi 切换、对端
/// 重启等瞬时故障；再往后重试的边际收益极低，而外壳会持续看到同一设备反复上下线。
/// 上限是 64 s，第 7 次失败起退避已封顶 —— 阈值放 8 意味着"封顶后再失败一次"才熔断。
pub(crate) const DEFAULT_BREAKER_THRESHOLD: u32 = 8;

/// 已开始拨号后把 `next_retry_ts` 至少推到这么久之后。
///
/// 历史实现（`NetManager::maintain_sessions`）在真正拨号前把重试时间临时推迟 5 s，
/// 避免同一帧里被重复触发。语义不变，只是搬进了决策点。
pub(crate) const RETRY_HOLD_MS: i64 = 5_000;

/// 拨号决策。**只出决策，不执行**：真正 `connect` 由上层的拨号任务做。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DialDecision {
	/// 允许拨号。
	///
	/// `bypass_backoff = true` 表示这次是"发现信号给的新时机"：即使还在退避窗口内
	/// 也放行（历史行为），但**不清**失败计数（若这次又失败，惩罚继续加重）。
	Dial { bypass_backoff: bool },
	/// 该 peer 已经在拨号中：忽略本次触发（双拨防线第一条）。
	AlreadyDialing,
	/// 该 peer 已有 `Online` 会话：忽略。
	AlreadyOnline,
	/// 地址未知（地址簿里没有候选）：等下一次发现。
	NoCandidate,
	/// 熔断已打开：不再自动重试，等下一次发现信号或人工干预。
	CircuitOpen,
	/// 退避未到期：`wait_ms` 之后再来。
	Wait { wait_ms: i64 },
}

/// 一次失败之后的账目结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailureOutcome {
	/// 进入（或延长）退避。
	Backoff {
		/// 连续失败次数（≥ 1）。
		fail_count: u32,
		/// 下次允许重试的时间戳（ms）。
		next_retry_ts_ms: i64,
	},
	/// 达到阈值，熔断。上层应当把该 peer 标成 `Offline` 并发 `PEER_REQUIRES_ATTENTION`。
	CircuitOpen { fail_count: u32 },
}

/// 单个 peer 的拨号状态（地址簿 + 退避 + 熔断合并到一条记录里）。
#[derive(Debug, Clone)]
struct PeerDialState<C> {
	/// 最近一次发现到的候选地址；`None` = 只闻其名、地址未知
	/// （历史 `backoff_map` 里有记录但 `known_peers` 里没有的 peer）。
	candidate: Option<C>,
	/// 连续失败次数（`Online` 时清零）。
	fail_count: u32,
	/// 下次允许自动重试的时间戳（ms）。
	next_retry_ts_ms: i64,
	/// 熔断开关。
	circuit_open: bool,
}

/// 拨号决策点：`pending_dials` + `backoff_map` + `known_peers` 三合一的唯一持有者。
#[derive(Debug)]
pub(crate) struct DialPolicy<C> {
	base: Duration,
	cap: Duration,
	jitter_ratio: f64,
	breaker_threshold: u32,
	peers: HashMap<String, PeerDialState<C>>,
	/// 正在拨号中的 peer（历史 `pending_dials`）。
	pending: HashSet<String>,
	/// 当前 `Online` 的 peer：拨号决策必须知道"已有会话"，否则会双拨。
	online: HashSet<String>,
	/// 抖动用的确定性伪随机源（xorshift64\*）。
	///
	/// 用自带 PRNG 而不是 `rand::OsRng`：①让退避时长可单测（固定种子可复现）；
	/// ②抖动不需要密码学强度，只需要"不同进程/不同端不同相位"。
	rng: u64,
}

impl<C> Default for DialPolicy<C> {
	fn default() -> Self {
		Self::with_params(
			DEFAULT_BACKOFF_BASE,
			DEFAULT_BACKOFF_CAP,
			DEFAULT_JITTER_RATIO,
			DEFAULT_BREAKER_THRESHOLD,
		)
	}
}

impl<C> DialPolicy<C> {
	/// 显式参数（测试与将来的配置项用）。
	pub(crate) fn with_params(
		base: Duration,
		cap: Duration,
		jitter_ratio: f64,
		breaker_threshold: u32,
	) -> Self {
		debug_assert!((0.0..1.0).contains(&jitter_ratio));
		debug_assert!(breaker_threshold >= 1);
		Self {
			base,
			cap,
			jitter_ratio,
			breaker_threshold,
			peers: HashMap::new(),
			pending: HashSet::new(),
			online: HashSet::new(),
			// 固定初值：可复现；相位差异由 `set_jitter_seed` 提供。
			rng: 0x9E37_79B9_7F4A_7C15,
		}
	}

	/// 设置抖动种子（生产按端/进程设置，测试里固定即可复现）。
	pub(crate) fn set_jitter_seed(&mut self, seed: u64) {
		self.rng = if seed == 0 {
			0x9E37_79B9_7F4A_7C15
		} else {
			seed
		};
	}

	/// xorshift64\*：返回 `[0, 1)` 的均匀采样。
	#[allow(clippy::cast_precision_loss)] // u64 → f64 只用于抖动采样，精度要求 << 53 bit
	fn next_unit(&mut self) -> f64 {
		let mut x = self.rng;
		x ^= x >> 12;
		x ^= x << 25;
		x ^= x >> 27;
		self.rng = x;
		let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
		// 取高 53 位映射到 [0,1)。
		(v >> 11) as f64 / (1u64 << 53) as f64
	}

	/// 抖动后的退避时长（ms）：`min(base·2^n, cap) × (1 ± jitter_ratio)`。
	///
	/// `fail_count` 是**已发生的连续失败次数**（≥ 1）：第 1 次失败用 `base`，第 2 次
	/// 用 `base·2`，依此类推，封顶 `cap`；然后再乘一次 `(1 ± jitter)`。结果至少 1 ms。
	#[allow(clippy::cast_precision_loss)] // 退避时长是毫秒级的"人类时间"，不需要 53 bit 精度
	pub(crate) fn backoff_delay_ms(&mut self, fail_count: u32) -> i64 {
		let exp = fail_count.saturating_sub(1).min(31);
		let raw_ms = self.base.as_millis() as u64;
		let cap_ms = self.cap.as_millis() as u64;
		let scaled = raw_ms.saturating_mul(1u64 << exp).min(cap_ms);
		let base = i64::try_from(scaled).unwrap_or(i64::MAX);
		// u ∈ [0,1) → (u*2-1) ∈ [-1,1) → 乘 jitter_ratio 得 [-ratio, +ratio)。
		let factor = 1.0 + self.jitter_ratio * (self.next_unit() * 2.0 - 1.0);
		let jittered = (base as f64 * factor).round();
		if jittered < 1.0 {
			1
		} else {
			jittered as i64
		}
	}

	/// 发现到一个候选地址（历史 `handle_discovery_event` 的地址簿写入 + 拨号判定）。
	///
	/// 判定顺序与历史实现一致：地址簿先更新（地址/端口可能变），然后
	/// `Online` / 拨号中 → 忽略；否则发现信号视为"新时机"：清熔断（半开），
	/// 允许绕过退避窗口，但保留失败计数。
	pub(crate) fn observe_peer(&mut self, device_id: &str, candidate: C) -> DialDecision {
		// 地址簿始终刷新（对端端口/地址可能变）；熔断中收到新发现信号 = 新时机（半开），
		// 保留 fail_count。这里必须走 entry API：`match get_mut(..) { None => insert(..) }`
		// 的两条分支会同时借用 `self.peers`（E0502）。
		match self.peers.entry(device_id.to_string()) {
			std::collections::hash_map::Entry::Occupied(mut occupied) => {
				let entry = occupied.get_mut();
				entry.candidate = Some(candidate);
				entry.circuit_open = false;
			}
			std::collections::hash_map::Entry::Vacant(vacant) => {
				vacant.insert(PeerDialState {
					candidate: Some(candidate),
					fail_count: 0,
					next_retry_ts_ms: 0,
					circuit_open: false,
				});
			}
		}
		if self.online.contains(device_id) {
			return DialDecision::AlreadyOnline;
		}
		if self.pending.contains(device_id) {
			return DialDecision::AlreadyDialing;
		}
		DialDecision::Dial {
			bypass_backoff: true,
		}
	}

	/// 非发现触发的拨号请求（例如壳主动"连接此设备"）：遵守退避窗口。
	pub(crate) fn request_dial(&mut self, device_id: &str, now_ms: i64) -> DialDecision {
		if self.online.contains(device_id) {
			return DialDecision::AlreadyOnline;
		}
		if self.pending.contains(device_id) {
			return DialDecision::AlreadyDialing;
		}
		let Some(entry) = self.peers.get(device_id) else {
			return DialDecision::NoCandidate;
		};
		if entry.candidate.is_none() {
			return DialDecision::NoCandidate;
		}
		if entry.circuit_open {
			return DialDecision::CircuitOpen;
		}
		if now_ms < entry.next_retry_ts_ms {
			return DialDecision::Wait {
				wait_ms: entry.next_retry_ts_ms.saturating_sub(now_ms),
			};
		}
		DialDecision::Dial {
			bypass_backoff: false,
		}
	}

	/// 标记"开始拨号"（历史 `pending_dials.insert` + 把 `next_retry_ts` 临时推后）。
	///
	/// 只有**失败过**的 peer 才会被推后 5 s：历史实现里那个 hold 位于
	/// `maintain_sessions` 的重试分支（只遍历 `backoff_map`），首次拨号没有它；
	/// 这里保留同一语义，否则新发现的对端会先被当成 `Backoff` 展示给外壳。
	pub(crate) fn begin_dial(&mut self, device_id: &str, now_ms: i64) {
		self.pending.insert(device_id.to_string());
		if let Some(entry) = self.peers.get_mut(device_id) {
			if entry.fail_count > 0 {
				let hold = now_ms.saturating_add(RETRY_HOLD_MS);
				if entry.next_retry_ts_ms < hold {
					entry.next_retry_ts_ms = hold;
				}
			}
		}
	}

	/// 一次拨号/握手失败：清 pending、加失败计数、算退避，够阈值就熔断。
	///
	/// 未知 peer（地址簿里没有）也会建账：与历史 `backoff_map.entry(...)` 一致 ——
	/// 只是没有候选地址，所以永远不会被 `due_retries` 选中。
	pub(crate) fn on_failure(&mut self, device_id: &str, now_ms: i64) -> FailureOutcome {
		self.pending.remove(device_id);
		self.online.remove(device_id);
		let fail_count = self
			.peers
			.get(device_id)
			.map_or(1, |e| e.fail_count.saturating_add(1));
		let delay_ms = self.backoff_delay_ms(fail_count);
		let threshold = self.breaker_threshold;
		let entry = self
			.peers
			.entry(device_id.to_string())
			.or_insert_with(|| PeerDialState {
				candidate: None,
				fail_count: 0,
				next_retry_ts_ms: 0,
				circuit_open: false,
			});
		entry.fail_count = fail_count;
		if fail_count >= threshold {
			entry.circuit_open = true;
			// 熔断后不再自动重试：时间戳推到不可达，语义上"无下次"。
			entry.next_retry_ts_ms = i64::MAX;
			FailureOutcome::CircuitOpen { fail_count }
		} else {
			entry.next_retry_ts_ms = now_ms.saturating_add(delay_ms);
			FailureOutcome::Backoff {
				fail_count,
				next_retry_ts_ms: entry.next_retry_ts_ms,
			}
		}
	}

	/// 会话成功进入 `Online`：清零退避与熔断（历史 `maintain_sessions` 的 A 步骤）。
	pub(crate) fn on_online(&mut self, device_id: &str) {
		self.pending.remove(device_id);
		self.online.insert(device_id.to_string());
		if let Some(entry) = self.peers.get_mut(device_id) {
			entry.fail_count = 0;
			entry.next_retry_ts_ms = 0;
			entry.circuit_open = false;
		}
	}

	/// 会话死亡（历史 `maintain_sessions` 的 B 步骤）：按"一次失败"记账。
	pub(crate) fn on_session_gone(&mut self, device_id: &str, now_ms: i64) -> FailureOutcome {
		self.online.remove(device_id);
		self.on_failure(device_id, now_ms)
	}

	/// 退避到期、该自动重连的 peer（历史 `maintain_sessions` 的 C 步骤扫描）。
	///
	/// 只返回**可拨**的 `(device_id, 候选地址)`；`Online` / 拨号中 / 熔断 / 未到期 /
	/// 从未失败过 / 地址未知 一律不返回。调用方拿到后应当先 `begin_dial` 再真正拨号。
	pub(crate) fn due_retries(&self, now_ms: i64) -> Vec<(String, C)>
	where
		C: Clone,
	{
		let mut out = Vec::new();
		for (device_id, entry) in &self.peers {
			if entry.circuit_open || entry.fail_count == 0 {
				continue;
			}
			if self.online.contains(device_id) || self.pending.contains(device_id) {
				continue;
			}
			if now_ms < entry.next_retry_ts_ms {
				continue;
			}
			let Some(candidate) = entry.candidate.as_ref() else {
				continue;
			};
			out.push((device_id.clone(), candidate.clone()));
		}
		out.sort_by(|a, b| a.0.cmp(&b.0));
		out
	}

	/// 地址簿里的所有 peer id（历史 `known_peers.keys()`；含"地址未知但有失败记录"的）。
	pub(crate) fn known_peer_ids(&self) -> Vec<String> {
		let mut ids: Vec<String> = self.peers.keys().cloned().collect();
		ids.sort_unstable();
		ids
	}

	/// 该 peer 的候选地址（历史 `known_peers.get(..)`）。
	pub(crate) fn candidate(&self, device_id: &str) -> Option<&C> {
		self.peers.get(device_id).and_then(|e| e.candidate.as_ref())
	}

	/// 连续失败次数（诊断/事件用）。
	pub(crate) fn fail_count(&self, device_id: &str) -> u32 {
		self.peers.get(device_id).map_or(0, |e| e.fail_count)
	}

	/// 熔断是否打开（诊断/事件用）。
	pub(crate) fn is_circuit_open(&self, device_id: &str) -> bool {
		self.peers.get(device_id).is_some_and(|e| e.circuit_open)
	}

	/// 是否正在拨号。
	pub(crate) fn is_pending(&self, device_id: &str) -> bool {
		self.pending.contains(device_id)
	}

	/// 是否已有 `Online` 会话。
	pub(crate) fn is_online(&self, device_id: &str) -> bool {
		self.online.contains(device_id)
	}

	/// 下次允许自动重试的时间戳（诊断用；熔断后为 `i64::MAX`）。
	pub(crate) fn next_retry_ts_ms(&self, device_id: &str) -> Option<i64> {
		self.peers.get(device_id).map(|e| e.next_retry_ts_ms)
	}
}

#[cfg(test)]
mod tests;
