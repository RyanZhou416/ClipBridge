// cb_core/src/session/transfer/effects.rs
//
// §4.4.10 / §4.4.3：`TransferEffects` 的**生产适配器** —— 把 `registry` 与具体句柄解耦。
//
// `registry.rs` 只认 `TransferEffects::{emit, remove_tmp, set_cache_present}` 三个副作用，
// 因此它的 12 个单测可以用 `RecordingEffects` 伪造副作用；本文件是 session 层的唯一实现：
//
// - `emit`             → 旧 `CoreEventSink`（过渡期经 `EventSinkProxy` 补信封，见 t17）。
//                        序列化的是 `CoreEvent` 本身（`type` + 扁平字段），不是手写 JSON。
// - `remove_tmp`       → 直接删 tmp 文件（成功路径已 rename 走，剩下的都是半成品）。
// - `set_cache_present` → `StoreHandle::mark_cache_present/missing`（`content_cache` 修正）。
//
// **阻塞边界（t36，t2 复核）**：`StoreHandle` 的阻塞 API（`run_write` /
// `try_call_blocking`）内部走有界阻塞投递，并带 `debug_assert_blocking_context`
// （要求当前不在 async 上下文）。`finish_transfer` 可能被 actor 的 async 分支调用，
// 所以这里只在拿得到 tokio runtime 时把修正交给 `spawn_blocking`
// （fire-and-forget：收尾修正不允许阻塞事件与状态机）；没有 runtime（纯同步测试）
// 时直接调用。
//
// **为什么这里不换成 `run_write_async`**（t2 决策）：`set_cache_present` 是
// **同步 trait 方法**，调用链是 6 条结束路径 → 同步收口 `finish_transfer` →
// 公开同步钩子 `Core::__test_transfer_finish`。要在这里 `.await` 就得把
// `TransferEffects` + `finish_transfer` + 钩子整条链改成 async，而同步钩子没有
// 合法的 `block_on` 入口（M1 门禁只允许驱动入口 block_on），代价与收益不成比例。
// 真正的 async 迁移点在 session 侧：`recv/finalize.rs::handle_receiver_done` 已改用
// `StoreHandle::run_write_async`（见那里的注释）。

use std::path::PathBuf;
use std::sync::Arc;

use super::registry::TransferEffects;
use super::state::TransferOutcome;
use super::SessionActor;
use crate::api::events::CoreEvent;
use crate::api::CoreEventSink;
use crate::planes::store::StoreHandle;

/// 生产环境的副作用执行者（每个 actor 一个，按需构造，克隆开销可忽略）。
pub(crate) struct SessionTransferEffects {
	sink: Arc<dyn CoreEventSink>,
	store: StoreHandle,
}

impl SessionTransferEffects {
	pub(crate) fn new(sink: Arc<dyn CoreEventSink>, store: StoreHandle) -> Self {
		Self { sink, store }
	}
}

impl TransferEffects for SessionTransferEffects {
	fn emit(&self, event: CoreEvent) {
		// 过渡期：旧 sink 只接受 JSON 字符串；`EventSinkProxy`（t17）负责补 `instance_id/seq/
		// ts_ms/type/payload` 信封。这里序列化 `CoreEvent` 即可，禁止再手拼 JSON。
		match serde_json::to_string(&event) {
			Ok(json) => self.sink.emit(json),
			Err(error) => eprintln!("[transfer] failed to serialize transport event: {error}"),
		}
	}

	fn remove_tmp(&self, path: PathBuf) {
		match std::fs::remove_file(&path) {
			Ok(()) => {}
			Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
			Err(error) => eprintln!(
				"[transfer] failed to remove tmp {}: {error}",
				path.display()
			),
		}
	}

	fn set_cache_present(&self, cache_sha256: String, present: bool) {
		let store = self.store.clone();
		let now_ms = crate::util::time::now_ms();
		let apply = move || {
			// `StoreHandle` 没有 present=true 的专用命令：成功路径走通用写命令。
			let result = if present {
				store.run_write(move |s| s.mark_cache_present(&cache_sha256, now_ms))
			} else {
				store.mark_cache_missing(cache_sha256, now_ms)
			};
			if let Err(error) = result {
				eprintln!("[transfer] content_cache present fix failed: {error}");
			}
		};
		// 阻塞边界见模块文档：async 上下文里必须走阻塞池（StoreHandle 的 blocking_send
		// 在 tokio worker 上会 panic）。
		match tokio::runtime::Handle::try_current() {
			Ok(handle) => {
				// 刻意 detach：JoinHandle 丢弃即分离，副作用任务不阻塞调用方。
				drop(handle.spawn_blocking(apply));
			}
			Err(_) => apply(),
		}
	}
}

/// 接线原语：6 条结束路径只调用这三个方法（阶段 B）。
impl SessionActor {
	/// 构造副作用适配器（内部只克隆 `Arc`/句柄）。
	pub(crate) fn transfer_effects(&self) -> SessionTransferEffects {
		SessionTransferEffects::new(self.sink.clone(), self.store.clone())
	}

	/// 登记一条新传输（`Planned`）：permit / tmp / cache 键都交给注册表托管。
	///
	/// 返回 `false` 表示 id 已存在（绝不覆盖：覆盖会丢掉旧传输的 permit/tmp）。
	pub(crate) fn transfer_register(
		&mut self,
		transfer_id: impl Into<String>,
		permit: Option<tokio::sync::OwnedSemaphorePermit>,
		tmp_paths: Vec<PathBuf>,
		cache_sha256: Option<String>,
	) -> bool {
		self.transfer_registry
			.register(transfer_id, permit, tmp_paths, cache_sha256)
	}

	/// **唯一收口**：表达结论即可，事件/permit/tmp/`content_cache` 由注册表按顺序处理。
	///
	/// 幂等：对已收口的 id 再调一次返回 `false`（6 条路径撞在一起时只有第一个生效）。
	///
	/// `outcome` 按值接收：5 处调用点都写 `TransferOutcome::Failed { .. }` 这类长结构体
	/// 字面量，改成 `&outcome` 会让每处都多一层 `&` 包裹且更易读性下降；这里内部只透传
	/// 引用给 `finish_transfer`，没有额外拷贝（结构体本身是 Copy 友好的小枚举 + 两个 String）。
	#[allow(clippy::needless_pass_by_value)]
	pub(crate) fn transfer_finish(&mut self, transfer_id: &str, outcome: TransferOutcome) -> bool {
		let effects = self.transfer_effects();
		self.transfer_registry
			.finish_transfer(transfer_id, &outcome, &effects)
	}

	/// 未登记传输的**可见性兜底**：`ContentBegin` 的早期拒绝（磁盘不足 / 非法
	/// transfer_id / 头不匹配）发生在 `transfer_register` 之前，没有槽位可收口；
	/// 但事件仍必须让壳看到。唯一的事件序列化点仍是 `effects.rs`（不重新手拼 JSON）。
	pub(crate) fn transfer_emit_unregistered(&self, event: CoreEvent) {
		self.transfer_effects().emit(event);
	}
}
