// cb_core/src/net.rs
//
// t34（G4b）：网络执行体已按 §4.3.1 宿主化到 `planes/net/`；本文件是**兼容壳**，
// `crate::net::{NetCmd, NetManager}` 路径继续可用（lib.rs 无需改动，见其过渡说明）。

pub use crate::planes::net::{NetCmd, NetManager};
