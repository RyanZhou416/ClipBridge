//! 定向文件传输与宿主信号域 UniFFI 控制面 DTO（ADR-011、Core 文档 §4.4.8 / §4.5.4）。
//!
//! 每个类型与 `cb_core::api` 的同名类型字段一一对应；本模块只做映射，不复制
//! 任何判定逻辑。控制面 DTO 只承载文本与数值，严禁出现原始字节数组或 Base64 正文。

use cb_core::api::{
	CreateTransferTaskRequest as CoreCreateTransferTaskRequest, HostSignal as CoreHostSignal,
	TaskErrorCode as CoreTaskErrorCode, TransferControlAction as CoreTransferControlAction,
	TransferDirection as CoreTransferDirection, TransferSource as CoreTransferSource,
	TransferTask as CoreTransferTask, TransferTaskPage as CoreTransferTaskPage,
	TransferTaskQuery as CoreTransferTaskQuery, TransferTaskState as CoreTransferTaskState,
};

macro_rules! conv {
	(id, $value:expr) => {
		$value.into()
	};
	(opt, $value:expr) => {
		$value.map(Into::into)
	};
	(vec, $value:expr) => {
		$value.into_iter().map(Into::into).collect()
	};
}

macro_rules! mirror_record {
	($core:ty => $ffi:ty { $($field:ident: $kind:ident),+ $(,)? }) => {
		impl From<$core> for $ffi {
			fn from(value: $core) -> Self {
				Self { $($field: conv!($kind, value.$field),)+ }
			}
		}
		impl From<$ffi> for $core {
			fn from(value: $ffi) -> Self {
				Self { $($field: conv!($kind, value.$field),)+ }
			}
		}
	};
}

macro_rules! mirror_enum {
	($core:ident => $ffi:ident { $($variant:ident),+ $(,)? }) => {
		impl From<$core> for $ffi {
			fn from(value: $core) -> Self {
				match value { $($core::$variant => $ffi::$variant,)+ }
			}
		}
		impl From<$ffi> for $core {
			fn from(value: $ffi) -> Self {
				match value { $($ffi::$variant => $core::$variant,)+ }
			}
		}
	};
}

/// 定向文件传输方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TransferDirection {
	Outgoing,
	Incoming,
}

/// 定向文件传输任务持久化状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TransferTaskState {
	Queued,
	Running,
	Paused,
	Completed,
	Failed,
	Cancelled,
}

/// 任务控制动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TransferControlAction {
	Accept,
	Reject,
	Pause,
	Resume,
	Cancel,
	Retry,
}

/// 定向文件传输失败错误码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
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

/// 发送端本地源文件描述。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TransferSource {
	pub path: String,
	pub rel_name: Option<String>,
}

/// 创建定向文件传输任务请求。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CreateTransferTaskRequest {
	pub endpoint_id: String,
	pub sources: Vec<TransferSource>,
}

/// 定向文件传输任务控制面投影。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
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

/// `list_transfer_tasks` 的 keyset 分页查询。
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct TransferTaskQuery {
	pub state: Option<TransferTaskState>,
	pub direction: Option<TransferDirection>,
	pub endpoint_id: Option<String>,
	pub after_cursor: Option<String>,
	pub limit: Option<u32>,
}

/// `list_transfer_tasks` 的一页结果。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TransferTaskPage {
	pub tasks: Vec<TransferTask>,
	pub next_cursor: Option<String>,
}

/// 宿主生命周期与网络变化信号。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum HostSignal {
	NetworkChanged,
	SystemSleep,
	SystemWake,
	WindowVisibility,
	AppForeground,
	AppBackground,
}

mirror_enum!(CoreTransferDirection => TransferDirection { Outgoing, Incoming });
mirror_enum!(CoreTransferTaskState => TransferTaskState {
	Queued,
	Running,
	Paused,
	Completed,
	Failed,
	Cancelled,
});
mirror_enum!(CoreTransferControlAction => TransferControlAction {
	Accept,
	Reject,
	Pause,
	Resume,
	Cancel,
	Retry,
});
mirror_enum!(CoreTaskErrorCode => TaskErrorCode {
	TaskDenied,
	TaskConflict,
	TaskNoSpace,
	TaskTooLarge,
	TaskOffline,
	TaskSourceChanged,
	TaskVerifyFailed,
	TaskUnsupported,
});
mirror_enum!(CoreHostSignal => HostSignal {
	NetworkChanged,
	SystemSleep,
	SystemWake,
	WindowVisibility,
	AppForeground,
	AppBackground,
});

mirror_record!(CoreTransferSource => TransferSource {
	path: id,
	rel_name: opt,
});

mirror_record!(CoreCreateTransferTaskRequest => CreateTransferTaskRequest {
	endpoint_id: id,
	sources: vec,
});

mirror_record!(CoreTransferTask => TransferTask {
	task_id: id,
	endpoint_id: id,
	direction: id,
	state: id,
	reason: opt,
	files_total: id,
	files_done: id,
	files_failed: id,
	bytes_total: id,
	bytes_done: id,
	retry_count: id,
	current_transfer_id: opt,
	destination_root: opt,
	created_ts_ms: id,
	updated_ts_ms: id,
	last_error_code: opt,
	last_error: opt,
});

mirror_record!(CoreTransferTaskQuery => TransferTaskQuery {
	state: opt,
	direction: opt,
	endpoint_id: opt,
	after_cursor: opt,
	limit: opt,
});

mirror_record!(CoreTransferTaskPage => TransferTaskPage {
	tasks: vec,
	next_cursor: opt,
});
