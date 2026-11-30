// cb_core/src/store/schema/test_hooks.rs
//
// t18 机械拆分：从 store/schema.rs 原样搬出的 test-only 迁移注入钩子（纯移动，零行为变更）。

use std::cell::Cell;

thread_local! {
	/// 让 v3 -> v4 迁移在 DDL 之后故意失败；只在设置它的测试线程上生效。
	static FAIL_V4_MIGRATION: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn set_fail_v4_migration(fail: bool) {
	FAIL_V4_MIGRATION.with(|flag| flag.set(fail));
}

pub(super) fn fail_v4_migration() -> bool {
	FAIL_V4_MIGRATION.with(Cell::get)
}
