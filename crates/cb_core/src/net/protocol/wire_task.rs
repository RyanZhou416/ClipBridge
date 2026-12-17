//! 定向文件传输任务控制面消息 `0x20–0x23` 编解码与校验（主文档 §3.4.5）。

use ciborium::Value;

use crate::net::protocol::sanitize_display_text;
use crate::net::protocol::wire::CtrlMessage;
use crate::net::protocol::wire_cbor::{bad, vmap, Fields, WireDecodeError};
use crate::runtime::budget::TRANSFER_MAX_FILES_HARD;
use crate::util::hash::hex_to_fixed;
use crate::util::path::validate_rel_name;

const MAX_TASK_ID_BYTES: usize = 128;
const MAX_TASK_REL_NAME_BYTES: usize = 255;
const MAX_DISPLAY_TEXT_BYTES: usize = 256;

/// `TaskOffer` 中的单个文件条目（§3.4.5）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFileOffer {
	pub index: u32,
	pub rel_name: String,
	pub size_bytes: u64,
	pub blake3_hex: String,
}

/// `TaskControl` 动作枚举（0 = Pause, 1 = Resume, 2 = Cancel）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TaskControlCode {
	Pause = 0,
	Resume = 1,
	Cancel = 2,
}

impl TaskControlCode {
	pub fn as_u8(self) -> u8 {
		self as u8
	}

	pub fn from_u8(raw: u8) -> Option<Self> {
		match raw {
			0 => Some(Self::Pause),
			1 => Some(Self::Resume),
			2 => Some(Self::Cancel),
			_ => None,
		}
	}
}

pub(crate) fn check_task_id(task_id: &str) -> Result<(), &'static str> {
	if task_id.is_empty() || task_id.len() > MAX_TASK_ID_BYTES {
		return Err("task_id must be 1..=128 UTF-8 bytes");
	}
	if task_id.chars().any(char::is_control) {
		return Err("task_id must not contain control characters");
	}
	Ok(())
}

pub(crate) fn check_task_rel_name(rel_name: &str) -> Result<(), &'static str> {
	if rel_name.len() > MAX_TASK_REL_NAME_BYTES {
		return Err("task rel_name exceeds 255 UTF-8 bytes");
	}
	if rel_name.contains('/') || rel_name.contains('\\') {
		return Err("task rel_name must not contain directory separators");
	}
	if validate_rel_name(rel_name).is_err() {
		return Err("task rel_name failed path safety validation");
	}
	Ok(())
}

pub(crate) fn check_blake3_hex(hex: &str) -> Result<(), &'static str> {
	if hex_to_fixed::<32>(hex).is_err() {
		return Err("blake3_hex must be 64 lowercase hex characters");
	}
	Ok(())
}

pub(crate) fn check_task_offer(
	task_id: &str,
	files: &[TaskFileOffer],
	total_bytes: u64,
) -> Result<(), &'static str> {
	check_task_id(task_id)?;
	if files.is_empty() || files.len() > TRANSFER_MAX_FILES_HARD {
		return Err("TaskOffer files must contain 1..=512 entries");
	}
	let mut computed_total = 0u64;
	for (expected_index, file) in files.iter().enumerate() {
		if file.index != expected_index as u32 {
			return Err("TaskOffer file indices must be contiguous starting at 0");
		}
		check_task_rel_name(&file.rel_name)?;
		check_blake3_hex(&file.blake3_hex)?;
		computed_total = computed_total
			.checked_add(file.size_bytes)
			.ok_or("TaskOffer total_bytes overflows u64")?;
	}
	if computed_total != total_bytes {
		return Err("TaskOffer total_bytes must equal sum of file sizes");
	}
	Ok(())
}

pub(crate) fn check_task_reply(
	task_id: &str,
	accepted: bool,
	code: Option<u32>,
) -> Result<(), &'static str> {
	check_task_id(task_id)?;
	if !accepted && code.is_none() {
		return Err("rejected TaskReply requires code");
	}
	Ok(())
}

pub(crate) fn check_task_file_done(task_id: &str, blake3_hex: &str) -> Result<(), &'static str> {
	check_task_id(task_id)?;
	check_blake3_hex(blake3_hex)
}

pub(crate) fn check_task_control(task_id: &str) -> Result<(), &'static str> {
	check_task_id(task_id)
}

fn encode_file_offer(file: &TaskFileOffer) -> Value {
	vmap(vec![
		(1, Some(Value::from(file.index))),
		(2, Some(Value::from(file.rel_name.as_str()))),
		(3, Some(Value::from(file.size_bytes))),
		(4, Some(Value::from(file.blake3_hex.as_str()))),
	])
}

fn decode_file_offers(value: &Value) -> Result<Vec<TaskFileOffer>, WireDecodeError> {
	let Value::Array(items) = value else {
		return Err(bad("TaskOffer files must be an array"));
	};
	if items.is_empty() || items.len() > TRANSFER_MAX_FILES_HARD {
		return Err(bad("TaskOffer files must contain 1..=512 entries"));
	}
	let mut files = Vec::with_capacity(items.len());
	for item in items {
		let fields = Fields::new(item)?;
		files.push(TaskFileOffer {
			index: fields.u32(1)?,
			rel_name: fields.text(2)?,
			size_bytes: fields.u64(3)?,
			blake3_hex: fields.text(4)?,
		});
	}
	Ok(files)
}

fn display_opt_value(text: Option<&str>) -> Option<Value> {
	text.map(|raw| Value::from(sanitize_display_text(raw, MAX_DISPLAY_TEXT_BYTES)))
}

fn display_opt_field(fields: &Fields<'_>, key: u64) -> Result<Option<String>, WireDecodeError> {
	Ok(fields
		.opt(key, Fields::text)?
		.map(|raw| sanitize_display_text(&raw, MAX_DISPLAY_TEXT_BYTES)))
}

/// 编码 `TaskOffer`（`0x20`）消息体。
pub fn encode_task_offer(
	task_id: &str,
	files: &[TaskFileOffer],
	total_bytes: u64,
	created_ts_ms: i64,
) -> Value {
	vmap(vec![
		(1, Some(Value::from(task_id))),
		(
			2,
			Some(Value::Array(files.iter().map(encode_file_offer).collect())),
		),
		(3, Some(Value::from(total_bytes))),
		(4, Some(Value::from(created_ts_ms))),
	])
}

/// 解码并校验 `TaskOffer`（`0x20`）消息体。
pub fn decode_task_offer(body: &Value) -> Result<CtrlMessage, WireDecodeError> {
	let fields = Fields::new(body)?;
	let task_id = fields.text(1)?;
	let files = decode_file_offers(fields.value(2)?)?;
	let total_bytes = fields.u64(3)?;
	let created_ts_ms = fields.i64(4)?;
	check_task_offer(&task_id, &files, total_bytes).map_err(bad)?;
	Ok(CtrlMessage::TaskOffer {
		task_id,
		files,
		total_bytes,
		created_ts_ms,
	})
}

/// 编码 `TaskReply`（`0x21`）消息体。
pub fn encode_task_reply(
	task_id: &str,
	accepted: bool,
	code: Option<u32>,
	message: Option<&str>,
) -> Value {
	vmap(vec![
		(1, Some(Value::from(task_id))),
		(2, Some(Value::from(accepted))),
		(3, code.map(Value::from)),
		(4, display_opt_value(message)),
	])
}

/// 解码并校验 `TaskReply`（`0x21`）消息体。
pub fn decode_task_reply(body: &Value) -> Result<CtrlMessage, WireDecodeError> {
	let fields = Fields::new(body)?;
	let task_id = fields.text(1)?;
	let accepted = fields.bool(2)?;
	let code = fields.opt(3, Fields::u32)?;
	let message = display_opt_field(&fields, 4)?;
	check_task_reply(&task_id, accepted, code).map_err(bad)?;
	Ok(CtrlMessage::TaskReply {
		task_id,
		accepted,
		code,
		message,
	})
}

/// 编码 `TaskFileDone`（`0x22`）消息体。
pub fn encode_task_file_done(task_id: &str, file_index: u32, blake3_hex: &str) -> Value {
	vmap(vec![
		(1, Some(Value::from(task_id))),
		(2, Some(Value::from(file_index))),
		(3, Some(Value::from(blake3_hex))),
	])
}

/// 解码并校验 `TaskFileDone`（`0x22`）消息体。
pub fn decode_task_file_done(body: &Value) -> Result<CtrlMessage, WireDecodeError> {
	let fields = Fields::new(body)?;
	let task_id = fields.text(1)?;
	let file_index = fields.u32(2)?;
	let blake3_hex = fields.text(3)?;
	check_task_file_done(&task_id, &blake3_hex).map_err(bad)?;
	Ok(CtrlMessage::TaskFileDone {
		task_id,
		file_index,
		blake3_hex,
	})
}

/// 编码 `TaskControl`（`0x23`）消息体。
pub fn encode_task_control(task_id: &str, action: TaskControlCode, reason: Option<&str>) -> Value {
	vmap(vec![
		(1, Some(Value::from(task_id))),
		(2, Some(Value::from(action.as_u8()))),
		(3, display_opt_value(reason)),
	])
}

/// 解码并校验 `TaskControl`（`0x23`）消息体。
pub fn decode_task_control(body: &Value) -> Result<CtrlMessage, WireDecodeError> {
	let fields = Fields::new(body)?;
	let task_id = fields.text(1)?;
	let raw_action = fields.u8(2)?;
	let action = TaskControlCode::from_u8(raw_action)
		.ok_or_else(|| bad("TaskControl action must be 0, 1 or 2"))?;
	let reason = display_opt_field(&fields, 3)?;
	check_task_control(&task_id).map_err(bad)?;
	Ok(CtrlMessage::TaskControl {
		task_id,
		action,
		reason,
	})
}

pub(crate) fn check_task_message(message: &CtrlMessage) -> Option<Result<(), &'static str>> {
	match message {
		CtrlMessage::TaskOffer {
			task_id,
			files,
			total_bytes,
			..
		} => Some(check_task_offer(task_id, files, *total_bytes)),
		CtrlMessage::TaskReply {
			task_id,
			accepted,
			code,
			..
		} => Some(check_task_reply(task_id, *accepted, *code)),
		CtrlMessage::TaskFileDone {
			task_id,
			blake3_hex,
			..
		} => Some(check_task_file_done(task_id, blake3_hex)),
		CtrlMessage::TaskControl { task_id, .. } => Some(check_task_control(task_id)),
		_ => None,
	}
}

pub(crate) fn encode_task_message(message: &CtrlMessage) -> Option<(u32, Value)> {
	match message {
		CtrlMessage::TaskOffer {
			task_id,
			files,
			total_bytes,
			created_ts_ms,
		} => Some((
			0x20,
			encode_task_offer(task_id, files, *total_bytes, *created_ts_ms),
		)),
		CtrlMessage::TaskReply {
			task_id,
			accepted,
			code,
			message,
		} => Some((
			0x21,
			encode_task_reply(task_id, *accepted, *code, message.as_deref()),
		)),
		CtrlMessage::TaskFileDone {
			task_id,
			file_index,
			blake3_hex,
		} => Some((
			0x22,
			encode_task_file_done(task_id, *file_index, blake3_hex),
		)),
		CtrlMessage::TaskControl {
			task_id,
			action,
			reason,
		} => Some((
			0x23,
			encode_task_control(task_id, *action, reason.as_deref()),
		)),
		_ => None,
	}
}

pub(crate) fn decode_task_message(
	msg_type: u32,
	body: &Value,
) -> Option<Result<CtrlMessage, WireDecodeError>> {
	match msg_type {
		0x20 => Some(decode_task_offer(body)),
		0x21 => Some(decode_task_reply(body)),
		0x22 => Some(decode_task_file_done(body)),
		0x23 => Some(decode_task_control(body)),
		_ => None,
	}
}
