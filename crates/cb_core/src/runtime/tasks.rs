#![allow(clippy::disallowed_methods, reason = "G12 任务唯一调度出口")]

use std::future::Future;

use tokio::task::JoinHandle;
use tokio_util::task::TaskTracker;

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
