// cb_core/src/runtime/tasks.rs
//
// t46（§4.4.1 I5）：Core 内所有异步任务的归属登记（`CoreTasks` 薄封装）。
//
// 目标（分步落地，本任务只做基础设施）：**所有 `tokio::spawn` 必须归属某个
// `TaskTracker`，owner 退出即取消**。当前仍有 14 处裸 `tokio::spawn`（arch 门禁
// `i5_detached_spawn_budget_only_shrinks` 已登记书面豁免），迁移在 t47/t48 完成。
//
// 设计约束：
// - **只做薄封装**：内部就是 `Arc<TaskTracker>`，不复制 tokio 的调度逻辑；
// - `Clone` 共享同一 tracker（一个 Core / 一个会话 / 一个网络执行体各一份）；
// - `spawn_named` 的 name 是**调用点标签**：稳定工具链没有任务命名 API
//   （`tokio::task::Builder` 是 `tokio_unstable`），因此暂不真正设置任务名；
//   未来接 tracing 或切换 unstable 时只改本文件；
// - `close()` 之后 `spawn()` 仍会创建任务但**立即 abort**（返回的 `JoinHandle`
//   以 `Cancelled` 结束）——这是“拒绝新任务”的稳定版表达；owner 退出前应先
//   `close()` 再 `wait()`，`wait()` 只等已登记任务。
//
// 关闭编排（t48）用法：阶段 4/6 里 `tasks.close()` → 在有界 deadline 内
// `tasks.wait().await`；`len()` 进 health（`tasks_alive`），只读无锁（原子读）。

use std::future::Future;
use std::sync::Arc;

use tokio::task::JoinHandle;
use tokio_util::task::TaskTracker;

/// Core 内一类任务（Core / 会话 / 网络执行体）的归属 tracker。
#[derive(Clone, Default)]
pub(crate) struct CoreTasks {
	tracker: Arc<TaskTracker>,
}

impl CoreTasks {
	#[must_use]
	pub(crate) fn new() -> Self {
		Self {
			tracker: Arc::new(TaskTracker::new()),
		}
	}

	/// 登记并 spawn 一个任务；`tracker` 关闭后仍会 spawn，但立即 abort。
	pub(crate) fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
	where
		F: Future + Send + 'static,
		F::Output: Send + 'static,
	{
		let handle = self.tracker.spawn(future);
		if self.tracker.is_closed() {
			handle.abort();
		}
		handle
	}

	/// 带调用点标签的 [`Self::spawn`]。
	///
	/// 稳定工具链无法给 tokio 任务设名（`task::Builder` 需 `tokio_unstable`），
	/// 因此 `name` 目前只用于调用点自解释；接入 tracing 后再真正落名。
	pub(crate) fn spawn_named<F>(&self, name: &'static str, future: F) -> JoinHandle<F::Output>
	where
		F: Future + Send + 'static,
		F::Output: Send + 'static,
	{
		let _ = name;
		self.spawn(future)
	}

	/// 关闭 tracker：不再接受“等待语义”，之后 `spawn` 的任务会被立即 abort。
	/// 返回是否**本次**完成了关闭（重复调用返回 false）。
	pub(crate) fn close(&self) -> bool {
		self.tracker.close()
	}

	#[must_use]
	pub(crate) fn is_closed(&self) -> bool {
		self.tracker.is_closed()
	}

	/// 等待所有已登记任务结束（须先 `close()`；未 close 时会一直等新任务）。
	pub(crate) async fn wait(&self) {
		self.tracker.wait().await;
	}

	/// 已登记且未结束的任务数（原子读，无锁；供 health / 单测）。
	#[must_use]
	pub(crate) fn len(&self) -> usize {
		self.tracker.len()
	}

	/// 显式关闭 + **有界**等待：先 close()（拒绝新任务），再等到 len() 归零。
	///
	/// 关闭编排运行在引擎的普通线程里（不在 tokio runtime 内），因此用
	/// TaskTracker::len() 的原子读做同步有界等待，而不是 wait() future
	/// （后者需要 runtime；在这里 lock_on 会额外起 runtime/线程）。
	/// 超时只返回 alse（调用方记录诊断），**不 panic、不死等**。
	pub(crate) fn close_and_wait_bounded(&self, timeout: std::time::Duration) -> bool {
		self.close();
		let deadline = std::time::Instant::now() + timeout;
		loop {
			if self.len() == 0 {
				return true;
			}
			if std::time::Instant::now() >= deadline {
				return false;
			}
			std::thread::sleep(std::time::Duration::from_millis(5));
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::sync::atomic::{AtomicUsize, Ordering};

	/// spawn 计数：登记 N 个任务后 `len()==N`，全部完成后归零。
	#[tokio::test]
	async fn spawn_counts_live_tasks_until_they_finish() {
		let tasks = CoreTasks::new();
		let mut gates = Vec::new();
		for _ in 0..3 {
			let (tx, rx) = tokio::sync::oneshot::channel::<()>();
			gates.push(tx);
			let _handle = tasks.spawn(async move {
				let _ = rx.await;
			});
		}
		assert_eq!(tasks.len(), 3, "spawn 后必须登记 3 个未完成任务");
		drop(gates);
		tasks.close();
		tasks.wait().await;
		assert_eq!(tasks.len(), 0, "全部完成后必须归零");
	}

	/// close 后拒绝新任务：spawn 返回的 JoinHandle 立即被 abort（Cancelled）。
	#[tokio::test]
	async fn close_rejects_new_tasks() {
		let tasks = CoreTasks::new();
		assert!(tasks.close(), "首次 close 返回 true");
		assert!(tasks.is_closed());
		let handle = tasks.spawn(async { 42u32 });
		let joined = handle.await;
		assert!(joined.is_err(), "close 后 spawn 的任务必须被取消");
		assert!(joined.unwrap_err().is_cancelled());
		assert_eq!(tasks.len(), 0);
	}

	/// wait 等待全部任务完成，且与 spawn 顺序无关。
	#[tokio::test]
	async fn wait_waits_for_every_tracked_task() {
		let done = Arc::new(AtomicUsize::new(0));
		let tasks = CoreTasks::new();
		for _ in 0..5 {
			let done = Arc::clone(&done);
			let _handle = tasks.spawn(async move {
				tokio::task::yield_now().await;
				done.fetch_add(1, Ordering::AcqRel);
			});
		}
		tasks.close();
		tasks.wait().await;
		assert_eq!(done.load(Ordering::Acquire), 5);
		assert_eq!(tasks.len(), 0);
	}

	/// §4.4.9 / t50：close_and_wait_bounded 必须先 close 再**有界**等待；
	/// 任务在超时前结束 → true 且 len 归零。
	#[test]
	fn close_and_wait_bounded_returns_true_when_tasks_finish() {
		// 用多线程 runtime：主线程在 close_and_wait_bounded 里阻塞时，任务仍需被驱动。
		let rt = tokio::runtime::Builder::new_multi_thread()
			.worker_threads(1)
			.enable_all()
			.build()
			.expect("test runtime");
		let tasks = CoreTasks::new();
		let (tx, rx) = std::sync::mpsc::channel::<()>();
		let _guard = rt.enter();
		let _handle = tasks.spawn(async move {
			let _ = tokio::task::spawn_blocking(move || rx.recv().ok()).await;
		});
		drop(_guard);
		assert_eq!(tasks.len(), 1, "任务应已登记");
		let releaser = std::thread::spawn(move || {
			std::thread::sleep(std::time::Duration::from_millis(20));
			let _ = tx.send(());
		});
		let started = std::time::Instant::now();
		let drained = tasks.close_and_wait_bounded(std::time::Duration::from_secs(2));
		assert!(drained, "任务结束后必须返回 true");
		assert!(started.elapsed() < std::time::Duration::from_secs(2));
		assert_eq!(tasks.len(), 0);
		assert!(tasks.is_closed(), "必须已 close");
		let _ = releaser.join();
		rt.shutdown_background();
	}

	/// 超时只返回 false（不 panic、不死等），且已经先 close。
	#[test]
	fn close_and_wait_bounded_times_out_without_panicking() {
		let rt = tokio::runtime::Builder::new_multi_thread()
			.worker_threads(1)
			.enable_all()
			.build()
			.expect("test runtime");
		let tasks = CoreTasks::new();
		let (tx, rx) = std::sync::mpsc::channel::<()>();
		let _guard = rt.enter();
		let _handle = tasks.spawn(async move {
			let _ = tokio::task::spawn_blocking(move || rx.recv().ok()).await;
		});
		drop(_guard);
		assert_eq!(tasks.len(), 1);
		let started = std::time::Instant::now();
		let drained = tasks.close_and_wait_bounded(std::time::Duration::from_millis(30));
		assert!(!drained, "任务未结束必须返回 false");
		assert!(started.elapsed() >= std::time::Duration::from_millis(30));
		assert!(
			started.elapsed() < std::time::Duration::from_secs(2),
			"必须有界"
		);
		assert!(tasks.is_closed(), "超时前必须已经 close");
		// 收尾：放行任务，避免测试进程里留下永不结束的阻塞任务。
		let _ = tx.send(());
		rt.shutdown_background();
	}
	/// 重复 close 幂等；`spawn_named` 与 `spawn` 的计数语义一致。
	#[tokio::test]
	async fn close_is_idempotent_and_named_spawn_uses_same_tracker() {
		let tasks = CoreTasks::new();
		let handle = tasks.spawn_named("session-heartbeat", async {
			tokio::task::yield_now().await;
		});
		assert_eq!(tasks.len(), 1);
		handle.await.expect("任务正常完成");
		assert!(tasks.close(), "首次 close 返回 true");
		assert!(!tasks.close(), "第二次 close 返回 false");
	}
}
