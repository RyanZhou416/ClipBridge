// cb_core/src/api/core/mod.rs
//
// `api/mod.rs` 瘦身后留下的实现细节（纯移动，零行为变更）。`api/mod.rs` 只做
// facade 与再导出，`crate::api::X` 的既有路径由那里的 `pub use` 保持。
//
//   - `config.rs`      `CoreConfig` / `SecretString`（含 `Debug`/`Drop`/`Zeroize`）
//   - `lifecycle.rs`   `Core::try_init`（可失败；失败逆序回滚已建立的执行体）+ 兼容壳
//                      `Core::init`：store ∥ cas ∥ net 三组并发初始化 + 降级 + 对账
//   - `maintenance.rs` WAL checkpoint 维护、有界空间回收、历史保留配置、启动对账 /
//                      孤儿 blob 清扫
//   - `durability.rs`  `cb-durability-sync` 维护线程（pending 补同步 + 周期 sweep +
//                      周期历史保留 + WAL 节拍）
//   - `backup.rs`      一次性备份的 DTO/格式标识 + 文件工具 + 导出失败注入钩子
//   - `diagnostics.rs` `health()` 聚合快照与对端/事件水位投影
//   - `inner.rs`       `Inner` 字段定义、六阶段关闭编排（§4.4.9）与 `Drop`
pub(crate) mod backup;
pub(crate) mod config;
pub(crate) mod diagnostics;
pub(crate) mod durability;
pub(crate) mod inner;
pub(crate) mod lifecycle;
pub(crate) mod maintenance;

#[cfg(test)]
mod tests;
