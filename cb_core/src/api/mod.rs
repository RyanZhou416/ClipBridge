// cb_core/src/api/mod.rs
//
// api 层 facade：只留 `pub mod` 声明、`crate::api::*` 的再导出、`Core` 句柄与
// 少量不依赖初始化状态的轻量方法。其余内容按职责拆到 `core/` 模块树（布局与
// 归属见 `api/core/mod.rs`）；`init.rs` 是 `Core::try_init` 的失败回滚登记表
// （H3：初始化失败时逆序收敛已建立的执行体）。
//
// 保持不变的两条不变量：
//   1. `crate::api::X` 对既有全部 X 继续可用（下方的再导出）；
//   2. `Core`/`Inner` 的公开面与字段可见性零变化。
pub mod commands;
pub mod error;
pub mod events;
pub mod ingest;
pub mod queries;
pub mod sink;

pub(crate) mod core;
/// H3：`Core::try_init` 的回滚登记表（初始化失败时逆序收敛已建立的执行体）。
pub(crate) mod init;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::clipboard::ClipboardSnapshot;
use crate::logs::LogSink;
use crate::net::NetCmd;
use crate::store::{Store, StoreReader};
use crate::util::now_ms;

use self::core::maintenance::{
	bounded_space_reclamation, log_space_reclamation, GC_CAS_ACCOUNT_TRIGGER_DIVISOR,
};

// 上面这组导入只服务 `commands`/`queries`/`ingest`/`sink` 与 `tests`：它们统一用
// `use super::*;` 继承 facade 的私有导入（lib.rs 里允许 `clippy::wildcard_imports`
// 的理由就是本约定），所以名字必须留在 `api` 作用域。`api/mod.rs` 自身不直接使用
// 这些名字，但 glob 继承会让 `unused_imports` 正确认定为“已使用”。

#[cfg(test)]
pub(crate) use self::core::backup::export_test_hooks;
pub(crate) use self::core::backup::{copy_tree, file_len, remove_path_if_exists};
pub use self::core::backup::{
	restore_backup, BackupCounts, BackupInfo, BackupManifest, BackupSizes, RestoreInfo,
	BACKUP_FORMAT,
};
pub use self::core::config::{CoreConfig, SecretString};
pub use self::core::diagnostics::{PeerConnectionState, PeerStatus};
pub use self::core::inner::{ContentFetchRequest, Inner};
pub(crate) use self::core::maintenance::sweep_orphan_blobs_best_effort;
pub use self::error::{InitError, RestoreReject};
pub(crate) use crate::model::ItemMeta;
pub use crate::policy::{AppConfig, GlobalPolicy};

/**
 * 摄入计划的评估结果。
 *
 * 用于告知调用方该次摄入的元数据信息、是否需要用户确认以及采取的摄入策略。
 */
#[derive(Clone, Debug)]
pub struct PlanResult {
	pub meta: ItemMeta,
	pub needs_user_confirm: bool,
	pub strategy: String, // 用字符串，FFI/壳侧更省事
}

/**
 * 事件回调接口（Core → 壳）。
 *
 * 壳层通过实现此接口来接收 Core 内部产生的事件（如新项目添加等）。
 */
pub trait CoreEventSink: Send + Sync + 'static {
	fn emit(&self, event_json: String);
}

/**
 * ClipBridge Core 的权威句柄。
 *
 * 这是整个核心库的唯一入口点，通过它来调用所有的业务逻辑。
 */
#[derive(Clone)]
pub struct Core {
	pub inner: Arc<Inner>,
}

impl Core {
	/// 仅供 `cb_core/tests/` 下的性能探针批量造行/计数使用（**不属于稳定 API**）。
	///
	/// 外部集成测试无法访问 `Inner`（`StoreHandle` 是 crate 内部类型），而探针又
	/// 必须绕过 `ingest` 的 CAS/GC 成本直接造历史行；这里给出唯一一个显式的、
	/// `#[doc(hidden)]` 的写入口。TODO：`tests/single_writer_probe.rs` 改用公开入口后删除。
	#[doc(hidden)]
	pub fn probe_store_write<T, F>(&self, f: F) -> anyhow::Result<T>
	where
		T: Send + 'static,
		F: FnOnce(&mut crate::store::Store) -> anyhow::Result<T> + Send + 'static,
	{
		self.inner.store().run_write(f)
	}

	/// 测试专用：`run_write` 的**快速失败**版本（队列满立即 `STORE_BUSY`）。
	///
	/// 只用于验证 §4.9.8 的“满则快速失败”契约；生产写路径必须走
	/// `probe_store_write`/`run_write`（可靠写：有界阻塞 + 调用方 deadline）。
	#[doc(hidden)]
	pub fn probe_store_try_write<T, F>(&self, f: F) -> anyhow::Result<T>
	where
		T: Send + 'static,
		F: FnOnce(&mut crate::store::Store) -> anyhow::Result<T> + Send + 'static,
	{
		self.inner.store().run_write_retryable(f)
	}

	/// 维护：清空 `core.db` 的全部行（保留连接与 schema；**设备需重新配对**）。
	///
	/// 只经 [`StoreHandle`] 的命令面执行 —— 跨 crate（FFI）不得触碰 `Inner` 字段
	/// （§4.3.3）。语义与 [`crate::store::Store::clear_core_db`] 一致：`history` /
	/// `items` / `content_cache` / `trusted_peers` / `peer_rules` / `history_changes`
	/// 在同一事务里清空。
	///
	/// **调用契约**：本方法内部是阻塞命令（`blocking_send`），必须从非 async 线程
	/// （FFI 入口线程 / `spawn_blocking`）调用，不要在 tokio 任务里直接调。
	pub fn clear_core_db(&self) -> anyhow::Result<()> {
		self.inner
			.store()
			.run_write(crate::store::Store::clear_core_db)
	}

	/// 在受控锁内访问 FFI 的 9 个日志入口共享的 `logs.db` 连接。
	///
	/// 这是 FFI 的 9 个日志入口**唯一**的访问方式：闭包内可以查询/写入，但不会
	/// 再暴露 `Inner` 本身。运行时（api/net/session）的日志写入走 `log_sink`
	/// 命令面，不经过本方法。
	///
	/// 注意：本方法持有 `logs.db` 的锁执行闭包，闭包内**不得**再调用 `Core` 的其它
	/// 方法（避免与日志 writer 线程互等）。
	pub fn with_log_store<T>(&self, f: impl FnOnce(&mut crate::logs::LogStore) -> T) -> T {
		let mut guard = self
			.inner
			.log_store()
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner);
		f(&mut guard)
	}

	/// 仅供 `cb_core/tests/` 的探针使用（**不属于稳定 API**）。
	///
	/// 外部集成测试不能访问 `Inner`（§4.3.3 已把字段收敛为 `pub(crate)`）；需要
	/// CAS 句柄的探针经这里拿一个 Clone（`Arc` 共享，无额外成本）。
	#[doc(hidden)]
	pub fn probe_cas(&self) -> crate::cas::Cas {
		self.inner.cas().clone()
	}

	/// 仅供测试的探针（**不属于稳定 API**）：事件生产者端句柄。
	///
	/// 背压/关闭测试需要读 `dropped_critical` / `dropped_progress` / `is_closed`。
	#[doc(hidden)]
	pub fn probe_event_sink(&self) -> &crate::api::sink::EventSink {
		self.inner.event_sink()
	}

	/// 仅供测试的探针（**不属于稳定 API**）：是否已进入/完成关闭。
	#[doc(hidden)]
	pub fn is_shutdown(&self) -> bool {
		self.inner.is_shutting_down()
	}

	/// D5-G3 集成测试钩子：驱动传输注册表的**唯一收口**（**不属于稳定 API**）。
	///
	/// 为什么需要：传输状态机在 `session::transfer`（私有 mod），无网络
	/// （`disable_network=true`）时 `cancel_transfer` 是 no-op，集成层无法构造
	/// “传输进行中”（详见 `cb_core/tests/transfer_cancel.rs` 的 G3 结论）。
	///
	/// 语义（最小面，只给该测试文件用）：
	/// - 首次见到的 `transfer_id` 按 `cache_sha256` 登记一条 `Planned` 传输
	///   （无 permit / 无 tmp，模拟“进行中、尚未完成”）；
	/// - `outcome` ∈ `"committed" | "failed" | "cancelled"`，未知值返回 `false`；
	/// - 返回**本次是否首次生效**：重复收口（6 条结束路径撞一起）只有第一次 `true`；
	/// - 副作用与生产一致：失败/取消发 `TRANSFER_FAILED` / `TRANSFER_CANCELLED`，
	///   并把 `content_cache.present` 修正为 `false`（成功则 `true`）。
	///
	/// 为什么不会在生产被误用：命名 `__test_*` + `#[doc(hidden)]` + **不进 FFI**
	/// （`crates/cb_core_ffi` 只导出显式声明的 C ABI），且被
	/// `cb_core/tests/arch.rs::l3_test_hook_surface_only_shrinks` 登记进测试钩子
	/// 预算（只能减）；生产路径不会调用它。
	#[doc(hidden)]
	#[must_use]
	pub fn __test_transfer_finish(
		&self,
		transfer_id: &str,
		outcome: &str,
		cache_sha256: Option<&str>,
	) -> bool {
		// 钩子私有的“见过”集合：声明在函数体最前（`items_after_statements`），
		// 不进 `Inner`、不进 FFI，只服务于本钩子的幂等语义。
		static TEST_TRANSFER_SEEN: std::sync::OnceLock<
			std::sync::Mutex<std::collections::HashSet<String>>,
		> = std::sync::OnceLock::new();
		let outcome = match outcome {
			"committed" => crate::session::TransferOutcome::Committed,
			"failed" => crate::session::TransferOutcome::Failed {
				code: crate::api::error::ErrorCode::IoError,
				message: Some("injected by Core::__test_transfer_finish".to_string()),
			},
			"cancelled" => crate::session::TransferOutcome::Cancelled {
				reason: "injected by Core::__test_transfer_finish".to_string(),
			},
			_ => return false,
		};
		// 首次登记 / 幂等语义的 seen 集合留在钩子里（钩子私有状态，不进 `Inner`），
		// 注册表操作在 `Inner::finish_test_transfer`（H5 字段私有化后 `impl Core`
		// 不再能摸 `test_transfer_registry`，见 `api/core/inner.rs`）。
		let seen = TEST_TRANSFER_SEEN
			.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
		let first_sighting = seen
			.lock()
			.unwrap_or_else(std::sync::PoisonError::into_inner)
			.insert(transfer_id.to_string());
		self.inner
			.finish_test_transfer(transfer_id, &outcome, cache_sha256, first_sighting)
	}

	/// 从 Core 内部发一条**类型化**事件（唯一推荐入口）。
	///
	/// `instance_id` / `seq` / `ts_ms` 由事件 sink 统一附加；业务代码不得自己拼
	/// `{"type": ...}` JSON（G10 门禁）。剩余 2 个手拼 JSON 的调用点
	/// （`peer_changed` / `ITEM_DELETED`）在 G10 豁免清单里登记，仍走 `Inner::emit`。
	pub fn emit_event(&self, event: crate::api::events::CoreEvent) {
		// 阶段 1 置位后，producer 入口永久静默（pump 侧的静默另由
		// “排空→发 Stopped→线程退出”的测试保证，两者不重复）。
		if self.inner.lifecycle().phase().is_stopping() {
			return;
		}
		self.inner.event_sink().emit(event);
	}

	/// §4.5.1：在**命令边界**生成一个请求 id（`request_id` / `transfer_id`）。
	///
	/// 该 id 由边界生成并立即返回给壳，随后同一条 id 出现在结算事件里
	/// （`ITEM_META_ADDED` 的 policy、`INGEST_REJECTED.request_id`、
	/// `CONTENT_CACHED.transfer_id`），这样壳不必用「事件顺序」推断因果
	/// （§4.5.6 使用约束 3）。
	#[must_use]
	pub fn new_request_id(&self) -> String {
		crate::util::id::new_uuid_v4()
	}

	/// §4.5.4 / A4 / CF2：`list_history` **双向 keyset** 分页。
	///
	/// 参数（`after_seq` 归一化 `Some(0) => None`（首拉）后与 `before_seq` **互斥**，
	/// 同时给返回 `Err`）：
	/// - `after_seq = None` / `Some(0)`：首拉，返回**最新**一页（`history_id` 倒序）；
	/// - `before_seq = Some(n)`：历史浏览，返回比 `n` 更旧的倒序一页（“加载更多”）；
	/// - `after_seq = Some(n)`（`n != 0`）：增量，扫 `history_changes` 的
	///   `change_seq > n`（**升序**一页）。
	///
	/// JSON 形状：`{items, deleted, next_seq, prev_seq, has_more}`。
	/// - `next_seq`：**`change_seq`** 水位（`after_seq` 的下一次取值）。增量方向取
	///   本页扫到的最大 `change_seq`（没有新变更时保持调用方水位）；首拉/浏览方向取
	///   账号 `MAX(change_seq)`，不会被浏览页推低。**不要**再用 `history_id` 或事件
	///   信封的 `seq` 当游标（三者不同源）；
	/// - `prev_seq`：浏览游标（本页最小 `history_id`，下一次的 `before_seq`）；
	///   已到最旧或增量方向时为 `null`；
	/// - `has_more`：**该方向**是否还有下一行（浏览 = 还有更旧，增量 = 还有更新）。
	///
	/// # 删除也能被增量发现（CF2）
	///
	/// 增量方向不再按 `history_id`（插入序）过滤，而是按 append-only 变更日志的
	/// `change_seq`：删除（用户软删或保留策略硬删）各占一个序号，所以**删掉一条
	/// 旧条目之后，`deleted` 里仍会出现它**——即使它已经不在 `history` / `items` 里。
	/// `items` 只包含“当前仍可见”的条目（`history` 行存在且未软删）。
	///
	/// 窗口限制：变更日志按 TTL（默认 7 天，`CB_CHANGE_LOG_TTL_MS`）裁剪，消费者落后
	/// 超过窗口时低水位的删除记录已被裁掉，需要重新全量拉取。
	///
	/// 只读只读池，不占写连接；SQL 用 keyset（不用 OFFSET，分页期间有新写入也
	/// 不会跳行/重复）。
	///
	/// # 过滤（F2）
	///
	/// `filter` 对应 C ABI 的 `kind` / `device_id` / `from_ms` / `to_ms`，谓词在
	/// SQL 里作用在 **`items`** 侧（`i.kind` / `i.owner_device_id` /
	/// `i.created_ts_ms`），因此**不改变**游标语义：`has_more` / `prev_seq` /
	/// `next_seq` 仍描述匹配行。时间范围是**闭区间** `from_ms..=to_ms`（含两端）；
	/// `from_ms > to_ms` 是参数错误（返回 `Err`，FFI 侧映射 `INVALID_MESSAGE`），
	/// 不是“查不到行”。四个字段全省略等于不过滤（行为与 F2 之前一致）。
	pub fn list_history_page(
		&self,
		after_seq: Option<i64>,
		before_seq: Option<i64>,
		limit: usize,
		filter: &crate::store::HistoryFilter<'_>,
	) -> anyhow::Result<serde_json::Value> {
		// B5/D3（§4.4.9）：查询入口一律先过关闭守卫，与 `api/queries.rs` 同款、
		// 同一条错误文案。关闭后页面查询既不读只读池也不读内存投影——否则外壳
		// 在 shutdown 之后轮询分页会拿到“看起来正常”的空/旧快照。
		self.ensure_query_ready()?;
		let page = self.inner.store_reader().list_history_page(
			&self.inner.config().account_uid,
			after_seq,
			before_seq,
			limit,
			filter,
		)?;
		Ok(serde_json::json!({
			"items": page.items,
			"deleted": page.deleted,
			"next_seq": page.next_seq,
			"prev_seq": page.prev_seq,
			"has_more": page.has_more,
		}))
	}

	/// §4.5.4 ：`list_peers` 增量分页（内存投影，零 SQL / 零往返）。
	///
	/// JSON 形状：`{peers, deleted, next_seq, has_more}`；`after_seq = None` /
	/// `Some(0)` 等同“首拉”。`deleted` 当前恒为空（对端没有“删除”语义，离线由
	/// `state` 表达）；`has_more` 恒 false（快照一次读完）。
	pub fn list_peers_page(&self, after_seq: Option<u64>) -> anyhow::Result<serde_json::Value> {
		// B5/D3：同上——关闭后不得再返回内存投影（统一错误，不伪造空快照）。
		self.ensure_query_ready()?;
		let after = after_seq.unwrap_or(0);
		let snapshot = self.inner.peers_snapshot();
		let peers: Vec<crate::api::PeerStatus> = snapshot
			.peers
			.iter()
			.filter(|entry| entry.last_seq > after)
			.map(crate::api::queries::peer_status_from_entry)
			.collect();
		Ok(serde_json::json!({
			"peers": peers,
			"deleted": Vec::<String>::new(),
			"next_seq": snapshot.next_seq,
			"has_more": false,
		}))
	}
}

// 单元测试探针见 `Inner::gc_cas_full_walks`：`run_gc` 在 CPU 槽位
// 线程执行，thread-local 计数会让测试线程永远读到 0，因此改为 per-Core 原子。

#[cfg(test)]
impl Core {
	// 可以在这里添加针对 M1 的测试辅助方法
}

#[cfg(test)]
mod tests;

/// §4.9.8 单写者静态契约：`core.db` 的**唯一写连接打开点**。
///
/// `cb_core/tests/single_writer_probe.rs` 以 `api/mod.rs` 为准做静态断言
/// （“生产路径必须由 Core 启动路径打开写连接”），所以这个打开点留在 facade
/// 文件里，而不是 `api/core/lifecycle.rs`；`StoreHost::spawn` 的交接在
/// `api/core/lifecycle.rs` 的 store 组闭包里。
///
/// 失败以 [`InitError`]（`step = "store.open"`）返回，由
/// [`Core::try_init`] 回滚已建立的执行体。
fn open_store_group(
	cfg_store: &CoreConfig,
	log_store_group: &LogSink,
	progress: &crate::runtime::Progress<'_>,
) -> Result<(Store, Arc<StoreReader>, bool), InitError> {
	progress.step("store.open");
	let store = match Store::open(&cfg_store.data_dir) {
		Ok(s) => {
			if s.rebuilt {
				log_store_group.log_warn(
					"Init",
					&format!(
						"core.db schema changed (-> v{}): ALL content/identity tables were dropped and recreated, \
                                     including trusted_peers and peer_rules. Pairing data is lost by design; \
                                     devices must re-pair with the password.",
						crate::store::SCHEMA_VERSION
					),
					Some(&format!(
						"核心库 schema 已切换到 v{}：所有内容/身份表（含 trusted_peers 与 peer_rules）\
                                     已按设计销毁重建，配对数据丢失，设备需重新输入密码配对。",
						crate::store::SCHEMA_VERSION
					)),
				);
			} else {
				log_store_group.log_info(
					"Init",
					"Store initialized successfully",
					Some("存储初始化成功"),
				);
			}
			s
		}
		Err(e) => {
			log_store_group.log_error(
				"Init",
				&format!("Failed to initialize Store: {e}"),
				Some(&format!("存储初始化失败: {e}")),
				Some(&e.to_string()),
			);
			// §4.4.8：「路径/DB 失败」= 启动失败；H3 起以 Err 返回（由 try_init 回滚）。
			return Err(InitError::new("store.open", format!("{e:#}")));
		}
	};
	let rebuilt = store.rebuilt;
	progress.step("store.host");
	let reader = Arc::new(StoreReader::open(&cfg_store.data_dir));
	Ok((store, reader, rebuilt))
}
