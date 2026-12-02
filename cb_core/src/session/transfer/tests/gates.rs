//! 入站限额、硬上限、writer 背压、终止守护与 `content_cache` 标记的单元测试（socket-free）。

use super::super::*;

use crate::model::{FileMeta, ItemContent, ItemMeta};
use crate::policy::SizeLimits;

/// 接收方可写字节的上限 = min(声明值, 硬上限)：多出 1 字节就必须整条传输失败。
#[test]
fn receiver_rejects_chunk_beyond_declared_size() {
	let declared = 100 * 1024u64;
	let hard = 10 * 1024 * 1024u64;

	// 刚好等于声明值是允许的
	assert_eq!(chunk_overrun(0, 64 * 1024, declared, hard), None);
	assert_eq!(chunk_overrun(64 * 1024, 36 * 1024, declared, hard), None);

	// 越界 1 字节即失败
	assert_eq!(
		chunk_overrun(64 * 1024, 36 * 1024 + 1, declared, hard),
		Some("TRANSFER_OVERRUN")
	);
	// 已经收满后继续发也要失败
	assert_eq!(
		chunk_overrun(declared, 1, declared, hard),
		Some("TRANSFER_OVERRUN")
	);
}

/// 即使对端在 Begin 里声明了超大 total_bytes（或配置在运行期变化），
/// 逐块累计也绝不能越过 size_limits 的硬上限。
#[test]
fn receiver_rejects_chunk_beyond_hard_cap() {
	let declared = 1024 * 1024u64;
	let hard = 200 * 1024u64;
	assert_eq!(
		chunk_overrun(0, 300 * 1024, declared, hard),
		Some("ITEM_TOO_LARGE")
	);
}

/// 第 9 个并发接收必须被拒绝（每个 receiver 会占 channel/task/fd）。
#[test]
fn concurrent_receiver_cap_rejects_ninth() {
	assert_eq!(MAX_CONCURRENT_RECEIVERS, 8);
	for i in 0..MAX_CONCURRENT_RECEIVERS {
		assert!(
			receiver_slot_available(i),
			"已存在 {i} 个 receiver 时应允许新传输"
		);
	}
	assert!(
		!receiver_slot_available(MAX_CONCURRENT_RECEIVERS),
		"第 9 个并发传输必须被拒绝"
	);
	assert!(!receiver_slot_available(MAX_CONCURRENT_RECEIVERS + 1));
}

/// 空闲超时：无数据超过 30s 才回收（边界上不误杀）。
#[test]
fn idle_receiver_expires_only_after_timeout() {
	let now = 1_000_000i64;
	assert!(!receiver_idle_expired(now, now));
	assert!(!receiver_idle_expired(now, now - RECEIVER_IDLE_TIMEOUT_MS));
	assert!(receiver_idle_expired(
		now,
		now - RECEIVER_IDLE_TIMEOUT_MS - 1
	));
}

/// 数据块发送超时按分块大小缩放，而不是固定 500ms。
///
/// 旧版 64 KiB 分块 + 500ms ⇒ 128 KiB/s 吞吐下限；分块放大到 256 KiB 后必须给 2s
/// 才能保住同一下限，否则移动网络 / 弱 Wi-Fi / 小窗口 WAN 会被误判为拥塞而中止。
#[test]
fn chunk_send_timeout_scales_with_chunk_size_and_stays_below_heartbeat() {
	// 64 KiB：与旧版一致，500ms（"≥500ms" 的保底语义）。
	assert!(chunk_send_timeout(64 * 1024) >= Duration::from_millis(500));
	assert_eq!(chunk_send_timeout(64 * 1024), Duration::from_millis(500));
	// 空分块 / 不足一个步进也保底 500ms。
	assert_eq!(chunk_send_timeout(0), Duration::from_millis(500));
	assert_eq!(chunk_send_timeout(1), Duration::from_millis(500));

	// 128 KiB → 1s；256 KiB（UPLOAD_CHUNK_BYTES）→ 2s，即 128 KiB/s，与旧版相同。
	assert_eq!(chunk_send_timeout(128 * 1024), Duration::from_millis(1000));
	assert_eq!(
		chunk_send_timeout(UPLOAD_CHUNK_BYTES),
		Duration::from_secs(2)
	);

	// 超大分块（含协议允许的 10 MiB 单帧、以及极端 usize 值）封顶。
	assert_eq!(chunk_send_timeout(10 * 1024 * 1024), CHUNK_SEND_TIMEOUT_CAP);
	assert_eq!(chunk_send_timeout(usize::MAX), CHUNK_SEND_TIMEOUT_CAP);

	// 封顶必须严格低于心跳超时（当前 6s），且至少留 1s 余量：
	// chunk 发送卡住时不能把心跳拖到超时，否则会误判整条会话死亡。
	assert!(CHUNK_SEND_TIMEOUT_CAP < HEARTBEAT_TIMEOUT);
	assert!(CHUNK_SEND_TIMEOUT_CAP + Duration::from_secs(1) <= HEARTBEAT_TIMEOUT);
}

/// 硬上限取自 policy.rs 的 size_limits，按 item 类型选择。
#[test]
fn hard_cap_uses_size_limits_by_kind() {
	let limits = SizeLimits::default();
	assert_eq!(
		hard_cap_bytes(&ItemKind::Text, &limits),
		limits.hard_text_bytes as u64
	);
	assert_eq!(
		hard_cap_bytes(&ItemKind::Image, &limits),
		limits.hard_image_bytes as u64
	);
	assert_eq!(
		hard_cap_bytes(&ItemKind::FileList, &limits),
		limits.hard_file_total_bytes as u64
	);

	// 负值配置按 0 处理（拒绝一切），绝不因为配置错误而放行
	let negative = SizeLimits {
		hard_text_bytes: -1,
		..SizeLimits::default()
	};
	assert_eq!(hard_cap_bytes(&ItemKind::Text, &negative), 0);
}

#[test]
fn mime_classification_matches_item_kind() {
	assert_eq!(kind_from_mime("text/plain"), ItemKind::Text);
	assert_eq!(kind_from_mime("image/png"), ItemKind::Image);
	// 未知 MIME 按文件处理（file 上限最大，但不能因此绕过 text/image 的检查）
	assert_eq!(
		kind_from_mime("application/octet-stream"),
		ItemKind::FileList
	);
}

/// 模拟 `run_actor` 在 `open_bi` / `start_handshake` 处以 `?` 提前失败：
/// 守护必须把状态写成 Terminated，否则该会话句柄永远不会被回收。
async fn simulate_start_failure(state_ref: Arc<Mutex<SessionState>>) -> anyhow::Result<()> {
	let _guard = TerminatedGuard::new(state_ref);
	// 模拟真实路径上的第一个 await 点（conn.open_bi() / start_handshake()）
	tokio::task::yield_now().await;
	Err(anyhow::anyhow!("simulated open_bi/start_handshake failure"))
}

#[tokio::test]
async fn terminated_guard_sets_terminated_on_early_return() {
	let state_ref = Arc::new(Mutex::new(SessionState::TransportReady));
	let result = simulate_start_failure(state_ref.clone()).await;
	assert!(result.is_err());
	assert_eq!(*state_ref.lock().unwrap(), SessionState::Terminated);
}

#[tokio::test]
async fn terminated_guard_sets_terminated_on_normal_exit() {
	let state_ref = Arc::new(Mutex::new(SessionState::Handshaking(
		HandshakeStep::WaitingForHello,
	)));
	{
		let _guard = TerminatedGuard::new(state_ref.clone());
	}
	assert_eq!(*state_ref.lock().unwrap(), SessionState::Terminated);
}

/// 任务 panic 同样必须落 Terminated（Drop 在 unwind 时执行）。
#[tokio::test]
async fn terminated_guard_sets_terminated_on_panic() {
	let state_ref = Arc::new(Mutex::new(SessionState::Handshaking(
		HandshakeStep::SendingHello,
	)));
	let guard_state = state_ref.clone();
	// t48：`session/` 内禁止裸 `tokio::spawn`（arch i5 门禁）；测试里的临时
	// tracker 只用于统一 spawn 入口，任务不登记进任何生产 owner。
	let join = crate::runtime::CoreTasks::new().spawn(async move {
		let _guard = TerminatedGuard::new(guard_state);
		panic!("simulated actor panic");
	});
	assert!(join.await.is_err(), "任务应当以 panic 结束");
	assert_eq!(*state_ref.lock().unwrap(), SessionState::Terminated);
}

/// net 的防御网：actor 任务结束后 `SessionHandle::is_closed()` 必须为 true
/// （两条 lane 的接收端都关闭），即使状态没来得及写成 Terminated 也能被回收。
#[test]
fn closed_lanes_identify_dead_session() {
	let (ctrl_tx, ctrl_rx) = mpsc::channel(1);
	let (meta_tx, meta_rx) = mpsc::channel(1);
	let mut handle = SessionHandle::for_test("dev-1");
	handle.state = Arc::new(Mutex::new(SessionState::TransportReady));
	handle.ctrl_tx = ctrl_tx;
	handle.meta_tx = meta_tx;

	assert!(!handle.is_finished());
	assert!(!handle.is_closed());

	// 单条 lane 关闭还不算死（另一条仍可服务）。
	drop(ctrl_rx);
	assert!(!handle.is_closed(), "只有一条 lane 关闭时不应判定会话已死");

	// 模拟 actor 任务结束（两个 receiver 都被 drop）。
	drop(meta_rx);
	assert!(handle.is_closed());
}

/// FileList 传输时必须按 item 自身的 content.sha256 标记缓存；
/// 用单文件的传输 hash 去 UPDATE 会命中 0 行（历史 bug）。
#[test]
fn content_end_marks_item_sha_not_transfer_sha() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();

	let item_sha = "a".repeat(64);
	let file_sha = "b".repeat(64);
	let meta = ItemMeta {
		ty: "ItemMeta".to_string(),
		item_id: "item-filelist".to_string(),
		kind: ItemKind::FileList,
		created_ts_ms: now_ms(),
		source_device_id: "peer-1".to_string(),
		source_device_name: None,
		size_bytes: 16,
		preview: crate::model::ItemPreview::default(),
		content: ItemContent {
			mime: "application/x-clipbridge-files".to_string(),
			sha256: item_sha.clone(),
			total_bytes: 16,
		},
		files: vec![FileMeta {
			file_id: "file-1".to_string(),
			rel_name: "a.bin".to_string(),
			size_bytes: 16,
			sha256: Some(file_sha.clone()),
			local_path: None,
		}],
		expires_ts_ms: None,
	};
	store
		.insert_remote_item("test_uid", &meta, now_ms())
		.unwrap();
	assert_eq!(store.cache_row_count_for_sha(&item_sha).unwrap(), 1);

	// ContentEnd 侧传入的是「本次传输片段 hash」（FileList 里 = file_sha）
	let (marked_sha, marked_rows) =
		mark_item_content_cached(&mut store, &meta.item_id, &file_sha, now_ms(), true).unwrap();

	assert_eq!(marked_sha, item_sha);
	assert_eq!(marked_rows, 1, "必须命中 item content sha 对应的行");
	assert!(store.get_cache_present(&item_sha).unwrap());
	assert_eq!(
		store.cache_row_count_for_sha(&file_sha).unwrap(),
		0,
		"文件 hash 不应被当作缓存键写入"
	);
}

/// 无 item 行时回退到传输 hash，且 0 行不会让调用方报错（只记警告）。
#[test]
fn mark_item_content_cached_falls_back_and_reports_zero_rows() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	let missing_sha = "c".repeat(64);
	let (marked_sha, rows) =
		mark_item_content_cached(&mut store, "item-missing", &missing_sha, now_ms(), true).unwrap();
	assert_eq!(marked_sha, missing_sha);
	assert_eq!(rows, 0);
}

/// 接收完成路径的 durable 写入：大文件 pending 时必须与 present=1 一起写 0，
/// 后台同步（或 sweep）成功后由 `mark_cache_durable` 翻回 1。
#[test]
fn receiver_completion_can_mark_durability_pending() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	let sha = "9".repeat(64);
	store
		.conn
		.execute(
			r"INSERT INTO content_cache
                   (sha256_hex, total_bytes, present, last_access_ts_ms, created_ts_ms)
                   VALUES (?1, 10, 0, 1, 1)",
			rusqlite::params![sha],
		)
		.unwrap();

	// 大文件路径：present=1 + durable=0 同一条 UPDATE。
	let (marked, rows) =
		mark_item_content_cached(&mut store, "no-item", &sha, 2, false).expect("mark pending");
	assert_eq!(marked, sha);
	assert_eq!(rows, 1);
	assert!(store.get_cache_present(&sha).unwrap());
	assert!(!store.get_cache_durable(&sha).unwrap());
	assert_eq!(
		store.select_durability_pending(10).unwrap(),
		vec![sha.clone()]
	);

	// 后台 sync_data 成功后的写回。
	assert_eq!(store.mark_cache_durable(&sha).unwrap(), 1);
	assert!(store.get_cache_durable(&sha).unwrap());
	assert_eq!(
		store.select_durability_pending(10).unwrap(),
		Vec::<String>::new()
	);
}

/// writer channel 满（慢磁盘 / 慢 writer）时，actor 的数据帧分支必须立刻返回，
/// 且同一轮 select 里的控制帧（Ping/ItemMeta）仍能被处理。
///
/// 旧实现是 `tx.send(chunk).await`：writer 一慢，actor 主循环就停在这里，
/// 心跳、命令和其他传输全部被队头阻塞。现在 `try_push` 是同步的：
/// channel 满 → 转入 per-transfer pending，并返回 `Paused`。
#[tokio::test]
async fn full_writer_channel_does_not_stall_actor() {
	const CHUNK: usize = 64 * 1024;

	// channel 只有 1 个槽位，字节预算充足：第二个块撞的是"槽位满"。
	let (tx, mut rx) = mpsc::channel::<ReceiverTaskMsg>(1);
	let budget = Arc::new(Semaphore::new(MAX_INFLIGHT_BYTES_PER_RECEIVER));
	let mut inbox = ReceiverInbox::new(tx, budget, 4096);

	assert_eq!(
		inbox.try_push(bytes::Bytes::from(vec![0u8; CHUNK])),
		PushOutcome::Queued
	);
	// 槽位已满：块转入 pending，paused=true；try_push 本身是同步的，不会等 writer。
	assert_eq!(
		inbox.try_push(bytes::Bytes::from(vec![0u8; CHUNK])),
		PushOutcome::Paused
	);
	assert!(inbox.paused);

	// 模拟 actor 循环的一轮：数据帧下发（同步）+ 控制帧处理。
	// 50ms 超时证明下发路径没有阻塞在 writer 上。
	let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<&'static str>(1);
	ctrl_tx.send("Ping").await.unwrap();
	let start = std::time::Instant::now();
	let (outcome, ping) = tokio::time::timeout(Duration::from_millis(50), async {
		let outcome = inbox.try_push(bytes::Bytes::from(vec![0u8; CHUNK]));
		let ping = ctrl_rx.recv().await.expect("control message");
		(outcome, ping)
	})
	.await
	.expect("actor loop must not stall on a full writer channel");
	assert_eq!(outcome, PushOutcome::Paused);
	assert_eq!(ping, "Ping");
	assert!(
		start.elapsed() < Duration::from_millis(50),
		"数据帧下发不能等待 writer"
	);

	// writer 排空一个块后：pending 只能按 channel 容量逐块补发（仍是同步调用，不阻塞）。
	drop(rx.recv().await.expect("writer chunk")); // 排空 chunk1
	assert_eq!(inbox.flush_pending(), PushOutcome::Paused);
	drop(rx.recv().await.expect("writer chunk")); // 排空 chunk2
	assert_eq!(inbox.flush_pending(), PushOutcome::Queued);
	assert!(!inbox.paused);
	// 再排空 channel 后，新块直接入队。
	drop(rx.recv().await.expect("writer chunk")); // 排空 chunk3
	assert_eq!(
		inbox.try_push(bytes::Bytes::from(vec![0u8; CHUNK])),
		PushOutcome::Queued
	);
}

/// 出站并发闸门：`senders` 已满时，新的 ContentGet 走非致命 ContentDenied 拒绝，
/// 且拒绝路径不会把条目插进 `senders`（第 9 个上传不 spawn、不占 fd）。
#[tokio::test]
async fn outbound_cap_refuses_content_get_without_growing_senders() {
	assert_eq!(MAX_CONCURRENT_SENDERS, MAX_CONCURRENT_RECEIVERS);

	let mut senders: HashMap<String, SenderState> = HashMap::new();
	for i in 0..MAX_CONCURRENT_SENDERS {
		// 结束的占位任务只用于提供同类型的 AbortHandle。
		let task = crate::runtime::CoreTasks::new().spawn(async {});
		senders.insert(
			format!("transfer-{i}"),
			SenderState {
				handle: task.abort_handle(),
				bytes_sent: 0,
				started_ts_ms: 0,
			},
		);
	}
	assert!(!sender_slot_available(senders.len()));

	let before = senders.len();
	let denial = sender_admission(&senders, "transfer-new").expect("满员时必须拒绝");
	match denial {
		CtrlMsg::ContentDenied { req_id, code, .. } => {
			assert_eq!(req_id, "transfer-new");
			assert_eq!(code, "TOO_MANY_TRANSFERS");
		}
		other => panic!("必须使用非致命的 ContentDenied，实际: {other:?}"),
	}
	// 拒绝路径不插入条目（senders 不会增长）。
	assert_eq!(senders.len(), before);

	// 空出一个名额后必须恢复接纳。
	senders.remove("transfer-0");
	assert!(sender_admission(&senders, "transfer-new").is_none());
}

// -----------------------------------------------------------------------
// T2：transfer_id 跨方向碰撞（登记失败必须拒绝本次传输）
// T3：重复 ContentGet 去重（不 spawn、不覆盖）
// -----------------------------------------------------------------------

/// 构造一条最小的 `Receiving` 状态（只用于登记门禁测试，不启动任何真实任务）。
fn receiving_fixture(transfer_id: &str) -> ReceiverState {
	let (tx, _rx) = mpsc::channel(1);
	// 已结束的占位任务只用于提供同类型的 AbortHandle。
	let writer = crate::runtime::CoreTasks::new().spawn(async {});
	let range = TransferRange {
		offset: 0,
		length: 16,
	};
	ReceiverState::Receiving {
		transfer_id: transfer_id.to_string(),
		item_id: format!("item-{transfer_id}"),
		file_id: None,
		expected_sha256: "a".repeat(64),
		mime: "text/plain".to_string(),
		tx,
		budget: Arc::new(Semaphore::new(MAX_INFLIGHT_BYTES_PER_RECEIVER)),
		stats: PayloadStats::new(now_ms()),
		handle: writer.abort_handle(),
		ranges: ReceiverRanges::from_plan(&[range], 16),
		range_handles: HashMap::new(),
		next_range_epoch: 0,
		end_received: false,
		end_wait_started_ms: 0,
		total_bytes: 16,
		hard_cap_bytes: 1024,
		started_ts_ms: now_ms(),
	}
}

/// T2：入站登记失败（同 id 已被另一方向占用）时**绝不 insert receiver**，
/// 对方方向的槽位保持原样。
///
/// 历史缺陷：`let _ = transfer_register(..)` 忽略失败仍然 `insert`；之后收口
/// `finish_transfer` 只按 id 查找，会把对方方向（正在读/写）的 tmp、permit 与
/// `content_cache.present` 一起收掉 —— 接收侧就是删掉对端正在写的 tmp。
#[tokio::test]
async fn inbound_registration_conflict_must_not_insert_receiver() {
	// 占位：模拟"另一方向"（出站发送）已经登记了同一个 id。
	let mut registry = TransferRegistry::new();
	assert!(registry.register("shared-id", None, Vec::new(), None));

	let mut receivers: HashMap<String, ReceiverState> = HashMap::new();
	let rejected = match register_inbound_transfer(
		&mut registry,
		&mut receivers,
		"shared-id",
		vec![PathBuf::from("/tmp/shared-id.part")],
		receiving_fixture("shared-id"),
	) {
		Ok(()) => panic!("同 id 已登记时必须拒绝本次入站传输"),
		Err(receiver) => *receiver,
	};

	assert!(
		receivers.is_empty(),
		"登记失败仍然 insert 会把对方方向的 tmp/permit 交给 finish_transfer 收口"
	);
	// 对方方向的槽位没有被覆盖，也没有被收口。
	assert!(registry.contains("shared-id"));
	assert_eq!(registry.state("shared-id"), Some(TransferState::Planned));

	// 被退回的 receiver 仍带着 abort 句柄，调用方据此释放 writer。
	match rejected {
		ReceiverState::Receiving {
			transfer_id,
			handle,
			..
		} => {
			assert_eq!(transfer_id, "shared-id");
			handle.abort();
		}
		_ => panic!("必须把 Receiving 原样退回"),
	}

	// 对照：没有冲突时"登记 + 插入"必须同时生效（门禁不能把正常路径也挡掉）。
	let mut registry = TransferRegistry::new();
	let mut receivers = HashMap::new();
	assert!(register_inbound_transfer(
		&mut registry,
		&mut receivers,
		"fresh-id",
		Vec::new(),
		receiving_fixture("fresh-id"),
	)
	.is_ok());
	assert!(receivers.contains_key("fresh-id"));
	assert!(registry.contains("fresh-id"));
}

/// T3：重复的 `ContentGet`（同一 transfer_id）必须在准入阶段被忽略 ——
/// 不 spawn、不覆盖已登记的 `SenderState`（旧任务否则再也无法取消）。
#[tokio::test]
async fn duplicate_content_get_is_ignored_without_overwriting_the_sender() {
	let task = crate::runtime::CoreTasks::new().spawn(async {});
	let mut senders: HashMap<String, SenderState> = HashMap::new();
	senders.insert(
		"dup-id".to_string(),
		SenderState {
			handle: task.abort_handle(),
			bytes_sent: 4096,
			started_ts_ms: 1,
		},
	);

	// 本端自己的出站传输：注册表里当然有同 id —— 必须先判 Duplicate 而不是冲突，
	// 否则每个重复请求都会被回一条无意义的 ContentDenied。
	match content_get_admission(&senders, true, "dup-id") {
		ContentGetAdmission::Duplicate => {}
		other => panic!("重复 ContentGet 必须被忽略，实际: {other:?}"),
	}
	assert_eq!(senders.len(), 1);
	assert_eq!(
		senders.get("dup-id").map(|state| state.bytes_sent),
		Some(4096),
		"重复请求不得覆盖已登记的上传统计/abort 句柄"
	);
}

/// T2：同 id 已被另一方向占用（注册表有、`senders` 没有）→ 非致命拒绝，绝不 insert。
#[tokio::test]
async fn content_get_for_a_cross_direction_id_is_denied_non_fatally() {
	let senders: HashMap<String, SenderState> = HashMap::new();
	match content_get_admission(&senders, true, "collision-id") {
		ContentGetAdmission::Deny(denial) => match *denial {
			CtrlMsg::ContentDenied { req_id, code, .. } => {
				assert_eq!(req_id, "collision-id");
				assert_eq!(code, "TRANSFER_ID_CONFLICT");
			}
			other => panic!("必须使用非致命的 ContentDenied，实际: {other:?}"),
		},
		other => panic!("跨方向 id 冲突必须用非致命的 ContentDenied 拒绝，实际: {other:?}"),
	}

	// `senders` 满员时仍先判 id 冲突：拒绝路径既不 insert，也不把冲突当"并发已满"。
	let mut full: HashMap<String, SenderState> = HashMap::new();
	for index in 0..MAX_CONCURRENT_SENDERS {
		let task = crate::runtime::CoreTasks::new().spawn(async {});
		full.insert(
			format!("active-{index}"),
			SenderState {
				handle: task.abort_handle(),
				bytes_sent: 0,
				started_ts_ms: 0,
			},
		);
	}
	assert!(matches!(
		content_get_admission(&full, true, "collision-id"),
		ContentGetAdmission::Deny(_)
	));
	assert!(matches!(
		content_get_admission(&full, false, "fresh-id"),
		ContentGetAdmission::Deny(_)
	));
	// 重复请求本端自己的出站 id：Duplicate 优先，不消耗名额也不拒绝对端。
	assert!(matches!(
		content_get_admission(&full, true, "active-0"),
		ContentGetAdmission::Duplicate
	));
}
