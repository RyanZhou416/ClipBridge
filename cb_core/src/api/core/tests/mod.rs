// cb_core/src/api/core/tests/
//
// 从 `api/mod.rs` 的内联测试模块原样搬来（纯移动，断言零变更）：把测试从 facade
// 文件里挪出来，避免为了“测试体积”继续放宽 §4.3.4 的文件行数预算。
mod clear_cache;
mod durability_worker;
mod gc_walk;
mod init_rollback;
mod log_sink_shutdown;
mod startup_reconciliation;
mod stats_reporting;
