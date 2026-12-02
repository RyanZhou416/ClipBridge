// cb_core/src/testsupport/core.rs
//
// G5（§4.10.1）：`TestCore` —— 真实 `Core` + 事件收集器 + 独立测试目录。
//
// 断言接口分两层：
// - 类型化（推荐）：`assert_event` / `assert_no_event` / `wait_event` 直接消费
//   `CoreEvent` 枚举与 `seq`（实现见 `testsupport/events.rs`）；
// - 旧接口：`asserter()` 返回按 JSON `Value` 断言的 `EventAsserter`，留给既有
//   用例与手工排查。

use std::sync::Arc;
use std::time::Duration;

use crate::api::events::CoreEvent;
use crate::api::{AppConfig, Core, CoreConfig};

use super::dirs::TestDirs;
use super::events::{CollectedEvent, EventAsserter, EventCollector};

pub struct TestCore {
	pub core: Core,
	pub dirs: TestDirs,
	pub events: Arc<EventCollector>,
}

impl TestCore {
	pub fn with_cfg(crate_tag: &str, test_tag: &str, mut cfg: CoreConfig) -> Self {
		let dirs = TestDirs::new(crate_tag, test_tag);

		// 强制把 DB/CAS 放到测试目录（避免污染 repo 根目录）
		cfg.data_dir.clone_from(&dirs.data_dir);
		cfg.cache_dir.clone_from(&dirs.cache_dir);

		let events = Arc::new(EventCollector::new());
		let sink: Arc<dyn crate::api::CoreEventSink> = events.clone();

		let core = Core::try_init(cfg, sink).expect("test Core must initialize");

		Self { core, dirs, events }
	}

	pub fn new(
		crate_tag: &str,
		test_tag: &str,
		device_id: &str,
		device_name: &str,
		account_uid: &str,
		account_password: &str,
	) -> Self {
		let cfg = CoreConfig {
			device_id: device_id.to_string(),
			device_name: device_name.to_string(),
			account_uid: account_uid.to_string(),
			account_password: account_password.to_string(),
			data_dir: String::new(),
			cache_dir: String::new(),
			app_config: AppConfig {
				gc_history_max_items: 50_000,
				gc_cas_max_bytes: 1_i64 << 60,
				..Default::default()
			},

			// 测试默认不启动网络（避免 bind socket 触发防火墙弹窗）
			disable_network: true,
		};

		Self::with_cfg(crate_tag, test_tag, cfg)
	}

	/// 旧接口：按 JSON `Value` 断言。
	pub fn asserter(&self) -> EventAsserter<'_> {
		EventAsserter::new(&self.events)
	}

	/// 等待并取走第一个满足谓词的 `CoreEvent`（类型化，按枚举断言）。
	pub fn wait_event<F>(&self, within: Duration, matches_event: F) -> Option<CollectedEvent>
	where
		F: Fn(&CoreEvent) -> bool,
	{
		self.events.wait_event(within, matches_event)
	}

	/// 断言在 `within` 内收到满足谓词的事件；超时失败信息会列出已看到的事件。
	pub fn assert_event<F>(&self, within: Duration, matches_event: F) -> CollectedEvent
	where
		F: Fn(&CoreEvent) -> bool,
	{
		self.events.assert_event(within, matches_event)
	}

	/// 断言 `within_ms` 内**没有**满足谓词的事件（§4.10.1 的“不应该发生”）。
	pub fn assert_no_event<F>(&self, within_ms: u64, matches_event: F)
	where
		F: Fn(&CoreEvent) -> bool,
	{
		self.events.assert_no_event(within_ms, matches_event);
	}

	/// 取走已收到的类型化事件（按到达顺序）。
	pub fn drain_events(&self) -> Vec<CollectedEvent> {
		self.events.drain_typed()
	}

	/// 已收到事件的 `seq` 序列（§4.5.6 顺序契约的断言输入）。
	pub fn seqs(&self) -> Vec<u64> {
		self.events.seqs()
	}
}

impl Drop for TestCore {
	fn drop(&mut self) {
		self.core.shutdown();
	}
}
