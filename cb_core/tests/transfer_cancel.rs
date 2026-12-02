//! §4.4.10 / §4.5.1：传输取消与「唯一收口」的集成回归（可在无网络环境下断言的部分）。
//!
//! 能稳定断言的契约：
//! 1. `ensure_content_cached` 的边界 `transfer_id` 与 `CONTENT_CACHED.transfer_id`
//!    **是同一条 id**（§4.5.6 约束 3；本机命中路径同步结算）；
//! 2. `cancel_transfer` 在无网络（`disable_network=true`）时是**安全 no-op**：
//!    不 panic、不伪造 `CONTENT_CACHED`/`TRANSFER_CANCELLED`、不破坏已就绪缓存；
//! 3. 正常路径不残留 `*.tmp` / `*.partial` 中间文件（CAS 提交是原子的）。
//!
//! 4. “传输中取消”的幂等收口（同一 transfer 的 6 条结束路径只有第一个生效、
//!    未完成内容不得被标成 `present`）：经 `Core::__test_transfer_finish`
//!    （`#[doc(hidden)]` 测试钩子，D5-G3 / t55）在无网络环境构造并驱动
//!    `TransferRegistry::finish_transfer`；状态机本身仍是 crate 私有。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use cb_core::api::{AppConfig, Core, CoreConfig, CoreEventSink};
use cb_core::clipboard::ClipboardSnapshot;

#[derive(Default)]
struct CollectSink {
	events: Mutex<Vec<Value>>,
}

impl CollectSink {
	fn events(&self) -> Vec<Value> {
		self.events.lock().unwrap().clone()
	}
}

impl CoreEventSink for CollectSink {
	fn emit(&self, event_json: String) {
		if let Ok(value) = serde_json::from_str::<Value>(&event_json) {
			self.events.lock().unwrap().push(value);
		}
	}
}

fn core_in(dir: &Path, sink: Arc<CollectSink>) -> (Core, PathBuf) {
	let cache_dir = dir.join("cache");
	let cfg = CoreConfig {
		device_id: "dev-transfer".to_string(),
		device_name: "probe".to_string(),
		account_uid: "acct-probe".to_string(),
		account_password: "probe-password".to_string(),
		data_dir: dir.join("data").to_string_lossy().into_owned(),
		cache_dir: cache_dir.to_string_lossy().into_owned(),
		app_config: AppConfig::default(),
		disable_network: true,
	};
	let sink: Arc<dyn CoreEventSink> = sink;
	(
		Core::try_init(cfg, sink).expect("Core must initialize"),
		cache_dir,
	)
}

fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
	let deadline = Instant::now() + timeout;
	while Instant::now() < deadline {
		if predicate() {
			return true;
		}
		std::thread::sleep(Duration::from_millis(10));
	}
	predicate()
}

fn ingest_text(core: &Core, text: &str) -> cb_core::model::ItemMeta {
	core.ingest_local_copy_blocking(ClipboardSnapshot::Text {
		text_utf8: text.to_string(),
		ts_ms: cb_core::util::now_ms(),
	})
	.expect("local ingest must succeed")
}

fn content_cached_for(events: &[Value], transfer_id: &str) -> Option<Value> {
	events
		.iter()
		.find(|event| {
			event["type"] == "CONTENT_CACHED"
				&& event["payload"]["transfer_id"].as_str() == Some(transfer_id)
		})
		.cloned()
}

fn count_transfer_events(events: &[Value], kind: &str, transfer_id: &str) -> usize {
	events
		.iter()
		.filter(|event| {
			event["type"] == kind && event["payload"]["transfer_id"].as_str() == Some(transfer_id)
		})
		.count()
}

fn walk_files(dir: &Path, out: &mut Vec<PathBuf>) {
	let Ok(entries) = std::fs::read_dir(dir) else {
		return;
	};
	for entry in entries.flatten() {
		let path = entry.path();
		if path.is_dir() {
			walk_files(&path, out);
		} else {
			out.push(path);
		}
	}
}

/// §4.5.6 约束 3：本机命中时 `CONTENT_CACHED.transfer_id` == 边界返回值。
#[test]
fn local_hit_reports_the_boundary_transfer_id() {
	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(CollectSink::default());
	let (core, _cache_dir) = core_in(dir.path(), Arc::clone(&sink));

	let meta = ingest_text(&core, "transfer-cancel probe body");
	let transfer_id = core
		.ensure_content_cached(&meta.item_id, None)
		.expect("local content must be served from cache");
	assert!(!transfer_id.is_empty(), "边界必须生成 transfer_id");

	assert!(
		wait_until(Duration::from_secs(10), || content_cached_for(
			&sink.events(),
			&transfer_id
		)
		.is_some()),
		"本机命中必须发出 CONTENT_CACHED（transfer_id={transfer_id}）"
	);
	let event = content_cached_for(&sink.events(), &transfer_id).expect("CONTENT_CACHED");
	assert_eq!(
		event["payload"]["request_id"],
		Value::String(transfer_id.clone()),
		"本机命中时 request_id 与 transfer_id 是同一条 id（§4.5.6）"
	);
	assert_eq!(event["payload"]["local_ref"]["item_id"], meta.item_id);
}

/// §4.4.10：无网络时 `cancel_transfer` 是安全 no-op——不 panic、不伪造事件、不破坏缓存。
#[test]
fn cancel_transfer_without_network_is_a_safe_noop() {
	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(CollectSink::default());
	let (core, _cache_dir) = core_in(dir.path(), Arc::clone(&sink));

	let meta = ingest_text(&core, "cancel probe body");
	let transfer_id = core
		.ensure_content_cached(&meta.item_id, None)
		.expect("local hit");
	assert!(
		wait_until(Duration::from_secs(10), || content_cached_for(
			&sink.events(),
			&transfer_id
		)
		.is_some()),
		"先等结算事件到达，再取消"
	);
	let cached_before = count_transfer_events(&sink.events(), "CONTENT_CACHED", &transfer_id);

	// 已完成后再取消：必须是 no-op（无网络 sender → 不投递任何命令）。
	core.cancel_transfer(&transfer_id);
	// 未知 id 取消：同样不得 panic。
	core.cancel_transfer("transfer-that-never-existed");
	std::thread::sleep(Duration::from_millis(200));

	let events = sink.events();
	assert_eq!(
		count_transfer_events(&events, "CONTENT_CACHED", &transfer_id),
		cached_before,
		"取消已完成传输不得重复发 CONTENT_CACHED"
	);
	assert_eq!(
		count_transfer_events(&events, "TRANSFER_CANCELLED", &transfer_id),
		0,
		"无网络的取消是 no-op：不得伪造 TRANSFER_CANCELLED（真实取消由会话层上报）"
	);

	// 缓存仍然可用：再次 ensure 依旧命中并返回新的边界 id。
	let again = core
		.ensure_content_cached(&meta.item_id, None)
		.expect("取消不得破坏已就绪的本地缓存");
	assert_ne!(again, transfer_id, "每次调用边界都生成新的 transfer_id");
	assert!(
		core.get_item_meta(&meta.item_id)
			.expect("get_item_meta")
			.is_some(),
		"取消不得删除条目元数据"
	);
}

/// §4.9.6 / §4.4.10：正常路径不残留 `*.tmp` / `*.partial` 中间文件（提交是原子的）。
#[test]
fn local_hit_leaves_no_partial_or_tmp_files() {
	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(CollectSink::default());
	let (core, cache_dir) = core_in(dir.path(), Arc::clone(&sink));

	let meta = ingest_text(&core, "tmp probe body");
	let transfer_id = core
		.ensure_content_cached(&meta.item_id, None)
		.expect("local hit");
	assert!(
		wait_until(Duration::from_secs(10), || content_cached_for(
			&sink.events(),
			&transfer_id
		)
		.is_some()),
		"等结算事件到达"
	);

	let mut files = Vec::new();
	walk_files(&cache_dir, &mut files);
	let leftovers: Vec<&PathBuf> = files
		.iter()
		.filter(|path| {
			let name = path
				.file_name()
				.and_then(|name| name.to_str())
				.unwrap_or_default();
			name.ends_with(".tmp") || name.ends_with(".partial")
		})
		.collect();
	assert!(
		leftovers.is_empty(),
		"CAS 提交后不得残留中间文件: {leftovers:?}"
	);
}

/// §4.4.10：传输中取消的**唯一收口**（`finish_transfer` 幂等）与“未完成内容不得标 present”。
///
/// 构造方式（D5-G3 / t55）：`Core::__test_transfer_finish`（`#[doc(hidden)]`，仅测试）
/// 在无网络环境登记一条“进行中”传输并驱动唯一收口；6 条结束路径用 6 次调用模拟。
#[test]
fn cancel_mid_transfer_finishes_once_and_never_marks_content_present() {
	let dir = tempfile::tempdir().expect("tempdir");
	let sink = Arc::new(CollectSink::default());
	let (core, cache_dir) = core_in(dir.path(), Arc::clone(&sink));

	// 准备一条 present=1 的 content_cache 行：作为“未完成传输”的 cache 键。
	let meta = ingest_text(&core, "mid-transfer probe");
	let cache_sha = meta.content.sha256.clone();
	let present_before = core
		.probe_store_write({
			let sha = cache_sha.clone();
			move |store| store.get_cache_present(&sha)
		})
		.expect("read cache present");
	assert!(present_before, "测试前提：本机摄入后该内容 present=1");

	let transfer_id = "t55-mid-transfer";
	// 第 1 条结束路径：取消 —— 唯一收口必须首次生效。
	assert!(
		core.__test_transfer_finish(transfer_id, "cancelled", Some(cache_sha.as_str())),
		"首次收口必须返回 true"
	);
	// 其余 5 条结束路径撞进来：完成/失败/取消/失败/完成 —— 全部必须是 no-op。
	for outcome in ["committed", "failed", "cancelled", "failed", "committed"] {
		assert!(
			!core.__test_transfer_finish(transfer_id, outcome, None),
			"重复收口必须返回 false（outcome={outcome}）"
		);
	}
	assert!(
		!core.__test_transfer_finish(transfer_id, "unknown-outcome", None),
		"未知 outcome 不得生效，也不得 panic"
	);

	// 事件层面：6 条路径只产生一条 TRANSFER_CANCELLED，且绝不伪造 CONTENT_CACHED。
	assert!(
		wait_until(Duration::from_secs(10), || count_transfer_events(
			&sink.events(),
			"TRANSFER_CANCELLED",
			transfer_id
		) == 1),
		"6 条结束路径撞一起只能产生一条 TRANSFER_CANCELLED"
	);
	assert_eq!(
		count_transfer_events(&sink.events(), "CONTENT_CACHED", transfer_id),
		0,
		"取消不得伪造 CONTENT_CACHED"
	);

	// 未完成内容不得标 present：收口把 cache 键修正为 present=0。
	let present_after = core
		.probe_store_write({
			let sha = cache_sha.clone();
			move |store| store.get_cache_present(&sha)
		})
		.expect("read cache present");
	assert!(!present_after, "取消后未完成内容不得 present=1");

	// 收口只删一次、无残留 tmp（重复收口不得 panic 或再删）。
	let mut files = Vec::new();
	walk_files(&cache_dir, &mut files);
	assert!(
		files
			.iter()
			.all(|path| !path.to_string_lossy().ends_with(".tmp")),
		"取消后不得残留 tmp"
	);
}
