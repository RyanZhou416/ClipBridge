//! `cb_core` UniFFI namespace 的控制面门面：`CoreClient` 与顶层 Profile 工具。
//!
//! 门面只做类型/生命周期编排，不承载业务判定：所有逻辑都在 `cb_core::api`。
//! `CoreClient` 的方法表在 M0 包含生命周期与健康（`new`/`health_snapshot`/
//! `shutdown`）以及第一条异步维护入口 `trigger_gc`；大载荷走 `crate::data_plane`
//! 的 `cb_data_*` 五个 C 原语。

use std::sync::Arc;

use cb_core::api::Core;

use crate::callback_gate::{
	CallbackGate, CoreEventSink, KeyStoreDirectAdapter, KeyStoreProvider, LogSinkCallback,
};
use crate::clipboard_types::{
	ClipboardMeta, DeleteOutcome, EvictOutcome, ExportLease, FetchHandle, FetchRequest,
	HistoryPage, HistoryQuery, IngestOutcome, ItemPinOutcome, SearchPage, SearchQuery,
};
use crate::data_plane;
use crate::error::CoreError;
use crate::maintenance_types::{
	BackupReceipt, ExportBackupRequest, ExportIdentityRequest, IdentityBundleReceipt,
	ImportIdentityRequest, MaintenanceReceipt, RestoreBackupRequest,
};
use crate::peer_types::{
	PairImportOutcome, PairTicket, PeerInfo, PeerPage, PeerPolicyPatch, PeerQuery,
};
use crate::policy_types::{
	PolicyPatch, ProfilePolicy, RotatePasswordOutcome, RotatePasswordRequest,
};
use crate::transfer_types::{
	CreateTransferTaskRequest, HostSignal, TransferControlAction, TransferTask, TransferTaskPage,
	TransferTaskQuery,
};
use crate::types::{
	CoreConfig, CoreDiagnosticsSnapshot, GcReport, GcScope, HealthSnapshot, ProfileSummary,
	ShutdownReport,
};

/// 读取 `<data_root>/profiles.json` 中的 Profile 元数据列表。
///
/// 可在 `CoreClient::new` 之前调用。
#[uniffi::export]
pub fn list_profiles(data_root: String) -> Result<Vec<ProfileSummary>, CoreError> {
	let profiles = cb_core::api::list_profiles(&data_root)?;
	Ok(profiles.into_iter().map(Into::into).collect())
}

/// 删除一个未被 `.profile.lock` 占用且非当前运行的 Profile。
///
/// `key_store` 是一次性回调适配器：回调转发只发生在 `callback_gate.rs`（G9）。
#[uniffi::export]
pub fn delete_profile(
	data_root: String,
	profile_id: String,
	key_store: Box<dyn KeyStoreProvider>,
) -> Result<(), CoreError> {
	let adapter = KeyStoreDirectAdapter::new(key_store);
	cb_core::api::delete_profile(&data_root, &profile_id, &adapter)?;
	Ok(())
}

/// 生成一个 160-bit 恢复密钥（`XXXX-XXXX-...` 显示形式）。
#[uniffi::export]
pub fn generate_recovery_key() -> String {
	cb_core::api::generate_recovery_key()
}

/// 一个运行中的 Core 实例的控制面句柄。
#[derive(uniffi::Object)]
pub struct CoreClient {
	core: Arc<Core>,
	gate: Arc<CallbackGate>,
	instance_id: u64,
}

#[uniffi::export]
impl CoreClient {
	/// 构造并启动一个 Core 实例。
	///
	/// 顺序：构造 `CallbackGate` → 预占并校验 `instance_id` → `Core::new`；
	/// 任一失败都撤回注册表状态并封口回调闸门，返回后不再有宿主回调。
	#[uniffi::constructor]
	pub fn new(
		config: CoreConfig,
		key_store: Box<dyn KeyStoreProvider>,
		event_sink: Box<dyn CoreEventSink>,
		log_sink: Box<dyn LogSinkCallback>,
	) -> Result<Arc<Self>, CoreError> {
		// 确保 cb_log_store 的 UniFFI scaffolding 被链接进唯一原生交付库。
		cb_log_store::__force_link();
		let instance_id = config.instance_id;
		let gate = Arc::new(CallbackGate::new(key_store, event_sink, log_sink));
		data_plane::reserve_instance(instance_id)?;
		let api_config: cb_core::api::CoreConfig = config.into();
		let events: Arc<dyn cb_core::api::EventSinkPort> = gate.clone();
		let logs: Arc<dyn cb_core::api::LogSinkPort> = gate.clone();
		let core = match Core::new(api_config, gate.clone(), events, logs) {
			Ok(core) => core,
			Err(error) => {
				data_plane::cancel_reservation(instance_id);
				gate.seal_and_drain();
				return Err(error.into());
			}
		};
		if let Err(error) = data_plane::register_instance(instance_id, Arc::clone(&core)) {
			// 竞态下注册失败：关闭 Core 并封口，撤回预占。
			let _ = core.shutdown();
			gate.seal_and_drain();
			data_plane::cancel_reservation(instance_id);
			return Err(error);
		}
		Ok(Arc::new(Self {
			core,
			gate,
			instance_id,
		}))
	}

	/// 无锁健康快照（零 SQL、零通道、零互斥）。
	pub fn health_snapshot(&self) -> HealthSnapshot {
		self.core.health_snapshot().into()
	}

	/// 无锁零隐私资源诊断账本快照。
	pub fn diagnostics_snapshot(&self) -> CoreDiagnosticsSnapshot {
		self.core.diagnostics_snapshot().into()
	}
	/// 本 Profile 的 64 字符小写 hex `endpoint_id`。
	pub fn endpoint_id(&self) -> String {
		self.core.endpoint_id().to_owned()
	}

	/// 读取当前内存中的策略快照（零 SQL）。
	pub fn get_policy(&self) -> Result<ProfilePolicy, CoreError> {
		self.core.get_policy().map(Into::into).map_err(Into::into)
	}

	/// 取消一次剪贴板 Lazy Fetch；幂等，返回是否确有该在途 fetch_id。
	pub fn cancel_fetch(&self, fetch_id: String) -> Result<bool, CoreError> {
		self.core.cancel_fetch(fetch_id).map_err(Into::into)
	}

	/// 释放一个 `materialize_item_export` 导出的目录；幂等，Stopped 后亦放行。
	pub fn release_export(&self, export_id: String) -> Result<(), CoreError> {
		self.core.release_export(export_id).map_err(Into::into)
	}

	/// 向 Core 投递宿主生命周期/网络变更信号（非阻塞）。
	pub fn on_host_signal(&self, signal: HostSignal) -> Result<(), CoreError> {
		self.core.on_host_signal(signal.into()).map_err(Into::into)
	}

	/// 关闭实例并返回关闭报告；幂等。
	///
	/// 顺序：`core.shutdown()` → `gate.seal_and_drain()`（返回后零回调）→
	/// `data_plane::unregister_instance`（等在途数据面调用并释放租约）。
	pub fn shutdown(&self) -> Result<ShutdownReport, CoreError> {
		let result = self.core.shutdown();
		self.gate.seal_and_drain();
		data_plane::unregister_instance(self.instance_id);
		match result {
			Ok(report) => Ok(report.into()),
			Err(error) => Err(error.into()),
		}
	}
}

/// 控制面异步维护入口（UniFFI `tokio` 运行时桥）。
///
/// 独立于同步 `impl` 块，避免 `async_runtime` 属性改变 `new`/`health_snapshot`/
/// `shutdown` 的同步导出形态。
#[uniffi::export(async_runtime = "tokio")]
impl CoreClient {
	/// 按 `scope` 执行维护/GC，并返回逐作用域报告。
	pub async fn trigger_gc(&self, scope: GcScope) -> Result<GcReport, CoreError> {
		self.core
			.trigger_gc(scope.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 分节替换策略：校验、落盘、更新内存快照并发出 `PolicyUpdated`。
	pub async fn update_policy(&self, patch: PolicyPatch) -> Result<ProfilePolicy, CoreError> {
		self.core
			.update_policy(patch.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 重新输入旧口令后修改账号口令并推进 `account_key_epoch`。
	pub async fn rotate_account_password(
		&self,
		req: RotatePasswordRequest,
	) -> Result<RotatePasswordOutcome, CoreError> {
		self.core
			.rotate_account_password(req.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 把数据面已摄入并持租约的表示组装成本地剪贴板条目。
	pub async fn ingest_clipboard_meta(
		&self,
		meta: ClipboardMeta,
	) -> Result<IngestOutcome, CoreError> {
		self.core
			.ingest_clipboard_meta(meta.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// keyset 分页读取历史条目。
	pub async fn list_history(&self, query: HistoryQuery) -> Result<HistoryPage, CoreError> {
		self.core
			.list_history(query.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 历史全文搜索（FTS5 trigram + 短查询回退）。
	pub async fn search_history(&self, query: SearchQuery) -> Result<SearchPage, CoreError> {
		self.core
			.search_history(query.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 确保某条表示本地就绪；否则返回 fetch_id 并在返回后交付终态事件。
	pub async fn ensure_representation_ready(
		&self,
		req: FetchRequest,
	) -> Result<FetchHandle, CoreError> {
		self.core
			.ensure_representation_ready(req.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 置顶/取消置顶一个历史条目。
	pub async fn set_item_pinned(
		&self,
		item_id: String,
		pinned: bool,
	) -> Result<ItemPinOutcome, CoreError> {
		self.core
			.set_item_pinned(item_id, pinned)
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 删除条目（生成同步 tombstone）。
	pub async fn delete_item(&self, item_id: String) -> Result<DeleteOutcome, CoreError> {
		self.core
			.delete_item(item_id)
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 清理单个条目的远端缓存 Blob（不影响 `local_source` 与租约）。
	pub async fn evict_item_local_cache(&self, item_id: String) -> Result<EvictOutcome, CoreError> {
		self.core
			.evict_item_local_cache(item_id)
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 为 `file_list` 条目物化导出目录并返回租约。
	pub async fn materialize_item_export(&self, item_id: String) -> Result<ExportLease, CoreError> {
		self.core
			.materialize_item_export(item_id)
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// Pending/Trusted（可选 Revoked）对端分页，带实时在线状态与 pending SAS。
	pub async fn list_peers(&self, query: PeerQuery) -> Result<PeerPage, CoreError> {
		self.core
			.list_peers(query.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 用与实时 pending 握手匹配的 6 位 SAS 批准该对端。
	pub async fn approve_peer(
		&self,
		endpoint_id: String,
		sas: String,
	) -> Result<PeerInfo, CoreError> {
		self.core
			.approve_peer(endpoint_id, sas)
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 撤销一个已知对端并关闭其控制/数据会话。
	pub async fn revoke_peer(&self, endpoint_id: String) -> Result<PeerInfo, CoreError> {
		self.core
			.revoke_peer(endpoint_id)
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 修改对端的 `share_to`/`accept_from` 共享方向开关。
	pub async fn set_peer_policy(
		&self,
		endpoint_id: String,
		patch: PeerPolicyPatch,
	) -> Result<PeerInfo, CoreError> {
		self.core
			.set_peer_policy(endpoint_id, patch.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 签发短时 `cb-pair://` 配对票据（不含任何密钥/口令/账号）。
	pub async fn export_pair_ticket(
		&self,
		ttl_seconds: Option<u32>,
	) -> Result<PairTicket, CoreError> {
		self.core
			.export_pair_ticket(ttl_seconds)
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 验签并导入 `cb-pair://` 票据，内存保存并开始拨号出票方。
	pub async fn import_pair_ticket(&self, uri: String) -> Result<PairImportOutcome, CoreError> {
		self.core
			.import_pair_ticket(uri)
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 创建定向文件传输任务（发送端），返回新任务 `task_id`。
	pub async fn create_transfer_task(
		&self,
		req: CreateTransferTaskRequest,
	) -> Result<String, CoreError> {
		self.core
			.create_transfer_task(req.into())
			.await
			.map_err(Into::into)
	}

	/// keyset 分页列出定向文件传输任务。
	pub async fn list_transfer_tasks(
		&self,
		query: TransferTaskQuery,
	) -> Result<TransferTaskPage, CoreError> {
		self.core
			.list_transfer_tasks(query.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 对定向文件传输任务执行控制动作（接受/拒绝/暂停/恢复/取消/重试）。
	pub async fn control_transfer_task(
		&self,
		task_id: String,
		action: TransferControlAction,
	) -> Result<TransferTask, CoreError> {
		self.core
			.control_transfer_task(task_id, action.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 在线导出一致性数据备份（`state.db` + 可选引用 Blob）。
	pub async fn export_data_backup(
		&self,
		req: ExportBackupRequest,
	) -> Result<BackupReceipt, CoreError> {
		self.core
			.export_data_backup(req.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 停机前全量校验备份并原子替换 Profile 数据，完成后进入 `Stopped`。
	pub async fn restore_data_backup(
		&self,
		req: RestoreBackupRequest,
	) -> Result<MaintenanceReceipt, CoreError> {
		self.core
			.restore_data_backup(req.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 导出加密 `CBID` 身份迁移包（内存零落盘 `device_key.bin`）。
	pub async fn export_identity_bundle(
		&self,
		req: ExportIdentityRequest,
	) -> Result<IdentityBundleReceipt, CoreError> {
		self.core
			.export_identity_bundle(req.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}

	/// 停机前全量校验 `CBID` 身份迁移包，替换数据与 OS 密钥库 `DeviceKey` 后进入 `Stopped`。
	pub async fn import_identity_bundle(
		&self,
		req: ImportIdentityRequest,
	) -> Result<MaintenanceReceipt, CoreError> {
		self.core
			.import_identity_bundle(req.into())
			.await
			.map(Into::into)
			.map_err(Into::into)
	}
}

impl Drop for CoreClient {
	fn drop(&mut self) {
		// 防御性关闭：即使宿主忘记调用 shutdown，也不留下回调或注册表泄漏。
		let _ = self.shutdown();
	}
}
