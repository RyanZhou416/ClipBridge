// cb_core/src/proto/limits.rs
//
// 线上常量的**唯一出处**（§4.3.1 / §4.11）。
//
// 为什么集中：控制流帧与数据流头的长度前缀/上限同时被编解码层、会话层、传输层
// 读取，分散定义必然漂移（同一语义出现两个数字，改一处漏一处）。新增线上常量
// 请只加在这里，不要在 `codec` / `ctrl` / `transfer` 里就地定义。
//
// 本文件只放"线格式契约"级别的常量：帧/头部上限、长度前缀宽度、帧类型标记。
//
// 仍散落在别处的同类常量（G1 的 inScope 只到 `proto/`，需各自 owner 的后续任务
// 迁移，迁移后也只应引用本文件）：
// - `session/actor.rs`：`MAX_PAYLOAD_STREAMS_PER_TRANSFER`（6）、
//   `MAX_PAYLOAD_STREAMS_PER_SESSION`、`RECEIVER_IDLE_TIMEOUT_MS`、
//   `PAYLOAD_HEADER_TIMEOUT`、`CONTENT_END_TIMEOUT`、`HEARTBEAT_TIMEOUT` 等
//   传输/握手超时与 payload 流上限；
// - `transport.rs` / `net.rs`：QUIC 窗口、UDP payload、socket buffer、会话数上限
//   （§4.11 的传输调优常量族）。

/// 控制流帧类型标记（`[u32 LE len][type][payload]` 里的 `type` 字节）。
///
/// B1 起数据面已迁移到独立的每传输数据流（见 [`super::transfer::TransferHeader`]），
/// 控制流上只允许 `CBFrame::Control`，因此这是唯一的合法类型值；其余取值一律按
/// 协议违规拒绝（旧版的 `TYPE=2` Data 帧也在此列）。
pub const FRAME_TYPE_CTRL: u8 = 0x01;

/// 控制帧 `len` 字段覆盖的字节数上限（`len` = Type 字节 + JSON payload）。
///
/// 编码时超出即报错；解码时先按长度前缀拒绝，绝不会按不可信长度分配内存。
pub const MAX_FRAME_SIZE: usize = 10 * 1024 * 1024; // 10MB

/// 最小合法控制帧长度（`len` 只覆盖 Type + Payload）。
///
/// `len == 0` 和 `len == 1` 都必须作为解码错误在消费长度前缀**之前**拒绝：
/// `len == 0` 会让后续 `src[0]` / `split_off(1)` 落在空 `BytesMut` 上（panic 风险），
/// `len == 1` 只有 Type、没有可解析的 JSON。
pub const MIN_FRAME_LEN: usize = 2;

/// 数据流头部的长度前缀字节数（小端 u32）。
pub const TRANSFER_HEADER_LEN_BYTES: usize = 4;

/// 数据流头部的上限（编码后）。防止恶意对端用超大长度前缀迫使我们分配内存。
pub const MAX_TRANSFER_HEADER_BYTES: usize = 64 * 1024;

/// `Hello` / `HelloAck` 里 `device_id` 的字节上限。
///
/// 对端可控且会被写进 `trusted_peers` / 日志 / 事件，必须与入站元数据的
/// `source_device_id`（`store::MAX_ITEM_META_ID_BYTES`，同为 128）对齐：
/// 两个字段都标识"这台设备是谁"，上限不一致只会让一半的非法 id 从另一条路进来。
pub const MAX_HELLO_DEVICE_ID_BYTES: usize = 128;

/// `Hello` / `HelloAck` 里 `device_name` 的字节上限。
///
/// 这是**展示用**字段（设备页显示对端名称），对端可控且会被写进事件
/// （`PEER_ONLINE.name`）与外壳 UI：上限必须独立给出，不能依赖"对端会自觉"。
/// 超限/含控制字符的名称整条丢弃（`None`），绝不做截断 —— 截断会把一个恶意
/// 长名伪装成合法短名，而"没有名字"在外壳侧已经是有明确兜底的正常状态。
pub const MAX_HELLO_DEVICE_NAME_BYTES: usize = 64;
