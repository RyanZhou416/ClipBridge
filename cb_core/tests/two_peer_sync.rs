//! H4（洞④）：**two-peer 同步**的第一条确定性证据 —— 「A 复制 → B 出现」。
//!
//! # 这个文件补的是哪个盲区
//!
//! 本仓此前没有任何**进程内、无 socket、确定性**的同步证据：
//! - 能证明「A 复制 → B 出现」的用例只有 `src/api/tests/m1_net.rs`、`m2_meta.rs`、
//!   `m3_content.rs` 与 `src/session/tests.rs`，它们全被 `#[ignore]` 掉（要真 QUIC +
//!   mDNS + 防火墙规则），因此**常规 CI 一条都没跑**；
//! - `testsupport::fake_transport`（`FakeTransport` / `LinkHandle` / `FaultProfile`）
//!   在 `cb_core/tests/` 里的引用次数**此前为 0** —— 夹具写好了，没人用；本文件是
//!   第一个把两端接起来的用例。
//!
//! 本文件把两者接起来：`TestCore`（真实 `Core` + 事件收集器）当两端，
//! `FakeTransport` 当链路，控制面字节走**生产编解码器**（`CBFrameCodec` +
//! `CtrlMsg::ItemMeta`），从而在不 bind 任何 socket 的前提下跑通整条数据通路。
//!
//! # 覆盖的设计不变量
//!
//! | 不变量 | 本文件怎么证 |
//! |---|---|
//! | **§4.5.4 `list_history` 可见性** | B 的 `list_history` 里出现同 `item_id`、同 `content.sha256`、同 `size_bytes` 的条目 |
//! | **I8 / §4.5.6 事件** | B 收到**类型化** `ITEM_META_ADDED{origin=Remote}`，`seq` 由 sink 分配（>0），`name()` 逐字等于 `ITEM_META_ADDED`；断线时双方收到类型化 `PEER_OFFLINE` |
//! | **§4.5.6 约束 3（因果可辨）** | 本地摄入是 `origin=local`，对端落地是 `origin=remote` —— 同一条 `item_id` 的两个方向靠 `origin` 区分，不靠事件顺序猜 |
//! | **幂等（M2-1 重放健壮性）** | 同一条 `CtrlMsg::ItemMeta` 重放时 `insert_remote_item` 返回 `is_new=false`，历史不多一行、事件不多一条 |
//! | **§4.4.4 断线/半帧** | `FaultProfile::with_disconnect_after(1)` / `with_half_frame` 注入故障：断线期间字节根本投不出去，重连后重传恢复；半帧必须重组后才可解码 |
//!
//! # 确定性
//!
//! 全文件**没有** `sleep` 赌时序：
//! - 事件一律用 `TestCore::assert_event(within, 谓词)`（有界等待 + 事件条件），
//!   超时失败信息会列出已收到的全部事件；
//! - 「不应该发生」的断言不用时间窗口，改用**事件泵 FIFO 顺序当屏障**：先等后继事件的
//!   结算事件到达，再 drain 断言没有多余的 `ITEM_META_ADDED`（见 `replay_...`）；
//! - 跨线程的只读可见性用有界轮询 `wait_for_history`（谓词 + 截止时间），不 sleep。
//!
//! # 接缝（诚实说明）
//!
//! 生产接收侧把一条 `CtrlMsg::ItemMeta` 变成「B 的历史一行 + 一条事件」的代码在
//! `session::control::handle_control_msg`，而 `session::*` 是**私有 mod**，其入口
//! `SessionActor` 需要一条已完成 OPAQUE 握手的真实 QUIC 连接。所以本文件用公开面
//! **逐字重放**那三步（见 [`apply_remote_meta`] 的注释）：
//! `Store::insert_remote_item`（生产同一函数，含 F1 剥离 / F12 限额 / 幂等去重）→
//! `is_new` 才发事件 → `Core::emit_event`（§4.5.6 的唯一类型化 producer 入口）。
//!
//! 也就是说：**链路以下全是真的**（真实 Core、真实 store、真实事件 sink、真实控制帧
//! 编解码），只有那 3 行分发是集成层重放的。它证明数据通路与幂等语义，不证明
//! `handle_control_msg` 的分支覆盖 —— 后者需要生产侧给一个 `#[cfg(test)]` 收口点，
//! 本任务「不改生产代码」，已作为断点上报。

use std::time::{Duration, Instant};

use bytes::BytesMut;
use tokio_util::codec::{Decoder, Encoder};

use cb_core::api::events::{CoreEvent, EventOrigin};
use cb_core::api::Core;
use cb_core::clipboard::ClipboardSnapshot;
use cb_core::model::ItemMeta;
use cb_core::proto::codec::{CBFrame, CBFrameCodec};
use cb_core::proto::CtrlMsg;
use cb_core::testsupport::core::TestCore;
use cb_core::testsupport::fake_transport::{Delivery, FakeTransport, FaultProfile, LinkHandle};
use cb_core::util::now_ms;

/// 两端必须同账号（`FakeTransport::connect_pair` 的建链前提，与生产 OPAQUE 一致）。
const ACCOUNT: &str = "acct-two-peer";
const PASSWORD: &str = "pw-two-peer";

/// 等待同步结果的上界。取大值只为在慢机上不假红：正常路径是亚毫秒级。
const SYNC_DEADLINE: Duration = Duration::from_secs(10);

fn peer(test_tag: &str, device_id: &str) -> TestCore {
	TestCore::new(
		"cb_core",
		test_tag,
		device_id,
		&format!("Peer {device_id}"),
		ACCOUNT,
		PASSWORD,
	)
}

fn text_snapshot(body: &str) -> ClipboardSnapshot {
	ClipboardSnapshot::Text {
		text_utf8: body.to_string(),
		ts_ms: now_ms(),
	}
}

// ---------------------------------------------------------------------------
// 链路：生产控制面帧编解码（`[u32 LE len][type=0x01][JSON(CtrlMsg)]`）
// ---------------------------------------------------------------------------

/// 把一条元数据编成**生产控制帧**（`CBFrameCodec` + `CtrlMsg::ItemMeta`）。
fn encode_meta_frame(meta: &ItemMeta) -> Vec<u8> {
	let mut codec = CBFrameCodec;
	let mut buffer = BytesMut::new();
	let msg_id = format!("meta-{}", meta.item_id);
	codec
		.encode(
			CBFrame::Control(Box::new(CtrlMsg::ItemMeta {
				msg_id: Some(msg_id),
				item: meta.clone(),
			})),
			&mut buffer,
		)
		.expect("控制帧编码失败");
	buffer.to_vec()
}

/// 反方向：把字节解回元数据。半帧返回 `None`（`CBFrameCodec` 要求积够 `4 + len` 字节）。
fn decode_meta_frame(bytes: &[u8]) -> Option<ItemMeta> {
	let mut codec = CBFrameCodec;
	let mut buffer = BytesMut::from(bytes);
	match codec.decode(&mut buffer).expect("控制帧解码失败") {
		None => None,
		Some(CBFrame::Control(message)) => match *message {
			CtrlMsg::ItemMeta { item, .. } => Some(item),
			other => panic!("控制帧必须是 ItemMeta，实际是 {other:?}"),
		},
	}
}

// ---------------------------------------------------------------------------
// 接收侧：生产「应用远端元数据」三步的公开面重放（见文件头的「接缝」）
// ---------------------------------------------------------------------------

/// 返回 `true` 表示这是新条目（= 生产里会发 `ITEM_META_ADDED{origin=remote}`）。
fn apply_remote_meta(peer: &TestCore, meta: &ItemMeta) -> bool {
	let account = ACCOUNT.to_string();
	let for_store = meta.clone();
	let now = now_ms();
	// 第 1 步：`session::control` 的 `handle_control_msg` 里同一个函数（含全部入站加固）。
	let is_new = peer
		.core
		.probe_store_write(move |store| store.insert_remote_item(&account, &for_store, now))
		.expect("insert_remote_item 失败");
	// 第 2/3 步：只有新条目才发结算事件，且经 §4.5.6 的唯一类型化 producer 入口。
	if is_new {
		peer.core.emit_event(CoreEvent::ItemMetaAdded {
			meta: meta.clone(),
			origin: EventOrigin::Remote,
			policy: None,
		});
	}
	is_new
}

// ---------------------------------------------------------------------------
// 断言夹具
// ---------------------------------------------------------------------------

fn wait_peer_online(peer: &TestCore, device_id: &str) {
	peer.assert_event(SYNC_DEADLINE, |event| {
		matches!(event, CoreEvent::PeerOnline { device_id: seen, .. } if seen.as_str() == device_id)
	});
}

fn wait_peer_offline(peer: &TestCore, device_id: &str) {
	peer.assert_event(SYNC_DEADLINE, |event| {
		matches!(event, CoreEvent::PeerOffline { device_id: seen, .. } if seen.as_str() == device_id)
	});
}

fn history_entry(core: &Core, item_id: &str) -> Option<ItemMeta> {
	core.list_history(100, None)
		.expect("list_history 失败")
		.into_iter()
		.find(|meta| meta.item_id == item_id)
}

/// 有界等待「历史里出现该 item」：谓词 + 截止时间，**不是** sleep 赌时序。
fn wait_for_history(core: &Core, item_id: &str) -> ItemMeta {
	let deadline = Instant::now() + SYNC_DEADLINE;
	loop {
		if let Some(meta) = history_entry(core, item_id) {
			return meta;
		}
		assert!(
			Instant::now() < deadline,
			"超时（{SYNC_DEADLINE:?}）：对端历史里始终没有 {item_id}"
		);
		std::thread::sleep(Duration::from_millis(5));
	}
}

/// 「A 复制一条文本 → 经链路 → B 落地」，返回 A 侧产生的元数据。
fn sync_once(from: &TestCore, to: &TestCore, link: &LinkHandle, body: &str) -> ItemMeta {
	let meta = from
		.core
		.ingest_local_copy_blocking(text_snapshot(body))
		.expect("本地摄入失败");

	let frame = encode_meta_frame(&meta);
	match link.send(&frame) {
		Delivery::Delivered { bytes, .. } => {
			assert_eq!(bytes, frame.len(), "完整帧必须整帧投递（不是半帧）");
		}
		other => panic!("完整帧必须整帧投递，实际是 {other:?}"),
	}

	let received = decode_meta_frame(&frame).expect("完整帧必须能解回 ItemMeta");
	assert_eq!(received.item_id, meta.item_id);
	assert_eq!(received.content.sha256, meta.content.sha256);
	assert!(
		apply_remote_meta(to, &received),
		"首次应用必须是新条目（item_id={}）",
		meta.item_id
	);
	meta
}

/// 断言对端收到的是**类型化** `ITEM_META_ADDED{origin=Remote}`，且 `seq` 由 sink 分配。
fn assert_remote_meta_event(peer: &TestCore, item_id: &str) {
	let event = peer.assert_event(SYNC_DEADLINE, |event| {
		matches!(
			event,
			CoreEvent::ItemMetaAdded { meta, origin: EventOrigin::Remote, .. }
				if meta.item_id == item_id
		)
	});
	assert!(
		event.seq > 0,
		"ITEM_META_ADDED 的 seq 必须由 sink 分配（I8）"
	);
	assert_eq!(
		event.name(),
		"ITEM_META_ADDED",
		"类型化事件的 type 投影必须与 §4.5.6 一致"
	);
}

// ---------------------------------------------------------------------------
// 用例
// ---------------------------------------------------------------------------

/// 正向：A 复制 → B 的 `list_history` 出现同一 item / 同一 sha + B 收到事件。
#[test]
fn a_local_copy_reaches_b_history_and_event() {
	let a = peer("two_peer_a_to_b", "dev-a");
	let b = peer("two_peer_a_to_b", "dev-b");
	let link = FakeTransport::new().connect_pair(&a, &b);
	assert_eq!(link.a_device_id(), "dev-a");
	assert_eq!(link.b_device_id(), "dev-b");
	wait_peer_online(&a, "dev-b");
	wait_peer_online(&b, "dev-a");

	let meta = sync_once(&a, &b, &link, "A 复制 → B 出现（正向）");

	// §4.5.4：B 的查询面必须能查到它，且 sha / 大小与 A 侧逐字一致。
	let on_b = wait_for_history(&b.core, &meta.item_id);
	assert_eq!(on_b.content.sha256, meta.content.sha256);
	assert_eq!(on_b.size_bytes, meta.size_bytes);
	assert_eq!(
		on_b.source_device_id, "dev-a",
		"来源设备必须保持 A（B 不认领别人的拷贝）"
	);
	// A 侧自己也有同一行（两端同 sha 才是「同步」而不是「各自复制」）。
	let on_a = wait_for_history(&a.core, &meta.item_id);
	assert_eq!(on_a.content.sha256, on_b.content.sha256);

	assert_remote_meta_event(&b, &meta.item_id);
}

/// 反向：B 复制 → A 出现。同步必须**对称**，不能只在一个方向上成立。
#[test]
fn b_local_copy_reaches_a_history_and_event() {
	let a = peer("two_peer_b_to_a", "dev-a");
	let b = peer("two_peer_b_to_a", "dev-b");
	let link = FakeTransport::new().connect_pair(&a, &b);
	wait_peer_online(&b, "dev-a");
	wait_peer_online(&a, "dev-b");

	let meta = sync_once(&b, &a, &link, "B 复制 → A 出现（反向）");

	let on_a = wait_for_history(&a.core, &meta.item_id);
	assert_eq!(on_a.content.sha256, meta.content.sha256);
	assert_eq!(on_a.source_device_id, "dev-b");
	assert_remote_meta_event(&a, &meta.item_id);
}

/// 重放/重复投递：历史不多一行、事件不多一条（A→B 通路上的幂等）。
#[test]
fn replay_does_not_duplicate_history_or_events() {
	let a = peer("two_peer_replay", "dev-a");
	let b = peer("two_peer_replay", "dev-b");
	let link = FakeTransport::new().connect_pair(&a, &b);
	wait_peer_online(&a, "dev-b");

	let first = sync_once(&a, &b, &link, "replay-1");
	assert_remote_meta_event(&b, &first.item_id);

	// 模拟网络重放：同一条 `CtrlMsg::ItemMeta` 原样再投一次。
	let replay = encode_meta_frame(&first);
	assert!(
		matches!(link.send(&replay), Delivery::Delivered { .. }),
		"重放帧必须正常投递（链路本身没坏）"
	);
	let replayed = decode_meta_frame(&replay).expect("重放帧必须能解码");
	assert!(
		!apply_remote_meta(&b, &replayed),
		"重放必须是幂等 no-op：`insert_remote_item` 应返回 is_new=false"
	);

	// 屏障：事件泵是**单线程 FIFO**，所以「第 2 条新 item 的结算事件已到达」等价于
	// 「重放若发过事件，它一定已经在缓冲区里了」——不需要 sleep 时间窗口。
	let second = sync_once(&a, &b, &link, "replay-2");
	assert_remote_meta_event(&b, &second.item_id);

	let unexpected: Vec<String> = b
		.drain_events()
		.into_iter()
		.filter(|collected| matches!(collected.event, CoreEvent::ItemMetaAdded { .. }))
		.map(|collected| collected.name())
		.collect();
	assert!(
		unexpected.is_empty(),
		"重放不得产生第二条 ITEM_META_ADDED（多出来的：{unexpected:?}）"
	);

	let history = b.core.list_history(100, None).expect("list_history 失败");
	assert_eq!(
		history
			.iter()
			.filter(|meta| meta.item_id == first.item_id)
			.count(),
		1,
		"同一 item_id 在历史里只能有一行"
	);
	assert_eq!(
		history
			.iter()
			.filter(|meta| meta.source_device_id == "dev-b")
			.count(),
		0,
		"B 自己摄入的条目不应混进来"
	);
}

/// 断线：字节根本投不出去 + 双方拿到类型化 `PEER_OFFLINE` + 重连后重传恢复。
#[test]
fn disconnect_blocks_delivery_and_reconnect_recovers() {
	let a = peer("two_peer_disconnect", "dev-a");
	let b = peer("two_peer_disconnect", "dev-b");
	// 第 1 帧投递完成后链路断开（模拟对端在第一帧后掉线）。
	let link =
		FakeTransport::with_faults(FaultProfile::with_disconnect_after(1)).connect_pair(&a, &b);
	wait_peer_online(&a, "dev-b");
	wait_peer_online(&b, "dev-a");

	let first = sync_once(&a, &b, &link, "断线前的一帧");
	assert!(
		wait_for_history(&b.core, &first.item_id).content.sha256 == first.content.sha256,
		"断线前那一帧必须完整落地"
	);
	assert!(
		!link.is_connected(),
		"第 1 帧投递后链路必须已断（FaultProfile::with_disconnect_after(1)）"
	);
	// §4.5.6：断线是**类型化** PEER_OFFLINE，不是靠日志/字符串。
	wait_peer_offline(&a, "dev-b");
	wait_peer_offline(&b, "dev-a");

	// 断线期间的新内容：`send` 直接返回 Disconnected —— 证明「字节没发出去」，
	// 而不是「发出去了但对端没处理」。因此对端历史里必然没有它。
	let stranded = a
		.core
		.ingest_local_copy_blocking(text_snapshot("断线期间产生的内容"))
		.expect("本地摄入失败");
	let frame = encode_meta_frame(&stranded);
	assert_eq!(
		link.send(&frame),
		Delivery::Disconnected,
		"断线后投递必须显式失败（返回 Disconnected）"
	);
	assert!(
		history_entry(&b.core, &stranded.item_id).is_none(),
		"断线期间的内容不得凭空出现在对端"
	);

	// 重连（生产由 supervisor 负责；夹具里是一条新链路）：旧内容不会自己补上，
	// 必须重传——这正是「断线可恢复」的语义。
	let link2 = FakeTransport::new().connect_pair(&a, &b);
	wait_peer_online(&b, "dev-a");
	assert_eq!(
		link2.send(&frame),
		Delivery::Delivered {
			frame: 1,
			bytes: frame.len()
		},
		"重连后同一帧必须能投递"
	);
	let received = decode_meta_frame(&frame).expect("重连后帧必须能解码");
	assert!(apply_remote_meta(&b, &received), "重连后重传必须落地");
	let on_b = wait_for_history(&b.core, &stranded.item_id);
	assert_eq!(on_b.content.sha256, stranded.content.sha256);
}

/// 半帧：只到前 N 字节时不得被当成完整消息；重组后逐字节还原才能投递。
#[test]
fn half_frame_is_reassembled_before_it_reaches_the_peer() {
	let a = peer("two_peer_half_frame", "dev-a");
	let b = peer("two_peer_half_frame", "dev-b");
	// 先造出真帧，再按它的实际长度切一半（保证确实是「半帧」而不是巧合的小帧）。
	let meta = a
		.core
		.ingest_local_copy_blocking(text_snapshot("半帧重组"))
		.expect("本地摄入失败");
	let frame = encode_meta_frame(&meta);
	let keep = frame.len() / 2;
	assert!(keep > 0 && keep < frame.len(), "半帧切点必须在帧内部");

	let link =
		FakeTransport::with_faults(FaultProfile::with_half_frame(0, keep)).connect_pair(&a, &b);
	wait_peer_online(&a, "dev-b");
	assert_eq!(
		link.send(&frame),
		Delivery::Half {
			frame: 1,
			delivered: keep,
			buffered: frame.len() - keep
		},
		"半帧必须只投递前 {keep} 字节"
	);

	// 半帧既不能 panic，也不能被当成一条完整 CtrlMsg。
	assert!(
		decode_meta_frame(&frame[..keep]).is_none(),
		"半帧不得被解码成完整 CtrlMsg"
	);
	assert!(
		history_entry(&b.core, &meta.item_id).is_none(),
		"半帧未重组前对端不得出现该 item"
	);

	// 接收方继续读走挂起的尾部 → 与前半帧拼接 → 必须**逐字节**还原。
	let mut reassembled = frame[..keep].to_vec();
	reassembled.extend_from_slice(&link.take_tail());
	assert_eq!(
		reassembled, frame,
		"前半帧 + pending_tail 必须逐字节还原原始帧"
	);

	let received = decode_meta_frame(&reassembled).expect("重组后才能解码");
	assert!(apply_remote_meta(&b, &received), "重组后必须落地");
	let on_b = wait_for_history(&b.core, &meta.item_id);
	assert_eq!(on_b.content.sha256, meta.content.sha256);
}
