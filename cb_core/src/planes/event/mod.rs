// cb_core/src/planes/event/mod.rs
//
// 事件执行体宿主（§4.4.2 / §4.5.6）：唯一拥有 Core→壳 事件通道与背压策略。
//
// 结构（§4.3.1）：
// - `pump.rs`：唯一回调线程 `cb-event-pump`（关键/进度双通道消费、丢弃上报、
//   `CORE_PHASE{Stopped}` 后永久静默）；**绝不在锁/队列临界区内回调**。
// - `registry.rs`：对等体内存投影（`PEER_*` 事件更新，`list_peers` 无锁读）。
//
// 生产端的队列/序号/丢弃计数在 `api/sink.rs`（t17：为让 FFI 与 Core 共享序号源，
// sink 放在 api 侧并支持注入 `Arc<AtomicU64>`）；本目录只消费，不暴露第二份队列。

pub mod pump;
pub mod registry;

pub use pump::EventPump;
pub use registry::{PeerRegistry, PeerSnapshot};
