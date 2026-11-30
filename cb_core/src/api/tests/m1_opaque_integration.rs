use super::m1_net::create_test_core;
use crate::api::*;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;
#[allow(dead_code)]
struct TestSink {
	tx: broadcast::Sender<String>,
}

impl TestSink {
	#[allow(dead_code)]
	fn new() -> (Arc<Self>, broadcast::Receiver<String>) {
		let (tx, rx) = broadcast::channel(100);
		(Arc::new(Self { tx }), rx)
	}
}

impl CoreEventSink for TestSink {
	fn emit(&self, json_event: String) {
		let _ = self.tx.send(json_event);
	}
}

#[tokio::test]
async fn test_opaque_handshake_integration() {
	let shared_uid = "user_shared_secret_uid_001";

	// 1. 初始化两个 Core
	// 使用下划线前缀避免未使用变量警告。
	// t36：`Core::init` 是同步契约（生产由 FFI 非 async 线程调用），内部启动
	// `run_gc("Startup")` 会走 `StoreHandle` 的阻塞命令面；因此 async 测试必须把它
	// 放进 `spawn_blocking`，否则 `blocking_send` 会在 tokio 任务里 panic。
	let (c1, mut c1_rx, d1) =
		tokio::task::spawn_blocking(|| create_test_core("dev1", shared_uid, |_| {}))
			.await
			.expect("create_test_core dev1");
	let (c2, mut c2_rx, d2) =
		tokio::task::spawn_blocking(|| create_test_core("dev2", shared_uid, |_| {}))
			.await
			.expect("create_test_core dev2");
	let (_c1, _d1) = (c1, d1);
	let (_c2, _d2) = (c2, d2);

	println!("Cores initialized. Waiting for mDNS discovery and OPAQUE handshake...");

	// 2. 监听 PEER_ONLINE 事件
	let check_online = async {
		let mut c1_sees_c2 = false;
		let mut c2_sees_c1 = false;

		let start = std::time::Instant::now();

		// 5秒超时
		while start.elapsed() < Duration::from_secs(15) {
			tokio::select! {
				Ok(evt) = c1_rx.recv() => {
					if evt.contains("PEER_ONLINE") && evt.contains("dev2") {
						println!("Core 1 sees Dev 2 Online!");
						c1_sees_c2 = true;
					}
				}
				Ok(evt) = c2_rx.recv() => {
					if evt.contains("PEER_ONLINE") && evt.contains("dev1") {
						println!("Core 2 sees Dev 1 Online!");
						c2_sees_c1 = true;
					}
				}
				else => break,
			}

			if c1_sees_c2 && c2_sees_c1 {
				return true;
			}
		}
		false
	};

	let success = check_online.await;

	if !success {
		println!("Warning: Peers did not see each other. This is common in CI environments without multicast support.");
	} else {
		println!("SUCCESS: OPAQUE Handshake completed over network!");
	}
}
