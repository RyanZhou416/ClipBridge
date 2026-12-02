// cb_core/src/api/ingest/phases.rs
//
// t2（ingest 性能）：ingest 管线的**分阶段计时**实现。
//
// 为什么单独一个文件：`api/ingest.rs` 已经贴到 G9 的 600 行硬预算（§4.3.4，
// **没有**豁免通道），而带计时的实现在 plan/apply/emit/gc 四段各要一次
// `Instant::now()`；把带计时的实现体搬到这里，`api/ingest.rs` 只留入口与薄壳。
//
// 关键设计：**探针与生产同一条路径**。`ingest_local_copy_with_force` 直接把
// `IngestPhases` 丢弃，只有 `#[cfg(test)] pub(crate)` 的
// `ingest_local_copy_blocking_profiled`（读取者是 `api/ingest/tests.rs` 的两个
// `#[ignore]` 探针）把它交出去。不存在“只给探针用的快路径”，所以量到的就是真实
// 成本：每个阶段多一次 `Instant::now()`（~20ns），对毫秒级 ingest 可忽略。
//
// `apply` 段的两次 store 往返已在 t4 合并成一次（`apply_db_us` 就是那一次）；
// 阶段语义与「改前/改后怎么量才不被机器漂移骗」的方法学（交错 A/B、p50 优先、
// `apply·cas` 的后续候选）都写在 `api/ingest/tests.rs` 的模块注释里。

use std::time::Instant;

use super::{elapsed_us, ingest_error_code, IngestPhases};
use crate::api::events::{CoreEvent, EventOrigin};
use crate::api::Core;
use crate::clipboard::{ClipboardSnapshot, IngestPlan};
use crate::model::ItemMeta;
use crate::net::NetCmd;
use crate::util::now_ms;

impl Core {
	/// 异步管道的**计时实现**（`run_local_ingest_job` 的实体）。
	///
	/// 规划（含 sha256）→ 落库 → CAS → 广播 → 事件 → GC。`broadcast_meta = false`
	/// （`share_mode = local_only`）时**不**投递元数据广播（B1）。失败一律转成
	/// `INGEST_REJECTED` 事件（§4.5.1：业务结果只走事件），同时把结果返回给
	/// 过渡同步桥。各阶段耗时写进 `phases`；生产调用方传一个用完即弃的默认值。
	pub(crate) fn run_local_ingest_job_profiled(
		&self,
		snapshot: &ClipboardSnapshot,
		force: bool,
		broadcast_meta: bool,
		request_id: &str,
		dispatch_started: Instant,
		phases: &mut IngestPhases,
	) -> anyhow::Result<ItemMeta> {
		// dispatch 段在这里结束：差值 =「投递 → job 真正开始跑」的排队时间，
		// 含 CPU 槽位信号量（`min(cpus-1, 4)`）与 tokio 阻塞池的唤醒。
		phases.dispatch_wait_us = elapsed_us(dispatch_started);

		let plan_started = Instant::now();
		let plan = self.plan_local_ingest(snapshot, force);
		phases.plan_us = elapsed_us(plan_started);

		let result = plan
			.and_then(|plan| self.apply_ingest_profiled(&plan, request_id, phases, broadcast_meta));

		if let Err(error) = &result {
			// 拒绝路径也要计时：它同样要写一条日志 + 发 `INGEST_REJECTED`。
			let emit_started = Instant::now();
			let code = ingest_error_code(error);
			let message = format!("{error:#}");
			self.inner.log_sink().log_error(
				"Ingest",
				&format!("Ingest rejected (request_id={request_id}): {message}"),
				Some(&format!("内容摄入被拒绝（请求ID={request_id}）: {message}")),
				Some(&message),
			);
			self.emit_event(CoreEvent::IngestRejected {
				request_id: request_id.to_string(),
				code,
				message: Some(message),
			});
			phases.emit_us += elapsed_us(emit_started);
		}

		result
	}

	/// [`Core::apply_ingest`] 的实体（带分阶段计时）：落库 → CAS → 广播 →
	/// 结算事件 → GC。
	///
	/// `broadcast_meta` 是命令边界透传下来的**元数据广播闸门**（B1）：
	/// `share_mode = local_only` 时为 `false`，管道不会向 NetManager 投递
	/// `BroadcastMeta`；内容本身照常落库/CAS/结算。
	pub(crate) fn apply_ingest_profiled(
		&self,
		plan: &IngestPlan,
		request_id: &str,
		phases: &mut IngestPhases,
		broadcast_meta: bool,
	) -> anyhow::Result<ItemMeta> {
		self.ensure_running()?;

		let now = now_ms();
		let meta_clone = plan.meta.clone();
		let sha = plan.meta.content.sha256.clone();
		let item_id = plan.meta.item_id.clone();

		// `apply` 段：CAS（文件系统，**不持 store 连接**）+ 一次 store 往返落库。
		// 内部再分成 `apply_db_us` / `apply_cas_us`：尾部到底是“store 写线程卡住”
		// 还是“CAS 落盘卡住”，两者的修法完全不同。
		let apply_started = Instant::now();
		let mut db_us = 0.0_f64;
		let mut cas_us = 0.0_f64;

		// Phase A：CAS 去重写入（内容寻址 + 幂等；`put_if_absent` 自己会先查存在性，
		// 所以命中缓存时这里只是一次 `exists`，不会真的写盘）。
		//
		// t4：CAS 必须在落库之前——这样「落库」与「cache 结算」才有机会并进**一次**
		// store 往返（结算要依赖 blob 是否已在盘上）。代价只剩失败顺序：CAS 失败时
		// 现在**不会**再留下一条 present=0 的 item 行（合并前会），DB 失败时可能留下
		// 一个内容寻址的孤儿 blob（由 `sweep_orphan_blobs_best_effort` /
		// `reconcile_cache_presence` 兜底）。
		let cas_started = Instant::now();
		let tmp_name = format!("{}.tmp", plan.meta.item_id);
		let wrote_blob = self
			.inner
			.cas()
			.put_if_absent(&sha, &plan.content_bytes, &tmp_name)?;
		let written = self.inner.cas().blob_exists(&sha);
		cas_us += elapsed_us(cas_started);

		if written {
			let blob_existed_before = !wrote_blob;
			if blob_existed_before {
				// 记录 CAS 去重命中
				self.inner.log_sink().log_debug(
					"Ingest",
					&format!("CAS blob already exists, skipping write: {sha}"),
					Some(&format!("CAS 对象已存在，跳过写入: {sha}")),
				);
			} else {
				// 记录 CAS 写入成功
				self.inner.log_sink().log_info(
					"Ingest",
					&format!("CAS blob written successfully: {sha}"),
					Some(&format!("CAS 对象写入成功: {sha}")),
				);
			}

			// Phase B：落库 + **同事务**结算 cache 行——整段只付一次 store 往返
			// （合并前是 `insert_meta_and_history` + `mark_cache_present`/`touch_cache`
			// 两次，~950µs → ~470µs）。
			let db_started = Instant::now();
			let account_uid = self.inner.config().account_uid.clone();
			let plan_meta = plan.meta.clone();
			// 返回值是**结算前**的 `present`（与合并前的 `CacheRow` 语义一致）；
			// 本地 ingest 不再据此分支，故显式丢弃。
			let _cache_row = self.inner.store().run_write(move |store| {
				store.insert_meta_and_history_with_cache(
					&account_uid,
					&plan_meta,
					now,
					blob_existed_before,
				)
			})?;
			db_us += elapsed_us(db_started);
		} else {
			self.inner.log_sink().log_error(
				"Ingest",
				"CAS write failed: blob missing after put_if_absent",
				Some("CAS 写入失败: put_if_absent 后对象缺失"),
				Some("CAS write failed: blob missing after put_if_absent"),
			);
			anyhow::bail!("CAS write failed: blob missing after put_if_absent");
		}

		phases.apply_db_us += db_us;
		phases.apply_cas_us += cas_us;
		phases.apply_us = elapsed_us(apply_started);

		// `emit` 段：结算事件入队 + 成功日志入队 + 网络广播投递（三者都是“投递”）。
		let emit_started = Instant::now();

		// 结算事件（不需要 store 锁）：§4.5.6 的 `ITEM_META_ADDED{origin=local}`。
		//
		// `request_id` 目前放在 `policy` 里（`CoreEvent::ItemMetaAdded` 还没有一等
		// `request_id` 字段，`api/events.rs` 属事件 owner）。等该字段落地后搬出去，
		// 壳的解析路径不变（都从 payload 里取）。`broadcast_meta` 同步放进 policy：
		// 这是「本次内容有没有出网」的权威投影（B1），壳可据此显示“仅本地”。
		let policy = serde_json::json!({
			"needs_user_confirm": plan.needs_user_confirm,
			"strategy": format!("{:?}", plan.strategy),
			"request_id": request_id,
			"broadcast_meta": broadcast_meta,
		});
		self.emit_event(CoreEvent::ItemMetaAdded {
			meta: plan.meta.clone(),
			origin: EventOrigin::Local,
			policy: Some(policy),
		});

		// 记录摄入成功
		self.inner.log_sink().log_info(
			"Ingest",
			&format!("Ingest applied successfully, item_id: {item_id}"),
			Some(&format!("内容摄入成功，项目 ID: {item_id}")),
		);

		// --- M1 集成：广播元数据到网络 ---
		//
		// B1（§4.5.1）：`share_mode = local_only`（`broadcast_meta = false`）时
		// **不投递**——闸门在投递之前，不是“先发出去再由网络层过滤”。内容已落本地，
		// 该模式只表达“别让对端知道”。
		if broadcast_meta {
			// 探针：只记录“闸门放行”这件事（生产构建里是空函数，见文件末尾）。
			note_meta_broadcast_attempt();
			if let Some(net_tx) = &self.inner.net() {
				// 使用 try_send 避免阻塞，如果通道满了或网络层挂了也不影响本地逻辑
				let _ = net_tx.try_send(NetCmd::BroadcastMeta(Box::new(plan.meta.clone())));
			}
		}

		phases.emit_us += elapsed_us(emit_started);

		// `gc` 段：隐式触发点**按时间节流**（被跳过时这段≈0，正是 t1 的收益来源）。
		let gc_started = Instant::now();
		let _ = self.maybe_run_gc_after_ingest();
		phases.gc_us = elapsed_us(gc_started);

		Ok(meta_clone)
	}
}

// ============================================================================
// B1 探针：元数据广播闸门是否放行（`share_mode = local_only` 必须一次都不放行）
// ============================================================================
//
// 本地摄入**尝试**投递 `BroadcastMeta` 的次数（按线程计）。
//
// 只服务 `api/tests/ingest.rs` 的 `local_only_ingest_does_not_attempt_metadata_broadcast`：
// 本仓单测并行、每个用例各建一个 Core，进程级计数会互相污染；线程级 `Cell` 在
// “同步直接调 `apply_ingest_profiled`”的用例里正好隔离（异步 job 跑在 CPU 槽位
// 线程上，那条路径不读探针——它靠 `policy.broadcast_meta` 投影来断言）。
#[cfg(test)]
thread_local! {
	static META_BROADCAST_ATTEMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn note_meta_broadcast_attempt() {
	META_BROADCAST_ATTEMPTS.with(|count| count.set(count.get() + 1));
}

/// 生产构建：闸门探针不产生任何代码（零成本，也不进公开面）。
#[cfg(not(test))]
fn note_meta_broadcast_attempt() {}

#[cfg(test)]
impl Core {
	/// B1 探针：取走并清零本线程记录到的“元数据广播闸门放行”次数。
	///
	/// 刻意是关联函数（不接收 `&self`）：计数按线程而非按实例，异步 job 线程上的
	/// 计数不属于调用方线程，没有“这个 Core 的计数”可读。
	#[must_use]
	pub(crate) fn probe_take_meta_broadcast_attempts() -> usize {
		META_BROADCAST_ATTEMPTS.with(std::cell::Cell::take)
	}
}
