// cb_core/src/session/events.rs
//
// t38 阶段 C-1：会话层的事件出口 —— 会话只构造类型化 `CoreEvent`，不再手拼 JSON。
//
// 过渡期边界（t17）：`CoreEventSink` 仍然只接受 JSON 字符串，由 `EventSinkProxy`
// 负责补 `instance_id/seq/ts_ms` 信封，并把扁平字段归一进 `payload`。序列化的是
// `CoreEvent` 本身（`type` + 扁平字段），线格式与 §4.5.6 一致。
//
// 唯一例外见 `meta.rs`：被逻辑上限拒绝的入站元数据只允许出现计数（不得含对端
// 可控字符串），该约束由事件构造点保证。

use std::sync::Arc;

use crate::api::events::CoreEvent;
use crate::api::CoreEventSink;

/// 序列化并投递一条类型化事件；序列化失败只记诊断，绝不 panic、绝不阻塞。
pub(crate) fn emit(sink: &Arc<dyn CoreEventSink>, event: &CoreEvent) {
	match serde_json::to_string(event) {
		Ok(json) => sink.emit(json),
		Err(error) => eprintln!("[Session] failed to serialize event: {error}"),
	}
}
