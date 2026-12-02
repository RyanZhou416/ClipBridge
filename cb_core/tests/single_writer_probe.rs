//! §4.4.2 / §4.9.8 / §4.11.2 #14：`core.db` **单写者执行体**的集成回归。
//!
//! 契约（`ClipBridge项目核心文档.md` §4.9.8）：
//! 1. 所有写命令都经同一个 `cb-store` 线程**串行**执行（调用方并发 ≠ 写入并发）；
//! 2. 写连接永远只有一条，因此并发写**不会**出现 `SQLITE_BUSY`；
//! 3. 命令队列**有界**且**不静默丢弃**（可靠写路径：满队列阻塞等待）；
//! 4. 满队列**快速失败**：可重试/可观测路径用 `try_call_blocking`/`try_run_write`，
//!    队列满时立即返回可重试的 `STORE_BUSY`（`StoreError::Busy`），绝不丢弃；
//!    必须落盘的写路径仍走 `blocking_send`（阻塞等待，不丢）。

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use cb_core::api::{AppConfig, Core, CoreConfig, CoreEventSink};

struct NoopSink;
impl CoreEventSink for NoopSink {
	fn emit(&self, _event_json: String) {}
}

fn core_in(dir: &Path) -> Core {
	let cfg = CoreConfig {
		device_id: "dev-single-writer".to_string(),
		device_name: "probe".to_string(),
		account_uid: "acct-probe".to_string(),
		account_password: "probe-password".to_string(),
		data_dir: dir.join("data").to_string_lossy().into_owned(),
		cache_dir: dir.join("cache").to_string_lossy().into_owned(),
		app_config: AppConfig::default(),
		disable_network: true,
	};
	Core::try_init(cfg, Arc::new(NoopSink)).expect("Core must initialize")
}

/// 收集 `cb_core/src` 的源码（静态契约断言的输入）。
fn sources() -> Vec<(String, String)> {
	fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
		let Ok(entries) = std::fs::read_dir(dir) else {
			return;
		};
		for entry in entries.flatten() {
			let path = entry.path();
			if path.is_dir() {
				walk(&path, root, out);
				continue;
			}
			if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
				continue;
			}
			let Ok(text) = std::fs::read_to_string(&path) else {
				continue;
			};
			let rel = path
				.strip_prefix(root)
				.unwrap_or(&path)
				.to_string_lossy()
				.replace('\\', "/");
			out.push((rel, text));
		}
	}

	let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
	let mut out = Vec::new();
	walk(&root, &root, &mut out);
	out
}

/// 只保留代码行（丢掉 `//`/`///`/块注释续行），避免注释里的名字造成假阳性。
fn code_lines<'a>(text: &'a str) -> impl Iterator<Item = &'a str> + 'a {
	text.lines().filter(|line| {
		let trimmed = line.trim_start();
		!(trimmed.starts_with("//") || trimmed.starts_with("/*") || trimmed.starts_with('*'))
	})
}

/// §4.9.8：并发提交写命令时，**写入线程上的并发度必须是 1**。
#[test]
fn concurrent_writes_are_serialized_by_the_single_writer() {
	let dir = tempfile::tempdir().expect("tempdir");
	let core = Arc::new(core_in(dir.path()));
	let active = Arc::new(AtomicUsize::new(0));
	let max_active = Arc::new(AtomicUsize::new(0));

	let mut handles = Vec::new();
	for _ in 0..8 {
		let core = Arc::clone(&core);
		let active = Arc::clone(&active);
		let max_active = Arc::clone(&max_active);
		handles.push(std::thread::spawn(move || {
			for _ in 0..8 {
				let active = Arc::clone(&active);
				let max_active = Arc::clone(&max_active);
				core.probe_store_write(move |store| {
					let now = active.fetch_add(1, Ordering::AcqRel) + 1;
					let _ = max_active.fetch_max(now, Ordering::AcqRel);
					// 在写线程里做一次真实写入 + 一小段停留：若存在第二个写线程，
					// 这段停留会让并发观测到 2。
					let sha = "a".repeat(64);
					store.mark_cache_missing(&sha, 1)?;
					std::thread::sleep(Duration::from_millis(1));
					active.fetch_sub(1, Ordering::AcqRel);
					Ok(())
				})
				.expect("write command must be accepted");
			}
		}));
	}
	for handle in handles {
		handle.join().expect("writer thread must not panic");
	}

	assert_eq!(
		max_active.load(Ordering::Acquire),
		1,
		"写命令必须在同一个 cb-store 线程上串行执行；观察到并发度 > 1 说明出现了第二个写者"
	);
}

/// §4.9.8：并发写不得以 `SQLITE_BUSY` 失败（只可能有一条写连接）。
#[test]
fn concurrent_writes_never_surface_sqlite_busy() {
	let dir = tempfile::tempdir().expect("tempdir");
	let core = Arc::new(core_in(dir.path()));
	let base = cb_core::util::now_ms();

	let mut handles = Vec::new();
	for worker in 0..8_i64 {
		let core = Arc::clone(&core);
		handles.push(std::thread::spawn(move || {
			for round in 0..16_i64 {
				let sha = format!("{:064x}", worker * 100 + round);
				let ts = base + worker * 100 + round;
				core.probe_store_write(move |store| store.mark_cache_missing(&sha, ts))
					.expect("并发写必须成功（单写者下不存在 SQLITE_BUSY）");
			}
		}));
	}
	for handle in handles {
		handle.join().expect("writer thread must not panic");
	}
}

/// §4.9.8 静态契约：命令队列有界、且命令面没有 `try_send` 丢弃路径。
#[test]
fn store_command_queue_is_bounded_and_never_dropped_silently() {
	let plane = sources()
		.into_iter()
		.find(|(rel, _)| rel == "planes/store/mod.rs")
		.map(|(_, text)| text)
		.expect("planes/store/mod.rs 必须存在");

	assert!(
		plane.contains("STORE_QUEUE_CAPACITY"),
		"命令队列必须有明确容量常量（§4.4.5：背压必须显式）"
	);
	assert!(
		plane.contains("mpsc::channel::<StoreCmd>(STORE_QUEUE_CAPACITY)"),
		"命令队列必须用有界 channel 创建（发现无界 channel 说明背压缺失）"
	);

	assert!(
		plane.contains("StoreError::Busy"),
		"必须恢复可重试的 STORE_BUSY（§4.9.8）"
	);
	assert!(
		plane.contains("try_call_blocking"),
		"必须提供快速失败投递入口 try_call_blocking"
	);
	assert!(
		plane.contains("blocking_send"),
		"可靠写路径必须保留 blocking_send（满队列阻塞等待，不丢命令）"
	);
	let try_send = code_lines(&plane)
		.filter(|line| line.contains("try_send"))
		.count();
	assert!(
		try_send <= 2,
		"try_send 只允许出现在 try_call_blocking/try_run_write 内（发现 {try_send} 处）"
	);
}

/// §4.11.2 #14 静态契约：`Mutex<Store>` 在生产代码里必须为 0（写连接只在执行体线程）。
#[test]
fn shared_store_mutex_is_gone() {
	let mut offenders: Vec<String> = Vec::new();
	for (rel, text) in sources() {
		for line in code_lines(&text) {
			if line.contains("Mutex<Store>") {
				offenders.push(format!("{rel}: {}", line.trim()));
			}
		}
	}
	assert!(
		offenders.is_empty(),
		"写连接不得再被共享锁持有；发现: {offenders:?}"
	);
}

/// §4.9.8 静态契约：写连接只由 Core 启动路径（`Core::try_init`）打开一次；store 执行体自己**不**重新 open。
#[test]
fn store_is_opened_only_by_core_init_not_by_the_executor() {
	let mut plane_opens = Vec::new();
	let mut core_init_opens = 0_usize;
	for (rel, text) in sources() {
		for line in code_lines(&text) {
			// 排除 `LogStore::open(`：按前置字符判断，避免子串误报。
			let Some(index) = line.find("Store::open(") else {
				continue;
			};
			let prefix = &line[..index];
			if prefix.ends_with("Log") {
				continue;
			}
			if rel.starts_with("planes/") {
				plane_opens.push(format!("{rel}: {}", line.trim()));
			}
			if rel == "api/mod.rs" && !line.contains("cfg(test)") {
				core_init_opens += 1;
			}
		}
	}
	assert!(
		plane_opens.is_empty(),
		"cb-store 执行体只接收已打开的 Store，不得自己再 open: {plane_opens:?}"
	);
	assert!(
		core_init_opens >= 1,
		"生产路径必须由 Core 启动路径打开写连接（api/mod.rs）"
	);
}

/// §4.9.8：队列满时的**快速失败**契约（STORE_BUSY，可重试、绝不丢弃）。
///
/// 实现：`StoreHandle::try_call_blocking`（`try_send` 满 → `StoreError::Busy`），
/// Core::probe_store_try_write 暴露测试入口。断言与设计一致：满队列必须快速
/// 失败并返回可重试的 STORE_BUSY，绝不排队等待、绝不静默丢弃。
#[test]
fn queue_full_returns_store_busy_instead_of_blocking_or_dropping() {
	use std::sync::Barrier;

	let dir = tempfile::tempdir().expect("tempdir");
	let core = Arc::new(core_in(dir.path()));

	// 先让 cb-store 写线程被一条长写占住，保证随后 256 条命令能填满队列（容量 256）。
	let holder = {
		let core = Arc::clone(&core);
		std::thread::spawn(move || {
			core.probe_store_write(|_store| {
				std::thread::sleep(Duration::from_millis(1_500));
				Ok(())
			})
		})
	};
	std::thread::sleep(Duration::from_millis(50));

	let barrier = Arc::new(Barrier::new(257));
	let mut handles = Vec::new();
	for _ in 0..256 {
		let core = Arc::clone(&core);
		let barrier = Arc::clone(&barrier);
		handles.push(std::thread::spawn(move || {
			let _ = barrier.wait();
			core.probe_store_try_write(|_store| Ok(()))
		}));
	}
	let _ = barrier.wait();
	// 写线程仍被 holder 占住：256 条全部入队后，下一次 try 投递必然满。
	std::thread::sleep(Duration::from_millis(300));
	let overflow = core.probe_store_try_write(|_store| Ok(()));
	match overflow {
		Ok(()) => panic!("满队列必须快速失败并返回 STORE_BUSY，而不是排队等待"),
		Err(error) => assert!(
			format!("{error:#}").contains("STORE_BUSY"),
			"失败必须是可重试的 STORE_BUSY（真实错误: {error:#}）"
		),
	}
	for handle in handles {
		let result = handle.join().expect("writer thread must not panic");
		// 256 条已入队的立即写：正常 Ok；极端调度下若碰到 Busy 也是可重试语义，
		// 但主断言（overflow 必须 Busy）保持不变。
		let _ = result;
	}
	let _ = holder.join();
}
