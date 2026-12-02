// cb_core/src/session/meta.rs
//
// t18 机械拆分（纯移动，零行为变更）：本文件从原 `session/actor.rs` 搬来元数据相关实现 ——
// 元数据事件（`ITEM_META_REJECTED`）、入站 meta 限额校验、peer 策略读取与授权判定、
// `ItemDelete` 的属主判定。主循环与状态迁移在 `actor.rs`。

use super::imports::*;
use crate::api::events::{CoreEvent, EventScope};

pub(crate) use super::actor::SessionActor;

// §4.11.2 #9：mime→kind 与按 kind 的硬上限的唯一实现在 `admit.rs`；这里保留同名
// 再导出，避免 `transfer/` 等处的 `super::meta::{hard_cap_bytes, kind_from_mime}` 路径失效。
pub(crate) use super::admit::hard_cap_bytes;
// `kind_from_mime` 只有测试路径在用（`transfer/mod.rs` 的 `#[cfg(test)]` 导入）；
// 非测试构建里直接再导出会被 `unused_imports` 抓到（`-D warnings` 下即失败）。
#[cfg(test)]
pub(crate) use super::admit::kind_from_mime;

/// F12：构造“入站元数据被逻辑上限拒绝”的非致命事件（只含原因/长度计数）。
///
/// 独立成纯函数便于单测：事件里绝不能出现 `item_id`/`device_id`/`rel_name`
/// 等对端可控字符串（超长/控制字符会污染外壳日志与事件总线）。
pub(crate) fn item_meta_rejected_event(violation: &MetaLimitViolation) -> CoreEvent {
	// 只含原因/长度计数：绝不把对端可控字符串写进事件（见上方契约）。
	CoreEvent::CoreError {
		code: crate::api::error::ErrorCode::InvalidMessage,
		scope: EventScope::Session,
		retryable: false,
		// 只丢弃这一条元数据：会话保持 Online，不会因为恶意 ItemMeta 断开。
		affects_session: false,
		message: Some(format!(
			"inbound ItemMeta rejected by metadata limits: reason={}, item_id_len={}, device_id_len={}, files={}, max_rel_name_len={}, preview_bytes={}, total_meta_bytes={}",
			violation.kind.as_str(),
			violation.item_id_len,
			violation.device_id_len,
			violation.files,
			violation.max_rel_name_len,
			violation.preview_bytes,
			violation.total_meta_bytes
		)),
	}
}

/// 删除归属判定（纯函数，F8）：只有 item 的 owner 设备才能删除它。
pub(crate) fn item_delete_owner_allowed(
	owner_device_id: Option<&str>,
	remote_device_id: &str,
) -> bool {
	owner_device_id == Some(remote_device_id)
}

/// `ItemDelete` 的处理决定（DB 阶段产出的纯数据，便于与磁盘删除分离）。
pub(crate) enum ItemDeleteDecision {
	/// 发送方不是 owner：拒绝，绝不软删除、绝不碰 blob。
	RejectedOwner { owner: Option<String> },
	/// item 不在库中（或对应的 history 行不存在）。
	NotFound,
	/// 已软删除；`remove_blob=true` 表示没有任何其他存活 item 引用该 sha。
	Deleted {
		sha256: Option<String>,
		remove_blob: bool,
	},
}

impl SessionActor {
	/// 查询当前对端的共享策略规则（PeerRule）。
	///
	/// 【授权关键，保留写连接】`share_to_peer` / `accept_from_peer` 决定本次
	/// 内容是否允许发送/接收；必须读**写连接**上的最新已提交状态，不能容忍
	/// 只读池的陈旧快照（否则用户刚关闭共享开关后仍可能放行一次）。
	/// 同一张表的展示性读取（`list_peers`）才走只读池，见 net.rs。
	///
	/// DB 访问统一放进 spawn_blocking，避免阻塞异步线程；对端设备 ID 未知时返回 None。
	pub(crate) async fn load_peer_rule(&self) -> Result<Option<crate::store::PeerRule>> {
		let Some(device_id) = self.peer_identity.committed().map(str::to_string) else {
			return Ok(None);
		};
		let account_uid = self.config.account_uid.clone();
		let store = self.store.clone();
		tokio::task::spawn_blocking(move || store.get_peer_rule(account_uid, device_id)).await?
	}

	/// 出站共享策略：share_to_peer=false 或对端身份未知时拒绝；
	/// 规则不存在时沿用历史默认（允许），与 get_peers_info 的展示默认值一致。
	pub(crate) async fn outbound_share_allowed(&self) -> Result<bool> {
		let peer_known = self.peer_identity.committed().is_some();
		// 身份未知时不必查库（判定在 admit 里已经 fail-closed）。
		if !peer_known {
			return Ok(super::admit::outbound_share(false, None).is_allowed());
		}
		let rule = self.load_peer_rule().await?;
		Ok(super::admit::outbound_share(peer_known, rule.as_ref()).is_allowed())
	}

	/// 入站接收策略：accept_from_peer=false 或对端身份未知时拒绝；
	/// 规则不存在时沿用历史默认（允许）。
	pub(crate) async fn inbound_accept_allowed(&self) -> Result<bool> {
		let peer_known = self.peer_identity.committed().is_some();
		if !peer_known {
			return Ok(super::admit::inbound_accept(false, None).is_allowed());
		}
		let rule = self.load_peer_rule().await?;
		Ok(super::admit::inbound_accept(peer_known, rule.as_ref()).is_allowed())
	}

	/// 归类入站传输的类型，用于选择 size_limits 中的硬上限。
	///
	/// 【安全相关（大小限制），保留写连接】本地 mime 被当作比 `ContentBegin.mime`
	/// 更可信的分类依据，直接决定 text/image/file 的硬上限；若改用只读池的陈旧
	/// 快照，可能在元数据刚更新时选错上限。`file_id` 非空时无需查库，直接按
	/// FileList 处理；只有真正需要本地 mime 时才读**写连接**。
	///
	/// - `file_id` 非空：FileList 的子文件传输，按 file 上限处理；
	/// - 否则优先用本地 item 的 mime（本地元数据比对端声明更可信），
	///   查不到才回退到 `ContentBegin.mime`。
	///
	/// DB 查询走 `spawn_blocking`，不在 Tokio worker 上持有 `store` 锁。
	pub(crate) async fn inbound_item_kind(
		&self,
		item_id: &str,
		file_id: Option<&str>,
		declared_mime: &str,
	) -> ItemKind {
		// 当 file_id 非空时直接判为 FileList，无需查库（分类规则在 admit.rs 唯一实现）。
		if file_id.is_some() {
			return super::admit::inbound_kind(file_id, None, declared_mime);
		}
		let store = self.store.clone();
		let item_id = item_id.to_string();
		let local_mime =
			tokio::task::spawn_blocking(move || store.get_item_mime(item_id).ok().flatten())
				.await
				.unwrap_or(None);
		super::admit::inbound_kind(file_id, local_mime.as_deref(), declared_mime)
	}

	/// F12：入站 `ItemMeta` 被逻辑上限拒绝时的**非致命**事件。
	///
	/// 只包含原因与长度/计数，绝不包含 `item_id`/`device_id`/`rel_name` 等对端
	/// 可控字符串（避免超长/控制字符污染外壳日志与事件总线）。
	/// `affects_session=false` 明确表示会话继续，仅这一条元数据被丢弃。
	pub(crate) fn emit_item_meta_rejected(&self, violation: &MetaLimitViolation) {
		crate::session::events::emit(&self.sink, &item_meta_rejected_event(violation));
	}

	/// B8 / §4.5.1：远程 `ItemDelete` 的**磁盘删除阶段** —— 先写回 `present=0`，
	/// 写回成功之后才删 blob。
	///
	/// 与本地删除（[`crate::api::Core::delete_item_local`]）共用
	/// [`crate::api::core::maintenance::delete_cache_entry_missing_first`]：同一个
	/// 不变量不该在两个删除入口各写一套顺序。顺序不可交换——写回失败时 blob 必须
	/// 还在，否则留下 `present=1` 但内容已丢的行（账实相反）。
	///
	/// 写回失败时：blob **不删**（与 `present` 保持一致）、记一条 warn 并跳过本次
	/// 删除（下一次删除或 GC 会重试）。绝不静默吞：否则“删了但没删干净”不可观测。
	pub(crate) async fn apply_item_delete_blob_removal(
		&self,
		item_id: &str,
		sha256_hex: &str,
	) -> Result<()> {
		// `remove_blob` 会遍历整个 downloads/ 树，写回是 SQLite 写：两者都放进
		// spawn_blocking，避免占住异步 worker。
		let store = self.store.clone();
		let cas = self.cas.clone();
		let sha_for_disk = sha256_hex.to_string();
		let outcome = tokio::task::spawn_blocking(move || {
			crate::api::core::maintenance::delete_cache_entry_missing_first(
				&store,
				&cas,
				&sha_for_disk,
			)
		})
		.await?;
		if let Err(error) = outcome {
			self.log_sink.log_warn(
				"Session",
				&format!(
					"ItemDelete skipped blob removal: cache write-back failed: item_id={item_id}, sha256={sha256_hex}, error={error:#}"
				),
				Some(&format!(
					"跳过删除 blob：缓存写回失败（blob 与 present 保持一致，等待下次删除/GC 重试）: 项目ID={item_id}，SHA256={sha256_hex}，错误={error:#}"
				)),
			);
		}
		Ok(())
	}
}

/// F12：入站元数据拒绝路径的事件契约（非致命 + 只含计数）。
#[cfg(test)]
mod inbound_meta_limit_tests {
	use super::{item_meta_rejected_event, validate_inbound_item_meta};
	use crate::model::{ItemContent, ItemKind, ItemMeta, ItemPreview};
	use crate::store::{MetaLimitKind, MAX_ITEM_META_ID_BYTES};

	fn oversize_meta() -> ItemMeta {
		ItemMeta {
			ty: "ItemMeta".to_string(),
			// 攻击者字符串：既超长又带可识别的标记，用于断言事件不泄漏它。
			item_id: format!("{}EVILMARK", "x".repeat(MAX_ITEM_META_ID_BYTES)),
			kind: ItemKind::Text,
			created_ts_ms: 1,
			source_device_id: "peer".to_string(),
			source_device_name: None,
			size_bytes: 10,
			preview: ItemPreview::default(),
			content: ItemContent {
				mime: "text/plain".to_string(),
				sha256: "a".repeat(64),
				total_bytes: 10,
			},
			files: Vec::new(),
			expires_ts_ms: None,
		}
	}

	#[test]
	fn oversized_inbound_meta_rejection_is_non_fatal_and_count_only() {
		let meta = oversize_meta();
		let violation = validate_inbound_item_meta(&meta).expect_err("oversize meta must reject");
		assert_eq!(violation.kind, MetaLimitKind::ItemIdLength);
		assert_eq!(violation.item_id_len, MAX_ITEM_META_ID_BYTES + 8);

		let evt = item_meta_rejected_event(&violation);
		let json = serde_json::to_string(&evt).expect("rejection event must serialize");
		let value: serde_json::Value =
			serde_json::from_str(&json).expect("rejection event must be JSON");
		assert_eq!(value["type"], "CORE_ERROR");
		assert_eq!(value["code"], "INVALID_MESSAGE");
		assert_eq!(
			value["affects_session"], false,
			"rejecting one ItemMeta must not affect the session"
		);
		// C-1（t38）：`detail` 载荷并入 `message`（类型化事件没有自由 detail 字段），
		// 断言仍锁住"原因 + 长度计数"两件事。
		let message = value["message"].as_str().unwrap_or_default();
		assert!(
			message.contains("reason=item_id_length"),
			"message={message}"
		);
		assert!(
			message.contains(&format!("item_id_len={}", MAX_ITEM_META_ID_BYTES + 8)),
			"message={message}"
		);
		assert!(
			!json.contains("EVILMARK"),
			"attacker-controlled string leaked into rejection event: {json}"
		);
		assert!(
			!json.contains(&"x".repeat(32)),
			"attacker-controlled padding leaked into rejection event"
		);
	}
}
