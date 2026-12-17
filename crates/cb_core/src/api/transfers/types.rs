//! Directed file transfer task DTOs (ADR-011) and host lifecycle signals (§4.4.8 / §4.5.4).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
	Outgoing,
	Incoming,
}

impl TransferDirection {
	pub fn as_str(&self) -> &'static str {
		match self {
			Self::Outgoing => "outgoing",
			Self::Incoming => "incoming",
		}
	}

	pub fn parse(raw: &str) -> Option<Self> {
		match raw {
			"outgoing" => Some(Self::Outgoing),
			"incoming" => Some(Self::Incoming),
			_ => None,
		}
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferTaskState {
	Queued,
	Running,
	Paused,
	Completed,
	Failed,
	Cancelled,
}

impl TransferTaskState {
	pub fn as_str(&self) -> &'static str {
		match self {
			Self::Queued => "Queued",
			Self::Running => "Running",
			Self::Paused => "Paused",
			Self::Completed => "Completed",
			Self::Failed => "Failed",
			Self::Cancelled => "Cancelled",
		}
	}

	pub fn parse(raw: &str) -> Option<Self> {
		match raw {
			"Queued" => Some(Self::Queued),
			"Running" => Some(Self::Running),
			"Paused" => Some(Self::Paused),
			"Completed" => Some(Self::Completed),
			"Failed" => Some(Self::Failed),
			"Cancelled" => Some(Self::Cancelled),
			_ => None,
		}
	}

	pub fn is_terminal(&self) -> bool {
		matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
	}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferControlAction {
	Accept,
	Reject,
	Pause,
	Resume,
	Cancel,
	Retry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskErrorCode {
	TaskDenied,
	TaskConflict,
	TaskNoSpace,
	TaskTooLarge,
	TaskOffline,
	TaskSourceChanged,
	TaskVerifyFailed,
	TaskUnsupported,
}

impl TaskErrorCode {
	pub fn as_str(&self) -> &'static str {
		match self {
			Self::TaskDenied => "TASK_DENIED",
			Self::TaskConflict => "TASK_CONFLICT",
			Self::TaskNoSpace => "TASK_NO_SPACE",
			Self::TaskTooLarge => "TASK_TOO_LARGE",
			Self::TaskOffline => "TASK_OFFLINE",
			Self::TaskSourceChanged => "TASK_SOURCE_CHANGED",
			Self::TaskVerifyFailed => "TASK_VERIFY_FAILED",
			Self::TaskUnsupported => "TASK_UNSUPPORTED",
		}
	}

	pub fn parse(raw: &str) -> Option<Self> {
		match raw {
			"TASK_DENIED" => Some(Self::TaskDenied),
			"TASK_CONFLICT" => Some(Self::TaskConflict),
			"TASK_NO_SPACE" => Some(Self::TaskNoSpace),
			"TASK_TOO_LARGE" => Some(Self::TaskTooLarge),
			"TASK_OFFLINE" => Some(Self::TaskOffline),
			"TASK_SOURCE_CHANGED" => Some(Self::TaskSourceChanged),
			"TASK_VERIFY_FAILED" => Some(Self::TaskVerifyFailed),
			"TASK_UNSUPPORTED" => Some(Self::TaskUnsupported),
			_ => None,
		}
	}

	pub fn wire_code(&self) -> u32 {
		match self {
			Self::TaskDenied => 0x0020,
			Self::TaskConflict => 0x0021,
			Self::TaskNoSpace => 0x0022,
			Self::TaskTooLarge => 0x0023,
			Self::TaskOffline => 0x0024,
			Self::TaskSourceChanged => 0x0025,
			Self::TaskVerifyFailed => 0x0026,
			Self::TaskUnsupported => 0x0027,
		}
	}

	pub fn from_wire_code(code: u32) -> Option<Self> {
		match code {
			0x0020 => Some(Self::TaskDenied),
			0x0021 => Some(Self::TaskConflict),
			0x0022 => Some(Self::TaskNoSpace),
			0x0023 => Some(Self::TaskTooLarge),
			0x0024 => Some(Self::TaskOffline),
			0x0025 => Some(Self::TaskSourceChanged),
			0x0026 => Some(Self::TaskVerifyFailed),
			0x0027 => Some(Self::TaskUnsupported),
			_ => None,
		}
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferSource {
	pub path: String,
	pub rel_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateTransferTaskRequest {
	pub endpoint_id: String,
	pub sources: Vec<TransferSource>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferTask {
	pub task_id: String,
	pub endpoint_id: String,
	pub direction: TransferDirection,
	pub state: TransferTaskState,
	pub reason: Option<String>,
	pub files_total: u32,
	pub files_done: u32,
	pub files_failed: u32,
	pub bytes_total: u64,
	pub bytes_done: u64,
	pub retry_count: u32,
	pub current_transfer_id: Option<String>,
	pub destination_root: Option<String>,
	pub created_ts_ms: i64,
	pub updated_ts_ms: i64,
	pub last_error_code: Option<TaskErrorCode>,
	pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferTaskQuery {
	pub state: Option<TransferTaskState>,
	pub direction: Option<TransferDirection>,
	pub endpoint_id: Option<String>,
	pub after_cursor: Option<String>,
	pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferTaskPage {
	pub tasks: Vec<TransferTask>,
	pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostSignal {
	NetworkChanged,
	SystemSleep,
	SystemWake,
	WindowVisibility,
	AppForeground,
	AppBackground,
}
