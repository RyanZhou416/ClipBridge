// cb_core/src/logs/test_util.rs
//
// t18 机械拆分：从 `logs/mod.rs` 原样搬出的测试辅助（纯移动，零行为变更）。
// `logs::prune` 的测试用例经 `crate::logs::test_util::write_at` 复用。

use super::LogStore;

pub(super) fn write_at(store: &mut LogStore, ts_utc: i64) {
	store
		.write(ts_utc, 2, "Test", "Retention", "message", None, None)
		.unwrap();
}
