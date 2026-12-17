#![allow(clippy::disallowed_methods, reason = "G12 任务唯一调度出口")]

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::task::JoinHandle;
use tokio_util::task::TaskTracker;

use crate::api::error::CoreError;

/// Run blocking work (Argon2id, SQLite, file I/O) on the blocking pool and
/// normalize a join failure into `CoreError::Internal`.
pub async fn run_blocking<F, T>(func: F) -> Result<T, CoreError>
where
	F: FnOnce() -> Result<T, CoreError> + Send + 'static,
	T: Send + 'static,
{
	match tokio::task::spawn_blocking(func).await {
		Ok(result) => result,
		Err(error) => Err(CoreError::Internal {
			reason: format!("blocking task failed: {error}"),
		}),
	}
}

/// The single sanctioned wrapper for background work.
#[derive(Clone)]
pub struct CoreTasks {
	runtime: Arc<Mutex<Option<Runtime>>>,
	handle: Handle,
	tracker: TaskTracker,
}

impl CoreTasks {
	pub fn new() -> Result<Self, CoreError> {
		let runtime = Builder::new_multi_thread()
			.worker_threads(2)
			.thread_name("cb-core-rt")
			.enable_all()
			.build()
			.map_err(|error| CoreError::Internal {
				reason: format!("start core tokio runtime: {error}"),
			})?;
		let handle = runtime.handle().clone();
		Ok(Self {
			runtime: Arc::new(Mutex::new(Some(runtime))),
			handle,
			tracker: TaskTracker::new(),
		})
	}

	pub fn handle(&self) -> &Handle {
		&self.handle
	}

	pub fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
	where
		F: Future + Send + 'static,
		F::Output: Send + 'static,
	{
		self.tracker.spawn_on(future, &self.handle)
	}

	/// Run a future to completion on the Core-owned runtime safely from either
	/// a synchronous thread or an outer Tokio runtime context.
	pub fn block_on_safe<F>(&self, future: F) -> F::Output
	where
		F: Future + Send,
		F::Output: Send,
	{
		let handle = self.handle.clone();
		if Handle::try_current().is_ok() {
			std::thread::scope(|scope| scope.spawn(move || handle.block_on(future)).join())
				.expect("core runtime bridge thread panicked")
		} else {
			handle.block_on(future)
		}
	}

	pub async fn close_and_wait(&self) {
		self.tracker.close();
		self.tracker.wait().await;
	}

	/// Close the tracker, await all tracked tasks (bounded), and shut down the
	/// owned runtime safely even when called from an outer Tokio thread.
	pub fn shutdown(&self) {
		let tracker = self.tracker.clone();
		self.block_on_safe(async move {
			tracker.close();
			let _ = tokio::time::timeout(Duration::from_secs(5), tracker.wait()).await;
		});
		let runtime = self.runtime.lock().take();
		if let Some(rt) = runtime {
			if Handle::try_current().is_ok() {
				let _ = std::thread::spawn(move || {
					rt.shutdown_timeout(Duration::from_secs(3));
				})
				.join();
			} else {
				rt.shutdown_timeout(Duration::from_secs(3));
			}
		}
	}
}
