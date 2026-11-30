//! §4.4.10 / §4.4.1 I6：`TransferState` 生命周期状态机的 **model-based** 回归（crate 内）。
//!
//! # 为什么这条测试必须在 crate 内
//!
//! `TransferState` / `TransferRegistry` / `TransferEffects` 全是 `pub(crate)`，
//! 集成层只能经 `Core::__test_transfer_finish` 观测到**终态收口**，看不见
//! 「合法转移 / 非法转移」本身 —— 而这正是本仓「门禁看不见的洞」的一类。
//! 公共面上那半份模型在 `cb_core/tests/transfer_state_model.rs`（终态幂等 + 效果 +
//! 非法输入）；本文件管**转移表**与**注册表**的完整性。
//!
//! # 覆盖（逐条对应任务要求）
//!
//! 1. **合法转移全通过**：参考表（[`model_allows`]，手写逐条，故意不复用
//!    `can_transition_to`）与实现在 7×7=49 对上逐对比较，并锁定「12 允许 / 37 拒绝」
//!    的规模 —— 表一旦被改动（多加一条捷径、少一条提前结束）立刻红。
//! 2. **非法转移全拒绝**：`TransferRegistry::transition` 拒绝时必须是
//!    `IllegalTransition{from,to}` **且不改状态**（不"猜测纠正"）；未登记的 id 是
//!    `UnknownTransfer`，两者不得混淆。
//! 3. **六个结束路径幂等**：从**每一个可达非终态**出发，用 6 条结束路径撞同一个
//!    `transfer_id`，只有第一条生效；事件 / tmp / `present` 恰好按第一条的结论执行
//!    一次，槽位回收，`finished` 只加 1。
//! 4. **model walk**：对长度 ≤ [`WALK_DEPTH`] 的全部迁移序列做 DFS，注册表状态必须
//!    逐步等于模型状态（路径相关，能抓住"某条边只在特定来路上被放行"的错误）。
//!
//! 参考模型的写法刻意与实现不同：实现是 `matches!` 的模式表，模型是「两条规则 +
//! 一张四步前进表」，两边独立取错时大概率不会错成同一个样子。

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Mutex;

use super::super::registry::{RegistryError, TransferEffects};
use super::super::{TransferOutcome, TransferRegistry, TransferState};

use crate::api::error::ErrorCode;
use crate::api::events::CoreEvent;

// ---------------------------------------------------------------------------
// 参考模型
// ---------------------------------------------------------------------------

/// 全部阶段（顺序无关，仅用于穷举）。
const ALL_STATES: [TransferState; 7] = [
	TransferState::Planned,
	TransferState::Negotiating,
	TransferState::Streaming,
	TransferState::Finalizing,
	TransferState::Committed,
	TransferState::Failed,
	TransferState::Cancelled,
];

/// 未收口的四个阶段（可以继续迁移，也可以提前结束）。
const NON_TERMINAL: [TransferState; 4] = [
	TransferState::Planned,
	TransferState::Negotiating,
	TransferState::Streaming,
	TransferState::Finalizing,
];

/// 正常推进的四步（参考表：每次只准前进一级）。
const FORWARD: [(TransferState, TransferState); 4] = [
	(TransferState::Planned, TransferState::Negotiating),
	(TransferState::Negotiating, TransferState::Streaming),
	(TransferState::Streaming, TransferState::Finalizing),
	(TransferState::Finalizing, TransferState::Committed),
];

/// model walk 的序列长度上界（7^4 = 2401 条，覆盖深度足够且跑得飞快）。
const WALK_DEPTH: usize = 4;

fn model_terminal(state: TransferState) -> bool {
	matches!(
		state,
		TransferState::Committed | TransferState::Failed | TransferState::Cancelled
	)
}

/// 参考模型：`from → to` 是否允许。两条规则 + 一张四步前进表。
fn model_allows(from: TransferState, to: TransferState) -> bool {
	if model_terminal(from) {
		return false;
	}
	if matches!(to, TransferState::Failed | TransferState::Cancelled) {
		return true;
	}
	FORWARD.contains(&(from, to))
}

/// 三种结束结论（参考模型的输入字母表）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
	Committed,
	Failed,
	Cancelled,
}

impl Outcome {
	fn terminal(self) -> TransferState {
		match self {
			Self::Committed => TransferState::Committed,
			Self::Failed => TransferState::Failed,
			Self::Cancelled => TransferState::Cancelled,
		}
	}

	fn to_outcome(self) -> TransferOutcome {
		match self {
			Self::Committed => TransferOutcome::Committed,
			Self::Failed => TransferOutcome::Failed {
				code: ErrorCode::IoError,
				message: Some("injected by state_model".to_string()),
			},
			Self::Cancelled => TransferOutcome::Cancelled {
				reason: "injected by state_model".to_string(),
			},
		}
	}

	/// 只有成功才允许把 `content_cache.present` 翻成正。
	fn marks_present(self) -> bool {
		matches!(self, Self::Committed)
	}

	/// 成功侧不发传输事件；失败/取消各发一条。
	fn event_name(self) -> Option<&'static str> {
		match self {
			Self::Committed => None,
			Self::Failed => Some("TRANSFER_FAILED"),
			Self::Cancelled => Some("TRANSFER_CANCELLED"),
		}
	}
}

/// 收口参考模型：`未收口 → 已收口`，只有第一次生效。
#[derive(Debug)]
struct EndModel {
	state: TransferState,
	finished: bool,
}

impl EndModel {
	fn new(state: TransferState) -> Self {
		Self {
			state,
			finished: false,
		}
	}

	/// 喂一条结束路径，返回模型期望的「本次是否生效」。
	fn expect(&mut self, outcome: Outcome) -> bool {
		if self.finished || !model_allows(self.state, outcome.terminal()) {
			return false;
		}
		self.finished = true;
		self.state = outcome.terminal();
		true
	}
}

// ---------------------------------------------------------------------------
// 效果记录器（`TransferEffects` 的假实现：一个副作用都不往真实执行体里写）
// ---------------------------------------------------------------------------

#[derive(Default)]
struct RecordingEffects {
	events: Mutex<Vec<&'static str>>,
	removed: Mutex<Vec<PathBuf>>,
	cache: Mutex<Vec<(String, bool)>>,
}

impl TransferEffects for RecordingEffects {
	fn emit(&self, event: CoreEvent) {
		// 只记录 §4.5.6 的 type 名：`finish_transfer` 是传输类事件的唯一生产者，
		// 它只该发这两个变体，别的都算违约。
		let name = match &event {
			CoreEvent::TransferFailed { .. } => "TRANSFER_FAILED",
			CoreEvent::TransferCancelled { .. } => "TRANSFER_CANCELLED",
			other => panic!("finish_transfer 不得发非传输事件: {other:?}"),
		};
		self.events.lock().unwrap().push(name);
	}

	fn remove_tmp(&self, path: PathBuf) {
		self.removed.lock().unwrap().push(path);
	}

	fn set_cache_present(&self, cache_sha256: String, present: bool) {
		self.cache.lock().unwrap().push((cache_sha256, present));
	}
}

impl RecordingEffects {
	fn events(&self) -> Vec<&'static str> {
		self.events.lock().unwrap().clone()
	}

	fn removed(&self) -> Vec<PathBuf> {
		self.removed.lock().unwrap().clone()
	}

	fn cache(&self) -> Vec<(String, bool)> {
		self.cache.lock().unwrap().clone()
	}
}

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

const TRANSFER_ID: &str = "model-transfer";

fn model_sha() -> String {
	"a".repeat(64)
}

fn model_tmp_paths() -> Vec<PathBuf> {
	vec![
		PathBuf::from("/tmp/model-a.part"),
		PathBuf::from("/tmp/model-b.part"),
	]
}

/// 把一张新注册的传输推进到 `state`（只能沿合法前进路径；终态由收口产生）。
fn registry_at(state: TransferState) -> TransferRegistry {
	let mut registry = TransferRegistry::new();
	assert!(
		registry.register(TRANSFER_ID, None, model_tmp_paths(), Some(model_sha())),
		"首次登记必须返回 true"
	);
	assert_eq!(registry.state(TRANSFER_ID), Some(TransferState::Planned));
	for next in forward_path_to(state) {
		registry
			.transition(TRANSFER_ID, *next)
			.expect("参考表里的前进步骤必须被接受");
	}
	assert_eq!(registry.state(TRANSFER_ID), Some(state));
	registry
}

/// 从 `Planned` 走到 `state` 需要经过的前进步骤。
fn forward_path_to(state: TransferState) -> &'static [TransferState] {
	match state {
		TransferState::Planned => &[],
		TransferState::Negotiating => &[TransferState::Negotiating],
		TransferState::Streaming => &[TransferState::Negotiating, TransferState::Streaming],
		TransferState::Finalizing => &[
			TransferState::Negotiating,
			TransferState::Streaming,
			TransferState::Finalizing,
		],
		other => panic!("{other:?} 不是可达的前进目标（终态只能由 finish_transfer 产生）"),
	}
}

/// 全部迁移序列（长度 `depth`，字母表 = 全部阶段）。
fn transition_sequences(depth: usize) -> Vec<Vec<TransferState>> {
	let mut acc = vec![Vec::new()];
	for _ in 0..depth {
		let mut next = Vec::with_capacity(acc.len() * ALL_STATES.len());
		for prefix in &acc {
			for state in ALL_STATES {
				let mut sequence = prefix.clone();
				sequence.push(state);
				next.push(sequence);
			}
		}
		acc = next;
	}
	acc
}

// ---------------------------------------------------------------------------
// 用例
// ---------------------------------------------------------------------------

/// 1) 合法转移全通过 / 非法转移全拒绝：7×7 全矩阵与参考表逐对一致。
#[test]
fn transition_table_matches_the_reference_model_for_every_pair() {
	let mut allowed = 0_usize;
	for from in ALL_STATES {
		assert_eq!(
			from.is_terminal(),
			model_terminal(from),
			"is_terminal 与参考模型不一致：{from:?}"
		);
		for to in ALL_STATES {
			let expected = model_allows(from, to);
			assert_eq!(
				from.can_transition_to(to),
				expected,
				"迁移表与参考模型不一致：{from:?} -> {to:?}"
			);
			if expected {
				allowed += 1;
			}
		}
	}

	// 12 = 4 步正常推进 + 4 个非终态 × 2 个提前结束；其余 37 对一律拒绝。
	assert_eq!(allowed, 12, "允许的迁移数变了（参考值 = 12）");
	assert_eq!(
		ALL_STATES.len() * ALL_STATES.len() - allowed,
		37,
		"拒绝的迁移数变了（参考值 = 37）"
	);

	// 阶段名是日志/事件的稳定投影：不许两个阶段共用一个名字。
	let names: BTreeSet<&'static str> = ALL_STATES.map(TransferState::as_str).into();
	assert_eq!(names.len(), ALL_STATES.len(), "每个阶段必须有唯一名字");
}

/// 2) 注册表：非法迁移一律 `IllegalTransition` 且**不改状态**；未登记是另一种错误。
#[test]
fn registry_rejects_every_illegal_transition_without_moving_the_state() {
	// 未登记 ≠ 非法迁移：两者必须可区分（否则调用方无法判断"该重建还是该修 bug"）。
	let mut empty = TransferRegistry::new();
	assert_eq!(
		empty.transition("never-registered", TransferState::Negotiating),
		Err(RegistryError::UnknownTransfer)
	);

	for from in NON_TERMINAL {
		for to in ALL_STATES {
			let mut registry = registry_at(from);
			let result = registry.transition(TRANSFER_ID, to);
			if model_allows(from, to) {
				assert_eq!(result, Ok(()), "参考表允许的迁移被拒绝：{from:?} -> {to:?}");
				assert_eq!(
					registry.state(TRANSFER_ID),
					Some(to),
					"合法迁移后状态必须前进：{from:?} -> {to:?}"
				);
			} else {
				assert_eq!(
					result,
					Err(RegistryError::IllegalTransition { from, to }),
					"参考表禁止的迁移必须被拒绝：{from:?} -> {to:?}"
				);
				assert_eq!(
					registry.state(TRANSFER_ID),
					Some(from),
					"非法迁移不得改状态（不做猜测纠正）：{from:?} -> {to:?}"
				);
			}
		}
	}
}

/// 3) 六个结束路径幂等：从每个可达非终态出发，6 条路径撞一起只有第一条生效。
#[test]
fn six_end_paths_apply_exactly_once_from_every_reachable_state() {
	// 生产里的 6 条结束路径（见 registry.rs 头注释）：正常提交 / 对端取消 /
	// 本地取消 / 超时 / 写盘失败 / 越界。
	const SIX_PATHS: [Outcome; 6] = [
		Outcome::Committed,
		Outcome::Cancelled,
		Outcome::Cancelled,
		Outcome::Failed,
		Outcome::Failed,
		Outcome::Committed,
	];

	for from in NON_TERMINAL {
		for start in 0..SIX_PATHS.len() {
			// 轮转顺序：保证「第一条生效」不是只对某一种排列成立。
			let paths: Vec<Outcome> = (0..SIX_PATHS.len())
				.map(|offset| SIX_PATHS[(start + offset) % SIX_PATHS.len()])
				.collect();

			let effects = RecordingEffects::default();
			let mut registry = registry_at(from);
			let mut model = EndModel::new(from);

			let mut winners = Vec::new();
			for outcome in &paths {
				let expected = model.expect(*outcome);
				let actual = registry.finish_transfer(TRANSFER_ID, &outcome.to_outcome(), &effects);
				assert_eq!(
					actual, expected,
					"从 {from:?} 出发、顺序 {paths:?}：{outcome:?} 的收口结果与参考模型不符"
				);
				if actual {
					winners.push(*outcome);
				}
			}

			assert_eq!(
				winners.len(),
				1,
				"6 条结束路径只能有一条生效（从 {from:?} 出发，顺序 {paths:?}）"
			);
			let winner = winners[0];

			// 效果恰好一次，且按生效结论的形状。
			let expected_events: Vec<&'static str> = winner.event_name().into_iter().collect();
			assert_eq!(
				effects.events(),
				expected_events,
				"从 {from:?} 出发：winner={winner:?} 的事件必须恰好一条且类型正确"
			);
			assert_eq!(
				effects.removed(),
				model_tmp_paths(),
				"从 {from:?} 出发：两条 tmp 必须各删一次（不重复、不漏）"
			);
			assert_eq!(
				effects.cache(),
				vec![(model_sha(), winner.marks_present())],
				"从 {from:?} 出发：present 的修正必须恰好一次，且只由成功置正"
			);

			// I6 的收口语义：终态槽位回收，计数只加一。
			assert!(
				!registry.contains(TRANSFER_ID),
				"收口后槽位必须回收（否则 permit/tmp 会被重复释放）"
			);
			assert_eq!(registry.state(TRANSFER_ID), None);
			assert_eq!(registry.active(), 0);
			assert_eq!(registry.finished(), 1);
		}
	}
}

/// 3b) 终态不可经 `transition` 进入收口：`Committed` 只允许从 `Finalizing` 一步过来。
///
/// 这是「六个结束路径」之外最容易写错的一条边：把 `Committed` 当成"任意阶段都能落"会
/// 让未协商/未校验哈希的传输直接变成成功。
#[test]
fn committed_is_only_reachable_from_finalizing() {
	for from in ALL_STATES {
		let expected = from == TransferState::Finalizing;
		assert_eq!(
			from.can_transition_to(TransferState::Committed),
			expected,
			"{from:?} -> Committed 的允许性不符参考表"
		);
	}

	let effects = RecordingEffects::default();
	for from in NON_TERMINAL {
		if from == TransferState::Finalizing {
			continue;
		}
		let mut registry = registry_at(from);
		assert!(
			!registry.finish_transfer(TRANSFER_ID, &TransferOutcome::Committed, &effects),
			"从 {from:?} 直接提交必须被拒绝"
		);
		assert!(
			effects.events().is_empty()
				&& effects.cache().is_empty()
				&& effects.removed().is_empty(),
			"被拒绝的提交不得产生任何效果（{from:?}）"
		);
		// 槽位没被吞掉：失败的提交是 no-op，不是"已收口"。
		assert!(
			registry.contains(TRANSFER_ID),
			"{from:?} 上的被拒提交不得回收槽位"
		);
	}
}

/// 4) model walk：全部长度 ≤ `WALK_DEPTH` 的迁移序列，注册表状态逐步等于模型状态。
#[test]
fn every_transition_sequence_keeps_the_registry_equal_to_the_model() {
	let sequences = transition_sequences(WALK_DEPTH);
	assert_eq!(
		sequences.len(),
		7_usize.pow(WALK_DEPTH as u32),
		"序列空间大小必须等于 7^{WALK_DEPTH}"
	);

	for sequence in &sequences {
		let mut registry = registry_at(TransferState::Planned);
		let mut model_state = TransferState::Planned;

		for (step, next) in sequence.iter().enumerate() {
			let expected_ok = model_allows(model_state, *next);
			let result = registry.transition(TRANSFER_ID, *next);
			if expected_ok {
				assert_eq!(result, Ok(()), "序列 {sequence:?} 第 {step} 步应被接受");
				model_state = *next;
			} else {
				assert_eq!(
					result,
					Err(RegistryError::IllegalTransition {
						from: model_state,
						to: *next
					}),
					"序列 {sequence:?} 第 {step} 步应被拒绝"
				);
			}
			assert_eq!(
				registry.state(TRANSFER_ID),
				Some(model_state),
				"序列 {sequence:?} 跑到第 {step} 步后状态与模型不符"
			);
			assert!(registry.contains(TRANSFER_ID), "transition 不得回收槽位");
		}
	}
}
