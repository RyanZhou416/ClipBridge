use super::common::*;
use crate::api::{AppConfig, Core, CoreConfig, CoreEventSink};
use crate::clipboard::ClipboardSnapshot;
use crate::model::ItemKind;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// 收集事件的测试 sink：`common::mk_core` 的 `PrintSink` 会丢弃事件，
/// 而 t21 的异步语义必须靠「结算事件」来断言。
struct ChannelSink(mpsc::Sender<String>);

impl CoreEventSink for ChannelSink {
	fn emit(&self, event_json: String) {
		let _ = self.0.send(event_json);
	}
}

fn mk_core_with_events(
	sub: &str,
	size_limits: crate::policy::SizeLimits,
) -> (Core, mpsc::Receiver<String>, TestDirs) {
	let dirs = unique_dirs(sub);
	let cfg = CoreConfig {
		device_id: "dev-1".to_string(),
		device_name: "dev1".to_string(),
		account_uid: "acct-uid-1".to_string(),
		account_password: "test_password".to_string(),
		data_dir: dirs.data_dir.clone(),
		cache_dir: dirs.cache_dir.clone(),
		app_config: AppConfig {
			gc_history_max_items: 1_000_000,
			gc_cas_max_bytes: 1_i64 << 60,
			size_limits,
			..Default::default()
		},
		// 单元测试不启动网络（避免 bind socket 触发防火墙弹窗）
		disable_network: true,
	};

	let (tx, rx) = mpsc::channel();
	let sink: Arc<dyn CoreEventSink> = Arc::new(ChannelSink(tx));
	let core = Core::init(cfg, sink);
	(core, rx, dirs)
}

/// 等一条指定 `type` 的事件（10s 上限；事件由 `cb-event-pump` 线程异步投递）。
fn wait_for_event(events: &mpsc::Receiver<String>, ty: &str) -> serde_json::Value {
	let deadline = Instant::now() + Duration::from_secs(10);
	while Instant::now() < deadline {
		match events.recv_timeout(Duration::from_millis(200)) {
			Ok(raw) => {
				if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
					if value["type"] == serde_json::json!(ty) {
						return value;
					}
				}
			}
			Err(mpsc::RecvTimeoutError::Timeout) => {}
			Err(mpsc::RecvTimeoutError::Disconnected) => break,
		}
	}
	panic!("event {ty} did not arrive within 10s");
}

/// t21（§4.5.1）：`ingest_local_copy` 是**命令入口** —— 立刻返回 `request_id`，
/// 落库/哈希/CAS 全在 CPU 槽位内完成，结果只走事件。
#[test]
fn ingest_command_returns_request_id_and_settles_via_events() {
	let (core, events, _dirs) =
		mk_core_with_events("async_ingest", crate::policy::SizeLimits::default());
	let ts = crate::util::now_ms();

	let request_id = core
		.ingest_local_copy(ClipboardSnapshot::Text {
			text_utf8: "async hello".to_string(),
			ts_ms: ts,
		})
		.expect("command must be accepted immediately");
	assert!(!request_id.is_empty(), "边界必须生成 request_id");

	let event = wait_for_event(&events, "ITEM_META_ADDED");
	assert_eq!(event["payload"]["origin"], serde_json::json!("local"));
	assert_eq!(
		event["payload"]["policy"]["request_id"],
		serde_json::json!(request_id),
		"结算事件必须携带与命令返回值相同的 request_id（§4.5.6 约束 3）"
	);
	assert_eq!(event["payload"]["meta"]["kind"], serde_json::json!("text"));

	// 落库也是异步完成的：等历史里能查到同一条 item_id。
	let item_id = event["payload"]["meta"]["item_id"]
		.as_str()
		.expect("item_id")
		.to_string();
	let deadline = Instant::now() + Duration::from_secs(10);
	let mut persisted = false;
	while Instant::now() < deadline {
		if core
			.get_item_meta(&item_id)
			.expect("get_item_meta")
			.is_some()
		{
			persisted = true;
			break;
		}
		std::thread::sleep(Duration::from_millis(20));
	}
	assert!(persisted, "异步摄入必须最终落库: {item_id}");
}

/// t21（§4.8.6 A）：超硬上限是**入口层**同步失败 —— 不投递、不产生结算事件，
/// 错误里带稳定码 `CONTENT_TOO_LARGE`（壳侧按码分支，不看文案）。
#[test]
fn ingest_hard_cap_is_rejected_at_the_boundary_without_events() {
	let limits = crate::policy::SizeLimits {
		hard_text_bytes: 16,
		..Default::default()
	};
	let (core, events, _dirs) = mk_core_with_events("async_ingest_hard", limits);
	let ts = crate::util::now_ms();

	let error = core
		.ingest_local_copy(ClipboardSnapshot::Text {
			text_utf8: "x".repeat(17),
			ts_ms: ts,
		})
		.expect_err("hard cap must be rejected synchronously");
	assert!(
		format!("{error:#}").contains("CONTENT_TOO_LARGE"),
		"入口层错误必须携带稳定码: {error:#}"
	);
	// t23 起 `Core::init` 会持续发 `CORE_PHASE` 启动/就绪事件；"无事件"在这里的
	// 契约含义是**没有结算事件**：被入口层拒绝的命令不投递，因此绝不能出现
	// `ITEM_META_ADDED` / `INGEST_REJECTED`。
	let deadline = Instant::now() + Duration::from_millis(300);
	while Instant::now() < deadline {
		match events.recv_timeout(Duration::from_millis(50)) {
			Ok(raw) => {
				let value: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
				let ty = value["type"].as_str().unwrap_or_default();
				assert!(
					ty != "ITEM_META_ADDED" && ty != "INGEST_REJECTED",
					"被入口层拒绝的命令不投递，不应有结算事件: {raw}"
				);
			}
			Err(mpsc::RecvTimeoutError::Timeout) => {}
			Err(mpsc::RecvTimeoutError::Disconnected) => break,
		}
	}
}

/// t21（§4.5.1）：`ensure_content_cached` 在边界生成 `transfer_id` 并立即返回，
/// 本机命中时 `CONTENT_CACHED.transfer_id` 必须与返回值是同一条 id。
#[test]
fn ensure_content_cached_local_hit_uses_boundary_transfer_id() {
	let (core, events, _dirs) =
		mk_core_with_events("async_content_cached", crate::policy::SizeLimits::default());
	let ts = crate::util::now_ms();
	let meta = core
		.ingest_local_copy_blocking(ClipboardSnapshot::Text {
			text_utf8: "cached body".to_string(),
			ts_ms: ts,
		})
		.expect("ingest");

	let transfer_id = core
		.ensure_content_cached(&meta.item_id, None)
		.expect("local hit must succeed");
	assert!(!transfer_id.is_empty(), "边界必须生成 transfer_id");

	let event = wait_for_event(&events, "CONTENT_CACHED");
	assert_eq!(
		event["payload"]["transfer_id"],
		serde_json::json!(transfer_id),
		"CONTENT_CACHED.transfer_id 必须等于边界返回值"
	);
	assert_eq!(
		event["payload"]["request_id"],
		serde_json::json!(transfer_id),
		"本机命中时 request_id 与 transfer_id 是同一条 id"
	);
}

#[test]
fn ingest_text_smoke() {
	let (core, _dirs) = mk_core("dedup", 1_000_000, 1_i64 << 60);

	let ts = crate::util::now_ms();
	let meta = core
		.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Text {
			text_utf8: "hello world".to_string(),
			ts_ms: ts,
		})
		.unwrap();

	// ItemKind 没实现 Display，所以不要 meta.kind.to_string()
	// 用匹配/相等比较即可：
	assert!(matches!(meta.kind, ItemKind::Text));
}

#[test]
fn ingest_same_text_dedup_cache() {
	let (core, _dirs) = mk_core("dedup", 1_000_000, 1_i64 << 60);

	let text = "same text";
	let bytes = text.as_bytes().to_vec();
	let sha = crate::util::sha256_hex(&bytes);

	let ts1 = crate::util::now_ms();
	let _ = core
		.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Text {
			text_utf8: text.to_string(),
			ts_ms: ts1,
		})
		.unwrap();

	let sha_q = sha.clone();
	let n_cache_1 = core
		.inner
		.store()
		.run_write(move |store| store.cache_row_count_for_sha(&sha_q))
		.unwrap();
	assert_eq!(n_cache_1, 1);

	let ts2 = ts1 + 1;
	let _ = core
		.ingest_local_copy_blocking(crate::clipboard::ClipboardSnapshot::Text {
			text_utf8: text.to_string(),
			ts_ms: ts2,
		})
		.unwrap();

	let sha_q = sha.clone();
	let n_cache_2 = core
		.inner
		.store()
		.run_write(move |store| store.cache_row_count_for_sha(&sha_q))
		.unwrap();
	assert_eq!(n_cache_2, 1);

	assert!(core.inner.cas().blob_exists(&sha));
}
