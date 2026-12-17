//! Directed file transfer control-plane methods and host lifecycle signals on [`Core`].

pub mod types;

pub use self::types::*;

use std::sync::Arc;

use crate::api::core::Core;
use crate::api::error::CoreError;
use crate::domain::transfers::tx_list_tasks_page;
use crate::runtime::tasks;

impl Core {
	/// Create a directed outgoing file-transfer task targeting a trusted peer.
	pub async fn create_transfer_task(
		&self,
		req: CreateTransferTaskRequest,
	) -> Result<String, CoreError> {
		self.ensure_running()?;
		let mesh = self
			.mesh
			.read()
			.clone()
			.ok_or(CoreError::NetworkUnavailable)?;
		mesh.create_transfer_task(req).await
	}

	/// List transfer tasks with keyset pagination (`(created_ts_ms DESC, task_id DESC)`).
	pub async fn list_transfer_tasks(
		&self,
		query: TransferTaskQuery,
	) -> Result<TransferTaskPage, CoreError> {
		self.ensure_running()?;
		let state_db = Arc::clone(&self.state_db);
		tasks::run_blocking(move || state_db.run_read_tx(|tx| tx_list_tasks_page(tx, &query))).await
	}

	/// Apply a control action (`Accept`/`Reject`/`Pause`/`Resume`/`Cancel`/`Retry`)
	/// to an existing transfer task.
	pub async fn control_transfer_task(
		&self,
		task_id: String,
		action: TransferControlAction,
	) -> Result<TransferTask, CoreError> {
		self.ensure_running()?;
		let mesh = self
			.mesh
			.read()
			.clone()
			.ok_or(CoreError::NetworkUnavailable)?;
		mesh.control_transfer_task(task_id, action).await
	}

	/// Deliver a non-blocking host lifecycle or network-change signal to the mesh.
	pub fn on_host_signal(&self, signal: HostSignal) -> Result<(), CoreError> {
		if self.is_shutting_down() {
			return Err(CoreError::ShuttingDown);
		}
		let mesh = self.mesh.read().clone();
		if let Some(mesh) = mesh {
			mesh.on_host_signal(signal);
		}
		Ok(())
	}
}
