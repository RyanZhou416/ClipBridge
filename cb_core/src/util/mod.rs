// cb_core/src/util/mod.rs
//
// L0 叶子能力（§4.3.1 / §4.3.2）：**零内部依赖**，所有层无条件可用。
// 新增纯计算能力一律落在这里，不要在各层复制一份（§4.3.4 决策表、§4.11.1）。
// 三个函数只在唯一归属的子模块里（`hash` / `size` / `time`），本文件只做 `pub use`。
pub mod hash;
pub mod id;
pub mod path;
pub mod size;
pub mod time;

// 顶层转发：`crate::util::{now_ms, sha256_hex, truncate_chars}` 是既有调用方
// （logs/net/api、`cb_core/tests/*`、FFI）使用的路径。实现只在子模块里，这里只做
// re-export，避免出现第二份实现。新代码请直接用 `util::hash::*` / `util::time::*`。
pub use hash::sha256_hex;
pub use size::truncate_chars;
pub use time::now_ms;
