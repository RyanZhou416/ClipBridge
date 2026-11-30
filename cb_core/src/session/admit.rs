// cb_core/src/session/admit.rs
//
// §4.11.2 #9：**准入判定的唯一出处**（纯函数 + 显式输入，不读任何全局状态）。
//
// 迁移前，"这次共享/接收允不允许"散在三处，且每处的默认值都靠自己记：
//   - `SessionActor::outbound_share_allowed`（meta.rs）——出站分享；
//   - `SessionActor::inbound_accept_allowed`（meta.rs）——入站接收；
//   - `SessionActor::inbound_item_kind` + `hard_cap_bytes`（meta.rs）——按 kind 的硬上限。
// 三处的共同规则（"对端身份未知一律拒绝"、"规则不存在沿用历史默认允许"）是复制粘贴的；
// 更糟的是**判定与取值混在一起**（函数一进来就去 store 读 PeerRule），因此没有任何
// 单测能覆盖"未知对端 + 规则存在且允许"这种组合 —— 那正是最危险的组合。
//
// 本模块把判定抽成纯函数：输入全部显式（`PeerRule` 快照 / `ItemKind` / 尺寸 / mime），
// 输出 `Admission`。取值（去 store 读规则、去只读池查 mime）仍留在调用方 —— 因为那部分
// 属于 I/O，不该进判定。
//
// 两条默认可不是随手定的，都是历史行为的固化（改动等于改安全语义）：
//   1. **对端身份未知 → 拒绝**（fail-closed）。未认证连接上拿到的 `device_id` 是对端
//      自称，不能作为授权依据。
//   2. **规则不存在 → 允许**。与 `get_peers_info` 的展示默认值一致；配对后用户没单独
//      设过开关时，历史行为就是放行。

use crate::model::ItemKind;
use crate::policy::SizeLimits;
use crate::store::PeerRule;

/// 准入结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admission {
	/// 放行。
	Allow,
	/// 拒绝，附带原因（只用于日志/事件文案，不参与判定）。
	Deny(DenyReason),
}

impl Admission {
	/// 是否放行（调用方唯一需要问的问题）。
	#[must_use]
	pub(crate) fn is_allowed(self) -> bool {
		matches!(self, Self::Allow)
	}
}

impl From<Admission> for bool {
	fn from(value: Admission) -> Self {
		value.is_allowed()
	}
}

/// 拒绝原因（文案用；`as_str()` 是稳定标识，别用 `Debug`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DenyReason {
	/// 对端身份尚未认证（fail-closed 的主因）。
	PeerUnknown,
	/// 对端策略关闭了出站分享（`PeerRule::share_to_peer = false`）。
	ShareDisabled,
	/// 对端策略关闭了入站接收（`PeerRule::accept_from_peer = false`）。
	AcceptDisabled,
	/// 超过该类内容的硬上限。
	ExceedsHardCap {
		/// 上限（字节）。
		limit_bytes: u64,
		/// 实际声明尺寸（字节；负数按 0 处理）。
		actual_bytes: u64,
	},
}

impl DenyReason {
	/// 稳定标识（日志/事件字段）。
	#[must_use]
	pub(crate) fn as_str(self) -> &'static str {
		match self {
			Self::PeerUnknown => "peer_unknown",
			Self::ShareDisabled => "share_disabled",
			Self::AcceptDisabled => "accept_disabled",
			Self::ExceedsHardCap { .. } => "exceeds_hard_cap",
		}
	}
}

/// 出站分享准入（发送内容给对端）。
///
/// 输入：
/// - `peer_known`：对端身份是否已认证（`PeerIdentity::committed().is_some()`）；
/// - `rule`：该对端的策略快照（`None` = 从没设过，沿用历史默认「允许」）。
#[must_use]
pub(crate) fn outbound_share(peer_known: bool, rule: Option<&PeerRule>) -> Admission {
	if !peer_known {
		return Admission::Deny(DenyReason::PeerUnknown);
	}
	match rule {
		Some(rule) if !rule.share_to_peer => Admission::Deny(DenyReason::ShareDisabled),
		// 规则不存在 = 历史默认放行。
		_ => Admission::Allow,
	}
}

/// 入站接收准入（接收对端发来的内容）。
///
/// 与 [`outbound_share`] 对称，但读的是 `accept_from_peer`；两者**不能合并**成一个
/// 参数化的函数 —— 历史上它们就是两条独立开关，合并会让"只关接收、仍可发送"
/// 这种常见配置失去表达力。
#[must_use]
pub(crate) fn inbound_accept(peer_known: bool, rule: Option<&PeerRule>) -> Admission {
	if !peer_known {
		return Admission::Deny(DenyReason::PeerUnknown);
	}
	match rule {
		Some(rule) if !rule.accept_from_peer => Admission::Deny(DenyReason::AcceptDisabled),
		_ => Admission::Allow,
	}
}

/// 按内容种类的硬上限（字节）。
///
/// 配置为负值时按 0 处理 —— 保守优先于放行（负值只可能来自手改配置或溢出）。
#[must_use]
pub(crate) fn hard_cap_bytes(kind: &ItemKind, limits: &SizeLimits) -> u64 {
	let hard = match kind {
		ItemKind::Text => limits.hard_text_bytes,
		ItemKind::Image => limits.hard_image_bytes,
		ItemKind::FileList => limits.hard_file_total_bytes,
	};
	u64::try_from(hard).unwrap_or(0)
}

/// 入站内容类型判定：`file_id` 非空即 FileList（子文件传输），否则优先用本地 mime
/// （本地元数据比 `ContentBegin.mime` 可信），查不到才回退到对端声明值。
///
/// 这是**唯一**一处 mime → kind 的分类：分类错了会选错硬上限（例如把 FileList 当
/// Text 就会用 8 MiB 的上限放行 4 GiB 的文件列表）。
#[must_use]
pub(crate) fn inbound_kind(
	file_id: Option<&str>,
	local_mime: Option<&str>,
	declared_mime: &str,
) -> ItemKind {
	if file_id.is_some() {
		return ItemKind::FileList;
	}
	kind_from_mime(local_mime.unwrap_or(declared_mime))
}

/// mime → `ItemKind`（`inbound_kind` 的实现细节，也供"只有本地 mime"的调用点复用）。
#[must_use]
pub(crate) fn kind_from_mime(mime: &str) -> ItemKind {
	if mime.starts_with("text/") {
		ItemKind::Text
	} else if mime.starts_with("image/") {
		ItemKind::Image
	} else {
		ItemKind::FileList
	}
}

/// 尺寸准入：声明尺寸是否在该类内容的硬上限内。
///
/// 判定用 `size_bytes`（对端声明）而不是实际收到字节数：真正的防线在传输层
/// （`chunk_overrun` 边收边校验），这里只是**准入**阶段的快速拒绝。
#[must_use]
pub(crate) fn within_hard_cap(size_bytes: i64, hard_cap: u64) -> Admission {
	let actual = u64::try_from(size_bytes).unwrap_or(0);
	if actual > hard_cap {
		Admission::Deny(DenyReason::ExceedsHardCap {
			limit_bytes: hard_cap,
			actual_bytes: actual,
		})
	} else {
		Admission::Allow
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn rule(share: bool, accept: bool) -> PeerRule {
		PeerRule {
			account_uid: "acct".to_string(),
			device_id: "peer".to_string(),
			share_to_peer: share,
			accept_from_peer: accept,
			updated_at_ms: 0,
		}
	}

	fn limits() -> SizeLimits {
		SizeLimits {
			soft_text_bytes: 0,
			soft_image_bytes: 0,
			soft_file_total_bytes: 0,
			hard_text_bytes: 1024,
			hard_image_bytes: 2048,
			hard_file_total_bytes: 4096,
			text_auto_prefetch_bytes: 0,
		}
	}

	#[test]
	fn unknown_peer_is_denied_even_when_rule_allows() {
		// 最危险的组合：规则存在且允许，但对端还没认证 → 必须拒绝（fail-closed）。
		let allow_rule = rule(true, true);
		assert_eq!(
			outbound_share(false, Some(&allow_rule)),
			Admission::Deny(DenyReason::PeerUnknown)
		);
		assert_eq!(
			inbound_accept(false, Some(&allow_rule)),
			Admission::Deny(DenyReason::PeerUnknown)
		);
		// 规则不存在时同样拒绝。
		assert_eq!(
			outbound_share(false, None),
			Admission::Deny(DenyReason::PeerUnknown)
		);
		assert_eq!(
			inbound_accept(false, None),
			Admission::Deny(DenyReason::PeerUnknown)
		);
	}

	#[test]
	fn missing_rule_keeps_historical_default_allow() {
		assert!(outbound_share(true, None).is_allowed());
		assert!(inbound_accept(true, None).is_allowed());
	}

	#[test]
	fn share_and_accept_are_independent_switches() {
		let only_send = rule(true, false);
		assert!(
			outbound_share(true, Some(&only_send)).is_allowed(),
			"只关接收不该影响发送"
		);
		assert_eq!(
			inbound_accept(true, Some(&only_send)),
			Admission::Deny(DenyReason::AcceptDisabled)
		);
		let only_recv = rule(false, true);
		assert_eq!(
			outbound_share(true, Some(&only_recv)),
			Admission::Deny(DenyReason::ShareDisabled)
		);
		assert!(inbound_accept(true, Some(&only_recv)).is_allowed());
	}

	#[test]
	fn hard_cap_is_selected_by_kind_and_clamps_negative_limits() {
		let limits = limits();
		assert_eq!(hard_cap_bytes(&ItemKind::Text, &limits), 1024);
		assert_eq!(hard_cap_bytes(&ItemKind::Image, &limits), 2048);
		assert_eq!(hard_cap_bytes(&ItemKind::FileList, &limits), 4096);
		// 负值配置按 0（拒绝一切）而不是回绕成巨大的 u64。
		let negative = SizeLimits {
			soft_text_bytes: 0,
			soft_image_bytes: 0,
			soft_file_total_bytes: 0,
			hard_text_bytes: -1,
			hard_image_bytes: 0,
			hard_file_total_bytes: 0,
			text_auto_prefetch_bytes: 0,
		};
		assert_eq!(hard_cap_bytes(&ItemKind::Text, &negative), 0);
	}

	#[test]
	fn inbound_kind_prefers_file_id_then_local_mime_then_declared() {
		// file_id 非空 → 一定是 FileList，本地/声明 mime 都不参与。
		assert_eq!(
			inbound_kind(Some("f1"), Some("text/plain"), "image/png"),
			ItemKind::FileList
		);
		// 本地 mime 优先于对端声明。
		assert_eq!(
			inbound_kind(None, Some("image/png"), "text/plain"),
			ItemKind::Image
		);
		// 没有本地 mime 才回退声明值。
		assert_eq!(inbound_kind(None, None, "text/plain"), ItemKind::Text);
		// 认不出的 mime 归 FileList（最保守的上限类）。
		assert_eq!(
			inbound_kind(None, None, "application/octet-stream"),
			ItemKind::FileList
		);
	}

	#[test]
	fn kind_from_mime_only_trusts_exact_prefixes() {
		assert_eq!(kind_from_mime("text/plain"), ItemKind::Text);
		assert_eq!(kind_from_mime("image/jpeg"), ItemKind::Image);
		// 前缀相近但不匹配的不能误判成 Text（否则会用 8 MiB 上限放行大文件）。
		assert_eq!(kind_from_mime("textual/x"), ItemKind::FileList);
		assert_eq!(kind_from_mime("image_x/png"), ItemKind::FileList);
		assert_eq!(kind_from_mime(""), ItemKind::FileList);
	}

	#[test]
	fn within_hard_cap_boundary_and_negative_sizes() {
		assert!(within_hard_cap(0, 1024).is_allowed());
		assert!(within_hard_cap(1024, 1024).is_allowed(), "等于上限必须放行");
		assert_eq!(
			within_hard_cap(1025, 1024),
			Admission::Deny(DenyReason::ExceedsHardCap {
				limit_bytes: 1024,
				actual_bytes: 1025
			})
		);
		// 负数/非法声明尺寸按 0 处理：放行给传输层去校验，不在准入阶段编造拒绝。
		assert!(within_hard_cap(-5, 1024).is_allowed());
		// 上限为 0（配置负值）时，任何非零尺寸都拒绝。
		assert_eq!(
			within_hard_cap(1, 0),
			Admission::Deny(DenyReason::ExceedsHardCap {
				limit_bytes: 0,
				actual_bytes: 1
			})
		);
	}

	#[test]
	fn deny_reason_identifiers_are_stable() {
		assert_eq!(DenyReason::PeerUnknown.as_str(), "peer_unknown");
		assert_eq!(DenyReason::ShareDisabled.as_str(), "share_disabled");
		assert_eq!(DenyReason::AcceptDisabled.as_str(), "accept_disabled");
		assert_eq!(
			DenyReason::ExceedsHardCap {
				limit_bytes: 1,
				actual_bytes: 2
			}
			.as_str(),
			"exceeds_hard_cap"
		);
	}

	#[test]
	fn admission_converts_to_bool_for_call_sites() {
		assert!(bool::from(Admission::Allow));
		assert!(!bool::from(Admission::Deny(DenyReason::PeerUnknown)));
	}
}
