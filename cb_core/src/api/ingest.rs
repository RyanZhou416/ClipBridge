// cb_core/src/api/ingest.rs
//
// 本地摄入收敛成「命令入口 + 异步管道」。
// - 命令入口（`ingest_local_copy` / `submit_local_ingest`）：硬上限校验（只看快照
//   自报字节数，O(1)、不算哈希）→ 边界生成 `request_id` → 投递到 `runtime/` 的
//   CPU 槽位 → **立即返回**。调用线程（FFI/壳线程）绝不做 sha256、绝不写盘。
// - 异步管道（`run_local_ingest_job`）：在 `spawn_blocking` + CPU 槽位内完成
//   sha256 → 落库 → CAS → 广播 → 结算事件 `ITEM_META_ADDED{origin=local}` 或
//   `INGEST_REJECTED`。
// - 测试/探针用同步桥（`ingest_local_copy_blocking` / `ingest_local_copy_with_force`）：
//   仅供测试与探针（`perf_probe`、`shutdown_phases` 等）；生产路径是
//   `submit_local_ingest`。它同样把哈希放进 CPU 槽位，只是**等**结果（等的是
//   worker，不是自己算）。
// - lazy fetch（`ensure_content_cached`）：`transfer_id` 在边界生成并立即返回，
//   内容落地与否只走事件，调用方不等 NetManager 回包。
//
// 归属：本地摄入规划/应用、lazy fetch 命中、GC 触发。命令在 `commands.rs`，
// 查询在 `queries.rs`，执行体基座在 `runtime/`。

mod gc;
mod phases;
#[cfg(test)]
mod tests;

use std::time::Instant;

use super::*;
use crate::api::error::ErrorCode;
use crate::api::events::CoreEvent;
use crate::clipboard::{make_ingest_plan, snapshot_kind_and_size, IngestPlan, LocalIngestDeps};
use crate::policy::{decide, PolicyOutcome};

/// 带 §4.7.1 稳定错误码的摄入错误。
///
/// `INGEST_REJECTED.code` 必须是枚举值而不是 message 文本（§4.7.1 禁止字符串
/// 字面量、禁止壳侧靠文案分支），所以异步管道需要一个能携带 `ErrorCode` 的错误。
#[derive(Debug)]
pub(crate) struct IngestError {
	pub(crate) code: ErrorCode,
	pub(crate) message: String,
}

impl IngestError {
	fn err(code: ErrorCode, message: impl Into<String>) -> anyhow::Error {
		anyhow::Error::new(Self {
			code,
			message: message.into(),
		})
	}
}

impl std::fmt::Display for IngestError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(f, "{} ({})", self.message, self.code.as_str())
	}
}

impl std::error::Error for IngestError {}

/// 把摄入失败映射成稳定错误码（事件与后续 FFI 都只看这个码）。
///
/// 这是**唯一的取码口径**：`IngestError` 是 crate 私有类型（FFI / 外壳无法 downcast），
/// 所以 C ABI 边界只能经这个函数取码——例如 `cb_ingest_local_copy` 的超硬上限失败
/// 要发 §4.7.1 的 `CONTENT_TOO_LARGE`，而不是兜底的 `INTERNAL_ERROR`。
///
/// 纯函数：只读 `anyhow` 错误链，不阻塞、不分配、不产生副作用；不暴露 `IngestError`。
pub fn ingest_error_code(error: &anyhow::Error) -> ErrorCode {
	if let Some(ingest) = error.downcast_ref::<IngestError>() {
		return ingest.code;
	}
	if error.downcast_ref::<serde_json::Error>().is_some() {
		return ErrorCode::InvalidMessage;
	}
	if error.downcast_ref::<std::io::Error>().is_some() {
		return ErrorCode::IoError;
	}
	ErrorCode::InternalError
}

impl Core {
	/// 摄入本地剪贴板拷贝（**命令入口，§4.5.1**）：硬上限校验 → `request_id` → 投递，
	/// 立即返回 `request_id`。调用线程不算哈希、不写盘、不碰 DB。
	///
	/// 结算走事件：成功 `ITEM_META_ADDED{origin=local}`（`policy.request_id` 与返回值
	/// 同一条 id），失败 `INGEST_REJECTED{request_id,code}`。
	///
	/// 硬上限（`CONTENT_TOO_LARGE`）是**入口层同步失败**（§4.8.6 A）：此时不投递，
	/// 因此没有任何结算事件。
	#[allow(clippy::needless_pass_by_value)]
	pub fn ingest_local_copy(&self, snapshot: ClipboardSnapshot) -> anyhow::Result<String> {
		self.submit_local_ingest(snapshot, false)
	}

	/// 带 `force` 的命令入口（`force` = 跳过软上限确认，硬上限仍然拒绝）。
	///
	/// 等价于 `submit_local_ingest_with(.., true)`：照常广播元数据。
	#[allow(clippy::needless_pass_by_value)]
	pub fn submit_local_ingest(
		&self,
		snapshot: ClipboardSnapshot,
		force: bool,
	) -> anyhow::Result<String> {
		self.submit_local_ingest_with(snapshot, force, true)
	}

	/// 带 `force` 与**元数据广播闸门**的命令入口（B1 / §4.5.1）。
	///
	/// `broadcast_meta = false`（= `share_mode = local_only`）：内容照常哈希/落库/
	/// CAS/结算，但管道**绝不**向 NetManager 投递 `BroadcastMeta`（闸门在投递之前）。
	#[allow(clippy::needless_pass_by_value)]
	pub fn submit_local_ingest_with(
		&self,
		snapshot: ClipboardSnapshot,
		force: bool,
		broadcast_meta: bool,
	) -> anyhow::Result<String> {
		self.ensure_running()?;

		// 1) 硬上限预检：只看快照自报字节数（`Text.len` / `Image.len` / `files.sum`），
		//    不需要任何哈希；命中即入口层返回 `CONTENT_TOO_LARGE`。
		let (kind, size_bytes) = snapshot_kind_and_size(&snapshot);
		if let PolicyOutcome::RejectedHardCap { code } = decide(
			kind,
			size_bytes,
			force,
			&self.inner.config().app_config.size_limits,
		) {
			return Err(IngestError::err(
				code,
				format!("snapshot exceeds the hard limit ({size_bytes} bytes)"),
			));
		}

		// 2) request_id 由**边界**生成：壳拿到的 id 与结算事件里的 id 是同一条。
		let request_id = self.new_request_id();

		// 3) 投递：哈希/落库/CAS/广播/事件全在 CPU 槽位里跑，这里立刻返回。
		let worker = self.clone();
		let job_request_id = request_id.clone();
		let _handle = self.inner.runtime().spawn_blocking_cpu(move || {
			// 失败已由管道内部转成 `INGEST_REJECTED` 事件，这里没有第二个出口。
			let _ = worker.run_local_ingest_job(&snapshot, force, broadcast_meta, &job_request_id);
		});

		Ok(request_id)
	}

	/// **测试/探针用同步桥**：等同一条异步管道的结果，只是阻塞到结果返回。
	///
	/// `force = false`；sha256 在 CPU 槽位里算，不占调用线程。生产路径是
	/// [`Self::submit_local_ingest`]（投递即返回，结果走事件）。
	#[allow(clippy::needless_pass_by_value)]
	pub fn ingest_local_copy_blocking(
		&self,
		snapshot: ClipboardSnapshot,
	) -> anyhow::Result<ItemMeta> {
		self.ingest_local_copy_with_force(snapshot, false)
	}

	/// 带 `force` 的测试/探针用同步桥（`force` = 跳过软上限确认，硬上限仍然拒绝）。
	///
	/// 与 [`Self::ingest_local_copy_blocking_profiled`] 同一条路径，只是丢弃阶段耗时。
	#[allow(clippy::needless_pass_by_value)]
	pub fn ingest_local_copy_with_force(
		&self,
		snapshot: ClipboardSnapshot,
		force: bool,
	) -> anyhow::Result<ItemMeta> {
		self.ingest_local_copy_with_force_profiled(snapshot, force)
			.map(|(meta, _phases)| meta)
	}

	/// **分阶段计时入口**（分阶段诊断探针）：与 [`Self::ingest_local_copy_with_force`]
	/// 完全同一条路径，额外返回各阶段耗时。
	///
	/// 可见性是 `#[cfg(test)] pub(crate)`（**不上公开面**）：`#[doc(hidden)]` 的数量被
	/// `l3_test_hook_surface_only_shrinks` 锁死，这个入口只给 `api/ingest/tests.rs` 的
	/// `#[ignore]` 性能探针用（`cargo test -p cb_core --release --lib -- --ignored`）。
	#[cfg(test)]
	#[allow(clippy::needless_pass_by_value)]
	pub(crate) fn ingest_local_copy_blocking_profiled(
		&self,
		snapshot: ClipboardSnapshot,
		force: bool,
	) -> anyhow::Result<(ItemMeta, IngestPhases)> {
		self.ingest_local_copy_with_force_profiled(snapshot, force)
	}

	/// 测试/探针同步桥（带/不带计时）的**唯一**实现。
	#[allow(clippy::needless_pass_by_value)]
	fn ingest_local_copy_with_force_profiled(
		&self,
		snapshot: ClipboardSnapshot,
		force: bool,
	) -> anyhow::Result<(ItemMeta, IngestPhases)> {
		let total_started = Instant::now();
		self.ensure_running()?;

		let request_id = self.new_request_id();
		let worker = self.clone();
		let job_request_id = request_id.clone();
		let (tx, rx) = std::sync::mpsc::channel();
		// `dispatch_wait` 的起点：从这里到 job 真正开始（含 CPU 槽位/阻塞池排队）。
		let dispatch_started = Instant::now();
		let _handle = self.inner.runtime().spawn_blocking_cpu(move || {
			let mut phases = IngestPhases::default();
			let result = worker.run_local_ingest_job_profiled(
				&snapshot,
				force,
				true,
				&job_request_id,
				dispatch_started,
				&mut phases,
			);
			// 接收端可能已放弃（调用方线程被回收）：发送失败无需处理。
			let _ = tx.send(result.map(|meta| (meta, phases)));
		});

		let (meta, mut phases) = rx
			.recv()
			.map_err(|_| anyhow::anyhow!("ingest worker exited without sending a result"))??;
		// 总耗时含 spawn / `rx.recv` / `request_id` 等未单独计时的边角。
		phases.total_us = elapsed_us(total_started);
		Ok((meta, phases))
	}

	/// 异步管道（在 CPU 槽位内执行）：规划（含 sha256）→ 落库 → CAS → 广播 → 事件。
	///
	/// `broadcast_meta = false`（`share_mode = local_only`）时跳过元数据广播，详见
	/// [`Self::submit_local_ingest_with`]。失败一律转成 `INGEST_REJECTED` 事件（§4.5.1：
	/// 业务结果只走事件）。实体（含分阶段计时）在 `ingest::phases` 里。
	fn run_local_ingest_job(
		&self,
		snapshot: &ClipboardSnapshot,
		force: bool,
		broadcast_meta: bool,
		request_id: &str,
	) -> anyhow::Result<ItemMeta> {
		let mut phases = IngestPhases::default();
		self.run_local_ingest_job_profiled(
			snapshot,
			force,
			broadcast_meta,
			request_id,
			Instant::now(),
			&mut phases,
		)
	}

	/// §4.5.1：命令/查询入口的存活检查（关闭中一律拒绝）。
	fn ensure_running(&self) -> anyhow::Result<()> {
		if self.inner.is_shutting_down() {
			return Err(IngestError::err(
				ErrorCode::CoreShuttingDown,
				"core already shutdown",
			));
		}
		Ok(())
	}

	/// 规划本地内容的摄入流程：按设备信息/账户配置/大小限制生成 `IngestPlan`，
	/// **不**执行实际存储或 CAS 写入。`force` = 跳过软上限确认（硬上限仍拒绝）。
	pub fn plan_local_ingest(
		&self,
		snapshot: &ClipboardSnapshot,
		force: bool,
	) -> anyhow::Result<IngestPlan> {
		if self.inner.is_shutting_down() {
			anyhow::bail!("core already shutdown");
		}

		// 获取内容类型和大小
		let (content_type, size_bytes) = match snapshot {
			ClipboardSnapshot::Text { text_utf8, .. } => ("Text", text_utf8.len() as i64),
			ClipboardSnapshot::Image { bytes, .. } => ("Image", bytes.len() as i64),
			ClipboardSnapshot::FileList { files, .. } => {
				let total: i64 = files.iter().map(|f| f.size_bytes).sum();
				("FileList", total)
			}
		};

		// 记录规划日志（非阻塞入队，不占 FFI 线程的 SQLite 锁）
		self.inner.log_sink().log_info(
			"Ingest",
			&format!(
				"Planning ingest for clipboard content, type: {content_type}, size: {size_bytes} bytes"
			),
			Some(&format!(
				"正在规划剪贴板内容摄入，类型: {content_type}，大小: {size_bytes} 字节"
			)),
		);

		let deps = LocalIngestDeps {
			device_id: &self.inner.config().device_id,
			device_name: &self.inner.config().device_name,
			account_uid: &self.inner.config().account_uid,
		};

		let size_limits = &self.inner.config().app_config.size_limits;

		make_ingest_plan(&deps, snapshot, size_limits, force)
	}

	/// 应用一个摄入计划：落库 → CAS → 广播 → 结算事件。
	///
	/// `request_id` 必须来自命令边界（[`Self::submit_local_ingest`]）；它会被写进
	/// `ITEM_META_ADDED.policy.request_id`，使壳不必用事件顺序推断因果（§4.5.6 约束 3）。
	/// 本入口等价于「广播元数据」（`broadcast_meta = true`）；`local_only` 的内容请走
	/// [`Self::submit_local_ingest_with`]（B1）。实体（含计时）在 `ingest::phases`。
	pub fn apply_ingest(&self, plan: &IngestPlan, request_id: &str) -> anyhow::Result<ItemMeta> {
		let mut phases = IngestPhases::default();
		self.apply_ingest_profiled(plan, request_id, &mut phases, true)
	}

	/// `AfterIngest` 隐式 GC：通过时间节流后才真正执行 [`Self::run_gc`]。
	///
	/// 依据（release 实测，`cb_core/tests/perf_probe.rs`）：`run_gc` 在 1000 行历史 /
	/// 288 blob 的库上均值 1.01 ms，而 120 B 文本 ingest 只有 4.6 ms ——每次摄入都为
	/// 维护窗口付 ~25%。节流窗口见 [`crate::runtime::budget::GC_AFTER_INGEST_MIN_INTERVAL_MS`]，
	/// 可用环境变量 `CB_GC_AFTER_INGEST_MIN_INTERVAL_MS`（`0` = 不节流）覆盖。
	///
	/// 约束：
	/// - **只有这个隐式触发点**节流；`run_gc("Startup"|"Manual"|"CacheLimit"|
	///   "HistoryLimit")` 与维护线程的周期 GC 一律直连 [`Self::run_gc`]，不受间隔约束；
	/// - 抢窗口用 `compare_exchange`（见 [`crate::runtime::AfterIngestGcState`]）：
	///   并发 ingest 最多一个线程跑 GC，其余立刻返回；
	/// - GC 失败不向上传播：内容已经落库，维护失败不该把一次成功摄入报成失败
	///   （与改造前 `let _ = self.run_gc(..)` 的语义一致）。
	fn maybe_run_gc_after_ingest(&self) -> anyhow::Result<()> {
		let state = self.inner.runtime().after_ingest_gc();
		if !state.try_begin(now_ms()) {
			return Ok(());
		}
		state.record_run();
		self.run_gc("AfterIngest")
	}

	pub fn plan_local_ingest_result(
		&self,
		snapshot: &ClipboardSnapshot,
		force: bool,
	) -> anyhow::Result<PlanResult> {
		let plan = self.plan_local_ingest(snapshot, force)?;
		Ok(PlanResult {
			meta: plan.meta,
			needs_user_confirm: plan.needs_user_confirm,
			strategy: format!("{:?}", plan.strategy),
		})
	}

	pub fn ensure_content_cached(
		&self,
		item_id: &str,
		file_id: Option<&str>,
	) -> anyhow::Result<String> {
		self.ensure_running()?;

		// §4.5.1：`transfer_id` 在**边界**生成并立即返回给壳；同一条 id 会出现在
		// `CONTENT_CACHED.transfer_id`（本机命中）或会话的传输事件（网络路径）。
		let transfer_id = self.new_request_id();

		// ---------- Fast path: 本机内容不走网络 ----------
		// 1) 查元数据（至少要拿到 source_device_id + content.sha256/bytes）
		if let Some(meta) = self.get_item_meta(item_id)? {
			// 你 init 里叫 device_id；这里按你真实字段改
			let my_device_id = &self.inner.config().device_id;

			// 如果内容来源就是本机：直接查本地缓存/CAS
			if meta.source_device_id == *my_device_id {
				// v1：只处理 file_id == None 的简单类型（text/image）
				if file_id.is_none() {
					let content = meta.content;
					// cas_has：判断 sha256 对应 blob 是否存在
					// 新逻辑：命中本机缓存也返回一个可等待的 transfer_id，并同步发 CONTENT_CACHED
					if self.inner.cas().blob_exists(&content.sha256) {
						// kind：与接收侧一致的简单判定（你接收侧也是这么做的）
						let kind = if content.mime.starts_with("text/") {
							"text"
						} else if content.mime.starts_with("image/") {
							"image"
						} else {
							"file"
						};

						// local_path：text 直接给 CAS 路径；image 建议 materialize 带扩展名（可选）
						let local_path = if kind == "image" {
							let ext = if content.mime == "image/png" {
								Some("png")
							} else if content.mime == "image/jpeg" {
								Some("jpg")
							} else if content.mime == "image/gif" {
								Some("gif")
							} else {
								None
							};

							// cas.materialize_blob 已存在
							self.inner
								.cas()
								.materialize_blob(&content.sha256, ext.unwrap_or(""))?
								.to_string_lossy()
								.to_string()
						} else {
							self.inner
								.cas()
								.blob_path(&content.sha256)?
								.to_string_lossy()
								.to_string()
						};

						// local_ref 结构与接收侧保持一致
						let local_ref = serde_json::json!({
							"local_path": local_path,
							"item_id": item_id,
							"mime": content.mime,
							"kind": kind,
							"sha256": content.sha256,
							"total_bytes": content.total_bytes
						});

						// 结算事件：`CONTENT_CACHED`（§4.5.6 类型化事件；不再手拼 JSON）。
						// 本机命中是同步就绪，所以 `request_id == transfer_id`。
						self.emit_event(CoreEvent::ContentCached {
							request_id: transfer_id.clone(),
							transfer_id: transfer_id.clone(),
							local_ref,
						});

						return Ok(transfer_id);
					}
				}
			}
		}

		// ---------- Slow path: 需要走网络（投递即返回，§4.5.1）----------
		let Some(net_tx) = &self.inner.net() else {
			return Err(IngestError::err(
				ErrorCode::ContentUnavailable,
				"network not initialized",
			));
		};

		let (reply, session_reply) = tokio::sync::oneshot::channel();
		net_tx
			.try_send(NetCmd::EnsureContentCached {
				item_id: item_id.to_string(),
				file_id: file_id.map(ToString::to_string),
				force: false,
				reply,
			})
			.map_err(|error| match error {
				// 队列满 = 可重试（§4.8.6 A），关闭 = 停机中。
				mpsc::error::TrySendError::Full(_) => {
					IngestError::err(ErrorCode::CoreBusy, "net command queue is full")
				}
				mpsc::error::TrySendError::Closed(_) => {
					IngestError::err(ErrorCode::CoreShuttingDown, "net manager is closed")
				}
			})?;

		// 不阻塞：把回包交给运行时观察。会话侧目前仍自造 transfer_id
		// （`net/nnetcmd.rs` 的 `EnsureContentCached` 还没有 id 字段），与边界 id
		// 不一致时只记 warn；接线由 net owner 切到 `SessionCmd::RequestTransferWithId`。
		self.watch_session_transfer_id(session_reply, transfer_id.clone());

		Ok(transfer_id)
	}

	/// 观察会话对 `EnsureContentCached` 的回包（**不阻塞调用线程**）。
	///
	/// 回包只用于诊断与错误上报：`CONTENT_CACHED` 由会话自己发。回包超时/丢弃
	/// 都不影响传输本身（它只是同步调用方拿到的返回值）。
	fn watch_session_transfer_id(
		&self,
		session_reply: tokio::sync::oneshot::Receiver<anyhow::Result<String>>,
		boundary_transfer_id: String,
	) {
		let log_sink = self.inner.log_sink().clone();
		let _handle = self.inner.runtime().spawn(async move {
			let observed = tokio::time::timeout(
				std::time::Duration::from_secs(30),
				session_reply,
			)
			.await;
			match observed {
				Ok(Ok(Ok(session_id))) if session_id == boundary_transfer_id => {}
				Ok(Ok(Ok(session_id))) => log_sink.log_warn(
					"Transfer",
					&format!(
						"ensure_content_cached: boundary transfer_id={boundary_transfer_id} but the session used {session_id}; \
                         net wiring to SessionCmd::RequestTransferWithId is still pending"
					),
					Some(&format!(
						"请求正文落地：边界 transfer_id={boundary_transfer_id} 与会话使用的 {session_id} 不一致（net 侧尚未接收边界 id）"
					)),
				),
				Ok(Ok(Err(error))) => log_sink.log_warn(
					"Transfer",
					&format!(
						"ensure_content_cached failed (transfer_id={boundary_transfer_id}): {error:#}"
					),
					Some(&format!(
						"请求正文落地失败（传输ID={boundary_transfer_id}）: {error:#}"
					)),
				),
				Ok(Err(_)) => log_sink.log_warn(
					"Transfer",
					&format!(
						"ensure_content_cached reply channel dropped (transfer_id={boundary_transfer_id})"
					),
					Some(&format!(
						"请求正文落地的回包通道已关闭（传输ID={boundary_transfer_id}）"
					)),
				),
				Err(_) => log_sink.log_warn(
					"Transfer",
					&format!(
						"ensure_content_cached got no reply within 30s (transfer_id={boundary_transfer_id})"
					),
					Some(&format!(
						"请求正文落地 30 秒内无回包（传输ID={boundary_transfer_id}）"
					)),
				),
			}
		});
	}
}

/// ingest 管线的**分阶段耗时**（微秒；分阶段诊断探针，生产代码不读）。
///
/// 各阶段之和 ≈ [`Self::total_us`]，差额是 spawn / `rx.recv` / `request_id` 等
/// 未单独计时的边角。
///
/// 可见性是 `pub(crate)`（**不上公开面**）：只有 crate 内的 `#[ignore]` 性能探针
/// 读它；`cb_core/tests/` 的集成探针看不到它，这是刻意的取舍——不让一个诊断结构体
/// 变成 `cb_core` 的稳定 API，也不去放宽 `l3_test_hook_surface_only_shrinks`。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct IngestPhases {
	/// 投递到 job 真正开始：**含 CPU 槽位 / 阻塞池排队**（嫌疑段之一）。
	pub(crate) dispatch_wait_us: f64,
	/// `plan_local_ingest`：sha256 + 规划日志入队。
	pub(crate) plan_us: f64,
	/// `apply_ingest` 的落库段：SQLite 事务 + CAS 写/去重。
	pub(crate) apply_us: f64,
	/// `apply_us` 的内部分解①：**一次** `cb-store` 写线程往返
	/// （`insert_meta_and_history_with_cache`：落库 + 同事务结算 cache 行）。
	pub(crate) apply_db_us: f64,
	/// `apply_us` 的内部分解②：CAS 的 `blob_exists` + `put_if_absent`（文件系统）。
	///
	/// 拆开是为了回答「尾部卡在 store 写线程，还是卡在 CAS 落盘」——两者的修法
	/// 完全不同（SQLite/WAL 调优 vs 写入路径/引用策略）。
	pub(crate) apply_cas_us: f64,
	/// `run_gc("AfterIngest")`；被时间节流跳过时≈0（时间节流的收益在这里）。
	pub(crate) gc_us: f64,
	/// 结算事件入队 + 成功日志入队 + 网络广播 `try_send`。
	pub(crate) emit_us: f64,
	/// 调用方视角总耗时（含未单独计时的边角）。
	pub(crate) total_us: f64,
}

/// `Instant` → 微秒（探针与测试共用；单位与 perf_probe 一致）。
#[allow(
	clippy::cast_precision_loss,
	reason = "探针数据是微秒级墙钟，f64 的 53 bit 精度绰绰有余"
)]
pub(crate) fn elapsed_us(started: Instant) -> f64 {
	started.elapsed().as_nanos() as f64 / 1_000.0
}

/// 测试探针（`AfterIngest` GC 节流）。
///
/// 为什么是 `#[cfg(test)]` 而不是 `#[doc(hidden)] pub fn`：arch 门禁
/// `l3_test_hook_surface_only_shrinks` 把 `#[doc(hidden)]` 的数量锁在 7 且只许
/// 变小，新增一个就得放宽那条门禁——而放宽门禁正是它存在的原因。`cfg(test)`
/// 只在内联单测里可见，生产二进制里连符号都没有（也正是 `TEST_HOOK_EXEMPTIONS`
/// 注释里写的收敛方向）。
#[cfg(test)]
impl Core {
	/// `AfterIngest` 隐式 GC **真正发起**过多少次（读节流状态的 `runs`）。
	pub(crate) fn probe_gc_run_count(&self) -> u64 {
		self.inner.runtime().after_ingest_gc().runs()
	}

	/// 直接设置 `AfterIngest` GC 的最小间隔（毫秒；`0` = 不节流）。
	///
	/// 用 setter 而不是 `CB_GC_AFTER_INGEST_MIN_INTERVAL_MS`：`cargo test` 是单
	/// 进程多线程，改 env 会让并行用例互相污染；这里改的是**本 Core 自己的快照**。
	pub(crate) fn probe_set_gc_after_ingest_interval_ms(&self, ms: i64) {
		self.inner
			.runtime()
			.after_ingest_gc()
			.set_min_interval_ms(ms);
	}
}
