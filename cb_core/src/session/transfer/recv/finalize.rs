// cb_core/src/session/transfer/recv/finalize.rs
//
// t52 阶段 1（纯移动，零语义变更）：`ContentEnd` → 最终化任务 → 完成事件；成功/失败
// 收尾仍统一走 `registry::TransferRegistry::finish_transfer`。

use super::*;
use crate::api::events::CoreEvent;

/// `CONTENT_CACHED.local_ref` 的载荷（C-1/t38：结构化序列化，不手拼 JSON）。
///
/// 定义在模块级而不是函数体内：`clippy::items_after_statements` 把「语句之后
/// 再声明 item」视为可读性问题（也让类型在测试里无法复用）。
#[derive(serde::Serialize)]
struct LocalRef<'a> {
	local_path: &'a str,
	item_id: &'a str,
	mime: &'a str,
	kind: &'a str,
	sha256: &'a str,
	total_bytes: u64,
}

/// 最终化收口前「写回 + MIME 查询」的降级结论（T1，纯函数便于无 socket 回归）。
///
/// 历史缺陷：这两步各自用 `?` 把错误抛出 `handle_receiver_done`，而
/// `CONTENT_CACHED` 与唯一收口 `transfer_finish` 都在函数末尾 —— 写回/MIME 一失败
/// 就**跳过收口**：注册表槽位与 permit 永久泄漏、对端收不到 `TRANSFER_FAILED`，
/// 并且 `run_loop` 的 select 分支会把 Err 继续上抛，直接拆掉整条会话。
///
/// 现在语义固定为（顺序即优先级）：
/// - 写回彻底失败 → [`Self::Failed`]：调用方必须 `transfer_finish(Failed)` 收口，
///   绝不能发 `CONTENT_CACHED`（否则壳以为内容已可用）；
/// - MIME 查询失败 → 降级为空串继续（`local_ref.mime/kind` 只是展示字段）。
#[derive(Debug)]
pub(crate) enum FinalizeMarkDecision {
	/// 写回成功：可以发 `CONTENT_CACHED` 并收口为 `Committed`。
	Proceed {
		marked_sha: String,
		marked_rows: usize,
		mime: String,
		/// MIME 查询失败的细节（`Some` 时调用方记一条 warn；`mime` 已降级为空串）。
		mime_warning: Option<String>,
	},
	/// 写回失败：必须收口为 `Failed`（`outcome` 就是唯一收口的入参）。
	Failed {
		detail: String,
		outcome: TransferOutcome,
	},
}

/// 最终化写回 + MIME 查询的降级判定（T1 的**唯一**语义出处）。
///
/// 参数已是"扁平化后的结果"（`anyhow::Error` / `JoinError` 由调用方转成 `String`），
/// 这样本函数可以被无 socket 的单元测试直接驱动。
pub(crate) fn finalize_mark_decision(
	mark: std::result::Result<(String, usize), String>,
	mime: std::result::Result<Option<String>, String>,
) -> FinalizeMarkDecision {
	match mark {
		Ok((marked_sha, marked_rows)) => {
			let (mime, mime_warning) = match mime {
				Ok(mime) => (mime.unwrap_or_default(), None),
				Err(error) => (String::new(), Some(error)),
			};
			FinalizeMarkDecision::Proceed {
				marked_sha,
				marked_rows,
				mime,
				mime_warning,
			}
		}
		Err(detail) => FinalizeMarkDecision::Failed {
			outcome: TransferOutcome::Failed {
				code: crate::api::error::ErrorCode::IoError,
				message: Some(detail.clone()),
			},
			detail,
		},
	}
}

impl SessionActor {
	/// 处理对端的 `ContentEnd`（语义：**finalize now**）。
	///
	/// 顺序契约：发送端先 `finish()` 数据流（FIN = 字节全部到达），再在控制流上发
	/// `ContentEnd`。两条流是独立 QUIC 流，交付顺序无法保证，因此这里必须同时
	/// 处理两种先后：
	///
	/// - 数据流已 FIN → 立即进入最终化；
	/// - 数据流已接入但未 FIN → 标记 `end_received`，等 `PayloadEvent::Finished`；
	/// - 数据流头还没到 → 标记 `end_received` 并记下时间，由
	///   [`Self::sweep_idle_receivers`] 在宽限后判 `PAYLOAD_STREAM_MISSING`。
	///   绝不阻塞等待，也绝不 finalize 一个空的 tmp 文件。
	///
	/// 关键：actor 主循环只负责把"最终化"交给独立任务并登记 `Committing` 占位符，
	/// 绝不在 select 循环里等待 flush/close/commit/materialize（2 GiB 文件或慢磁盘
	/// 会阻塞整条连接的全部帧）。最终化任务完成后通过 `receiver_done_tx` 回报，
	/// 由 select 的完成事件分支处理。
	pub(crate) fn handle_content_end(&mut self, req_id: &str) {
		let decision = {
			let Some(ReceiverState::Receiving {
				ranges,
				end_received,
				end_wait_started_ms,
				..
			}) = self.receivers.get_mut(req_id)
			else {
				// 重复 End（Committing）或未知 req_id：忽略，与旧行为一致。
				return;
			};
			let route = content_end_route(ranges.all_finished(), *end_received);
			if route == ContentEndRoute::WaitForPayload {
				*end_received = true;
				// 从"第一次知道有区间没完成"开始计宽限；sweep 超时后判
				// TRANSFER_RANGE_MISSING。
				*end_wait_started_ms = now_ms();
			}
			route
		};

		if decision == ContentEndRoute::FinalizeNow {
			self.begin_finalize(req_id);
		}
	}

	/// 所有计划区间都 FIN 且 `ContentEnd` 已到达：把最终化交给独立任务。
	///
	/// `Committing` 占位符在最终化完成前一直占用 req_id —— 期间同 req_id 的
	/// `ContentBegin` 被当作重复 Begin 忽略，`ContentEnd` 也被忽略，不会有第二个
	/// writer 与旧 commit 竞争同一个 tmp 文件。
	pub(crate) fn begin_finalize(&mut self, req_id: &str) {
		let Some(ReceiverState::Receiving {
			tx,
			budget,
			stats,
			handle,
			item_id,
			file_id,
			transfer_id,
			expected_sha256,
			total_bytes,
			started_ts_ms,
			mime,
			ranges,
			..
		}) = self.take_receiving(req_id)
		else {
			return;
		};

		// 数据流已全部 FIN，接收任务已退出；用同一组 tx/budget 构造最终化 inbox。
		// t20 B-2：进入 Finalizing（成功提交只允许从 Finalizing 迁移到 Committed）。
		// 空传输（没有任何 payload 流，如 0 字节文件）没有 attach 过，先补一格 Streaming。
		if self
			.transfer_registry
			.transition(req_id, TransferState::Finalizing)
			.is_err()
		{
			let _ = self
				.transfer_registry
				.transition(req_id, TransferState::Streaming);
			let _ = self
				.transfer_registry
				.transition(req_id, TransferState::Finalizing);
		}
		let inbox = ReceiverInbox::new(tx, budget, 0);
		let received_bytes = stats.received_bytes();
		// 只有完整传输（起点 0、区间并集 == 文件大小）才可能在 finalize 时校验
		// 整文件 hash；断点续传部分数据无法用 ContentBegin.sha256 校验。
		let verify_whole_file = ranges.is_whole_file();
		if !verify_whole_file {
			self.log_sink.log_warn(
				"Session",
				&format!(
					"Transfer does not cover the whole file (base_offset={}), skipping whole-file checksum: transfer_id={transfer_id}, received={received_bytes}/{total_bytes}",
					ranges.base_offset
				),
				Some(&format!(
					"传输未覆盖整文件（起点={}），跳过整文件校验: 传输ID={transfer_id}，已收={received_bytes}/{total_bytes}",
					ranges.base_offset
				)),
			);
		}

		// 占位：commit 期间保持 req_id 被占用（也计入并发名额，因为 tmp/fd/Task 还在）。
		self.receivers.insert(
			req_id.to_string(),
			ReceiverState::Committing {
				transfer_id: transfer_id.clone(),
				item_id: item_id.clone(),
				file_id: file_id.clone(),
				expected_sha256: expected_sha256.clone(),
				mime,
				total_bytes,
				started_ts_ms,
				finalize_started_ms: now_ms(),
			},
		);

		let done_tx = self.receiver_done_tx.clone();
		// 独立任务：flush pending → Finish → 等 writer 完成 flush/close/校验/commit。
		// 30s 超时保证卡死的磁盘不会永久占着 writer Task 与 tmp 文件。
		self.tasks.spawn_named("transfer-finalize", async move {
			let result = if let Ok(result) = tokio::time::timeout(
				CONTENT_END_TIMEOUT,
				finalize_receiver(inbox, expected_sha256.clone(), verify_whole_file),
			)
			.await
			{
				result
			} else {
				// 尽力终止 writer；若它卡在 spawn_blocking 的磁盘调用里，abort 只能
				// 释放外层任务，阻塞线程本身无法被取消（见最终报告的残余风险）。
				handle.abort();
				Err((
					"COMMIT_TIMEOUT".to_string(),
					format!("finalize exceeded {}ms", CONTENT_END_TIMEOUT.as_millis()),
				))
			};
			let _ = done_tx
				.send(ReceiverDone {
					transfer_id,
					item_id,
					file_id,
					expected_sha256,
					received_bytes,
					total_bytes,
					started_ts_ms,
					result,
				})
				.await;
		});
	}

	/// 处理最终化任务回报的结果（在 select 分支里调用，不阻塞读帧）。
	///
	/// T1：本函数在成功分支上**永远返回 `Ok(())`** —— 写回/MIME 查询失败只能按
	/// [`finalize_mark_decision`] 降级（失败收口 / 空串继续），绝不把 Err 抛回
	/// select 循环：那会跳过唯一收口并拆掉整条会话。
	pub(crate) async fn handle_receiver_done(&mut self, done: ReceiverDone) -> Result<()> {
		// 无论成功失败都先清掉 Committing 占位符，释放 req_id。
		self.receivers.remove(&done.transfer_id);

		match done.result {
			Ok(outcome) => {
				// 持久化顺序契约（ADR-002 §3.7）：
				// - Synced（always / large-only 小文件）：sync_all 已在 rename 前成功，
				//   此刻才允许上报 CONTENT_CACHED；
				// - Pending（large-only ≥ 8 MiB）：rename 已成功，立即上报完成并把
				//   durable=0 写进库，后台 worker 负责 sync_data；
				// - NotSynced（never）：不做 fsync（旧行为），durable 保持默认 1。
				let durability_pending = outcome.durability == DurabilityOutcome::Pending;
				let final_path = outcome.path;
				let blob_path = outcome.blob_path;

				// 每个传输只写一条汇总（字节数 + 耗时），不再逐块记录
				let elapsed_ms = now_ms() - done.started_ts_ms;
				self.log_sink.log_info(
					"Session",
					&format!("Inbound transfer completed: transfer_id={}, bytes={}/{}, elapsed_ms={elapsed_ms}, sha256={}, durability={:?}", done.transfer_id, done.received_bytes, done.total_bytes, done.expected_sha256, outcome.durability),
					Some(&format!("入站传输成功完成: 传输ID={}，字节数={}/{}，耗时={elapsed_ms}ms，SHA256={}，持久化状态={:?}", done.transfer_id, done.received_bytes, done.total_bytes, done.expected_sha256, outcome.durability)),
				);

				// 【写入，保留写连接】`mark_item_content_cached` 会按 item 自身
				// content.sha256 标记缓存并保留命中行数；只有需要后台补同步时才写
				// durable=0（其余模式为 1）。这是持久化写入，不能走只读池。
				//
				// 注意：B2 的 ContentBegin.sha256 是**整文件** hash（区间哈希不在控制面）；
				// FileList 传输时它只是其中一个文件的 sha，不能直接用来标记
				// content_cache（见 mark_item_content_cached）。
				let store = self.store.clone();
				let transfer_sha = done.expected_sha256.clone();
				let iid = done.item_id.clone();
				let final_path_str = final_path.to_string_lossy().to_string();
				let item_id = done.item_id.clone();
				let file_id = done.file_id.clone();
				let expected_sha256 = done.expected_sha256.clone();

				// 【t2：async 上下文用 `_async` 版】本函数由 `SessionActor` 的 async
				// select 循环 await（`handle_receiver_done` 在 select 分支里调用，
				// 不阻塞读帧），所以持久化写走 `StoreHandle::run_write_async`
				// （`send().await` + 调用方 deadline）：既不占 tokio worker，也不再
				// 为一次写库额外占一个阻塞池线程。写线程上 `mark_item_content_cached`
				// 的整段（读 item sha + 标记 present/durable）仍在同一临界区内。
				//
				// T1（错误升级）：这里**绝不能**用 `?` —— `CONTENT_CACHED` 与唯一收口
				// `transfer_finish` 都在函数末尾，提前返回就会跳过收口（槽位/permit
				// 永久泄漏、对端收不到 `TRANSFER_FAILED`），且 `run_loop` 的 select
				// 分支会把 Err 继续上抛拆掉整条会话。写回失败一律走
				// [`finalize_mark_decision`]：失败 → `transfer_finish(Failed)` 后返回
				// `Ok(())`；只有 MIME 失败降级为空串继续。
				let mark = store
					.run_write_async(move |s| {
						mark_item_content_cached(
							s,
							&iid,
							&transfer_sha,
							now_ms(),
							!durability_pending,
						)
					})
					.await
					.map_err(|error| error.to_string());

				// 【已移到只读池】MIME 只用于 `CONTENT_CACHED` 事件的展示字段
				// (`local_ref.mime` / `kind`)，不参与任何授权或持久化：陈旧快照最多
				// 让事件里的 MIME 落后于元数据更新，不会放行/拒绝任何内容；写连接上
				// 刚完成的 present/durable 标记也不受这条只读查询影响。
				// `JoinError` 与查询错误都扁平化成 `Err(String)`：MIME 失败只能降级，
				// 不允许中断收口。
				let mime_query = {
					let reader = self.store_reader.clone();
					let iid_for_mime = item_id.clone();
					match tokio::task::spawn_blocking(move || reader.get_item_mime(&iid_for_mime))
						.await
					{
						Ok(Ok(mime)) => Ok(mime),
						Ok(Err(error)) => Err(error.to_string()),
						Err(join_error) => Err(format!("mime query task failed: {join_error}")),
					}
				};

				let (marked_sha, marked_rows, mime) = match finalize_mark_decision(mark, mime_query)
				{
					FinalizeMarkDecision::Proceed {
						marked_sha,
						marked_rows,
						mime,
						mime_warning,
					} => {
						if let Some(warning) = mime_warning {
							self.log_sink.log_warn(
								"Session",
								&format!(
									"MIME lookup failed during finalize, degrading to empty mime: transfer_id={}, error={warning}",
									done.transfer_id
								),
								Some(&format!(
									"最终化时 MIME 查询失败，已降级为空串继续收口: 传输ID={}，错误={warning}",
									done.transfer_id
								)),
							);
						}
						(marked_sha, marked_rows, mime)
					}
					FinalizeMarkDecision::Failed { detail, outcome } => {
						// 失败收口：释放槽位/permit、发 `TRANSFER_FAILED`、修正
						// `content_cache.present`（登记了缓存键时），然后正常返回。
						self.log_sink.log_error(
							"Session",
							&format!(
								"Content cache mark failed after commit, finishing transfer as failed: transfer_id={}, detail={detail}",
								done.transfer_id
							),
							Some(&format!(
								"提交后标记内容缓存失败，传输按失败收口: 传输ID={}，详情={detail}",
								done.transfer_id
							)),
							Some(&detail),
						);
						let _ = self.transfer_finish(&done.transfer_id, outcome);
						return Ok(());
					}
				};
				// 简单判断类型（纯展示）
				let kind = if file_id.is_some() {
					"file"
				} else if mime.starts_with("text/") {
					"text"
				} else if mime.starts_with("image/") {
					"image"
				} else {
					"file" // 或 "binary"，但要和文档一致
				};
				if marked_rows == 0 {
					// 0 行说明 content_cache 里没有该 item 的记录（例如元数据已被删除）；
					// 传输本身仍然成功，只记警告，不硬失败。
					self.log_sink.log_warn(
						"Session",
						&format!(
							"mark_cache_present matched 0 rows: item_id={item_id}, item_sha256={marked_sha}, transfer_sha256={expected_sha256}"
						),
						Some(&format!(
							"缓存标记未命中任何行: 项目ID={item_id}，项目SHA256={marked_sha}，传输SHA256={expected_sha256}"
						)),
					);
				}

				// 大文件（large-only ≥ 8 MiB）：durable=0 已经和 present=1 一起落库，
				// 现在把“同步最终 blob”的请求投递给后台 worker。队列有界；满了就
				// 只记警告，行仍然是 durable=0，30 s sweep 会兜底。
				//
				// 不变量：**durability worker 的配置只能来自 `Core::init`**——它在
				// `NetManager` 启动之前就已 claim（见 `api/core/lifecycle.rs` 的 net 组），
				// 所以能走到这条接收路径的 Core 一定已有 worker。这里**不得**再调用
				// `ensure_durability_worker`：旧实现传的是空配置（`None` + 默认
				// WalCheckpointers），一旦它在 init 窗口先抢到 claim，本进程的历史保留 /
				// WAL 维护就永久失效。
				if durability_pending && marked_rows > 0 {
					let queued = self
						.cas
						.enqueue_background_sync(expected_sha256.clone(), marked_sha.clone());
					if !queued {
						self.log_sink.log_warn(
							"Session",
							&format!(
								"durability queue full/closed; transfer stays durable=0 and the 30s sweep will sync it: transfer_id={}, blob={}, cache_sha256={}",
								done.transfer_id,
								blob_path.display(),
								marked_sha
							),
							Some(&format!(
								"后台持久化队列已满/已关闭，本次传输保持 durable=0，由 30s 周期 sweep 补同步: 传输ID={}，blob={}，缓存SHA256={}",
								done.transfer_id,
								blob_path.display(),
								marked_sha
							)),
						);
					}
				}

				let local_ref = serde_json::to_value(LocalRef {
					local_path: &final_path_str,
					item_id: &item_id,
					mime: &mime,
					kind,
					sha256: &expected_sha256,
					total_bytes: done.total_bytes,
				})
				.unwrap_or(serde_json::Value::Null);
				// F5.2：每次入站最终化成功后做一次有界孤儿 blob 清扫。此时
				// content_cache 已标记 present，新 blob 一定在 referenced 集合里；
				// 清扫只处理 >1h 且无任何 DB 引用的孤儿，放在阻塞池里、不阻塞 actor。
				let sweep_cas = self.cas.clone();
				let sweep_store = self.store.clone();
				let sweep_log = self.log_sink.clone();
				self.tasks.spawn_named("orphan-sweep", async move {
					let _ = tokio::task::spawn_blocking(move || {
						crate::api::sweep_orphan_blobs_best_effort(
							&sweep_cas,
							&sweep_store,
							&sweep_log,
							"AfterInboundFinalize",
						);
					})
					.await;
				});

				// C-1（t38）：类型化事件。`request_id` 与 `transfer_id` 相同：入站拉取
				// 的传输 id 由发起方在 `ensure_content_cached` 里生成，完成即结算。
				crate::session::events::emit(
					&self.sink,
					&CoreEvent::ContentCached {
						request_id: done.transfer_id.clone(),
						transfer_id: done.transfer_id.clone(),
						local_ref,
					},
				);

				// t20 B-2：成功提交也走唯一收口（释放 permit / 清 tmp；cache 键未登记
				// 时不重复改 present —— 上面 `mark_item_content_cached` 已完成）。
				let _ = self.transfer_finish(&done.transfer_id, TransferOutcome::Committed);
			}
			Err((code, message)) => {
				self.emit_transfer_failed(&done.transfer_id, &code, &message);
			}
		}
		Ok(())
	}
}
