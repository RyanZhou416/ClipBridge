#![allow(clippy::disallowed_methods, reason = "G12 任务唯一调度出口")]

use std::future::Future;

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
pub struct CoreTasks {
	tracker: TaskTracker,
}

impl CoreTasks {
	pub fn new() -> Self {
		Self {
			tracker: TaskTracker::new(),
		}
	}

	pub fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
	where
		F: Future + Send + 'static,
		F::Output: Send + 'static,
	{
		self.tracker.spawn(future)
	}

	pub async fn close_and_wait(&self) {
		self.tracker.close();
		self.tracker.wait().await;
	}
}

impl Default for CoreTasks {
	fn default() -> Self {
		Self::new()
	}
}
