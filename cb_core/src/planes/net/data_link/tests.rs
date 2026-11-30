// cb_core/src/planes/net/data_link/tests.rs
//
// SIZE-session 阶段 1（纯移动，零行为变更）：从 `planes/net/data_link.rs` 原样搬来的
// `tests` 模块体；模块路径与用例名完全不变（`planes::net::data_link::tests::*`）。

use super::*;

fn peer_ip() -> IpAddr {
	IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
}

/// 一个 K=3 的发送方通告：数据端口 5001/5002 + 控制哨兵。
fn endpoints() -> Vec<u16> {
	vec![5001, 5002, CONTROL_CONNECTION_SENTINEL]
}

#[test]
fn small_transfers_bypass_the_pool() {
	let endpoints = endpoints();
	assert!(!should_use_data_link(
		DATA_LINK_MIN_TRANSFER_BYTES - 1,
		&endpoints,
		1
	));
	assert!(should_use_data_link(
		DATA_LINK_MIN_TRANSFER_BYTES,
		&endpoints,
		1
	));
	assert!(should_use_data_link(256 * 1024 * 1024, &endpoints, 3));
}

#[test]
fn no_advertised_endpoints_or_no_local_endpoints_means_single_connection() {
	let bytes = 256 * 1024 * 1024;
	// 旧对端 / K=1：没有通告 endpoint。
	assert!(!should_use_data_link(bytes, &[], 3));
	// 本端只有控制端点（CB_QUIC_DATA_ENDPOINTS=1）。
	assert!(!should_use_data_link(bytes, &[5001], 0));
	// 两端都启用才用池。
	assert!(should_use_data_link(bytes, &[5001], 1));
}

#[test]
fn rotate_ports_is_deterministic_and_cycles() {
	assert_eq!(rotate_ports(&[5001, 5002, 5003], 0), vec![5001, 5002, 5003]);
	assert_eq!(rotate_ports(&[5001, 5002, 5003], 1), vec![5002, 5003, 5001]);
	assert_eq!(rotate_ports(&[5001, 5002, 5003], 2), vec![5003, 5001, 5002]);
	assert_eq!(rotate_ports(&[5001, 5002, 5003], 3), vec![5001, 5002, 5003]);
	assert_eq!(rotate_ports(&[5001, 5002, 5003], 4), vec![5002, 5003, 5001]);
	assert_eq!(rotate_ports(&[], 7), Vec::<u16>::new());
	assert_eq!(rotate_ports(&[6001], 9), vec![6001]);
}

/// 通告列表 = 数据端口 + 控制哨兵，再按接受顺序轮转。
#[test]
fn advertised_endpoint_list_appends_control_sentinel_and_rotates() {
	assert_eq!(
		advertised_endpoint_list(&[5001, 5002, 5003], 0),
		vec![5001, 5002, 5003, CONTROL_CONNECTION_SENTINEL]
	);
	// 4 个 peer 依次接受：第 0 条连接分别落到 4 个不同 endpoint。
	assert_eq!(
		advertised_endpoint_list(&[5001, 5002, 5003], 1),
		vec![5002, 5003, CONTROL_CONNECTION_SENTINEL, 5001]
	);
	assert_eq!(
		advertised_endpoint_list(&[5001, 5002, 5003], 2),
		vec![5003, CONTROL_CONNECTION_SENTINEL, 5001, 5002]
	);
	assert_eq!(
		advertised_endpoint_list(&[5001, 5002, 5003], 3),
		vec![CONTROL_CONNECTION_SENTINEL, 5001, 5002, 5003]
	);
	// K=1（没有数据端口）不产生任何通告：单连接行为不变。
	assert_eq!(advertised_endpoint_list(&[], 5), Vec::<u16>::new());
}

#[test]
fn slot_count_caps_at_local_endpoint_total() {
	// 本端 K=4（3 个数据端点 + 控制）最多 4 条连接。
	assert_eq!(slot_count(3, 4), 4);
	// 本端 K=2（1 个数据端点 + 控制）即使对端通告 4 个也只维护 2 条。
	assert_eq!(slot_count(1, 4), 2);
	// 本端 K=1 只有控制端点（`should_use_data_link` 会直接拒绝）。
	assert_eq!(slot_count(0, 4), 1);
	assert_eq!(slot_count(3, 0), 0);
}

#[test]
fn local_endpoint_for_slot_is_deterministic_and_in_range() {
	assert_eq!(local_endpoint_for_slot(0, 3), 0);
	assert_eq!(local_endpoint_for_slot(1, 3), 1);
	assert_eq!(local_endpoint_for_slot(3, 3), 0);
	assert_eq!(local_endpoint_for_slot(5, 3), 2);
	assert_eq!(local_endpoint_for_slot(0, 0), 0);
}

#[test]
fn select_slot_prefers_least_loaded_then_rotates() {
	// 最不忙优先。
	assert_eq!(
		select_slot(
			&[Some(3), Some(1), Some(2)],
			0,
			MAX_ACTIVE_TRANSFERS_PER_LINK
		),
		Some(1)
	);
	// 相同负载 -> 从 cursor 开始的循环距离最小者。
	assert_eq!(
		select_slot(
			&[Some(1), Some(1), Some(1)],
			1,
			MAX_ACTIVE_TRANSFERS_PER_LINK
		),
		Some(1)
	);
	assert_eq!(
		select_slot(
			&[Some(1), Some(1), Some(1)],
			2,
			MAX_ACTIVE_TRANSFERS_PER_LINK
		),
		Some(2)
	);
	// 未建立（None）按 0 在途处理，优先于已建立但忙碌的连接。
	assert_eq!(
		select_slot(&[Some(2), None], 0, MAX_ACTIVE_TRANSFERS_PER_LINK),
		Some(1)
	);
}

#[test]
fn select_slot_skips_links_at_the_per_connection_cap() {
	// 每连接在途上限 8：满载槽位被跳过。未建立的槽位（None）按 0 在途处理，
	// 所以在"槽位 0 满载 + 槽位 2 未建立"时选未建立的 2（懒建立新连接），
	// 而不是压在已有 2 个在途的槽位 1 上。
	assert_eq!(
		select_slot(&[Some(8), Some(2), None], 0, MAX_ACTIVE_TRANSFERS_PER_LINK),
		Some(2)
	);
	// 已建立的槽位之间：跳过满载、选负载更低的。
	assert_eq!(
		select_slot(
			&[Some(8), Some(2), Some(3)],
			0,
			MAX_ACTIVE_TRANSFERS_PER_LINK
		),
		Some(1)
	);
	// 全部满载 -> 不分配（回退控制连接）。
	assert_eq!(
		select_slot(&[Some(8), Some(8)], 0, MAX_ACTIVE_TRANSFERS_PER_LINK),
		None
	);
	assert_eq!(select_slot(&[], 0, MAX_ACTIVE_TRANSFERS_PER_LINK), None);
}

/// 轮转后的第 0 个槽位在 4 个并发 peer 上分别是：数据 0 / 数据 1 / 数据 2 /
/// 控制连接 —— 这正是发送方 4 个 endpoint 被均匀使用的依据。
#[test]
fn rotated_first_slots_spread_across_all_endpoints() {
	let data_ports = [5001u16, 5002, 5003];
	let first_slots: Vec<u16> = (0..4)
		.map(|rotation| advertised_endpoint_list(&data_ports, rotation)[0])
		.collect();
	assert_eq!(
		first_slots,
		vec![5001, 5002, 5003, CONTROL_CONNECTION_SENTINEL]
	);
}

#[test]
fn pool_lazily_creates_then_reuses_and_spreads() {
	let pool = DataPool::default();
	let endpoints = endpoints(); // [5001, 5002, 0]
	let control = SessionHandle::for_test("peer-a");
	let slots = slot_count(3, endpoints.len());

	// 第 0 槽是数据端口：预留创建。
	let ReserveOutcome::Create { slot: first } =
		pool.reserve("peer-a", peer_ip(), &endpoints, slots, Some(&control))
	else {
		panic!("first reserve must create a data link");
	};
	assert_eq!(first, 0);
	// 第 1 槽也是数据端口：第二个并发传输换槽位（不会并发建同一条）。
	let ReserveOutcome::Create { slot: second } =
		pool.reserve("peer-a", peer_ip(), &endpoints, slots, Some(&control))
	else {
		panic!("second reserve must create the other link");
	};
	assert_eq!(second, 1);
	// 第 2 槽是控制连接：第三个并发传输直接走控制连接。
	assert!(matches!(
		pool.reserve("peer-a", peer_ip(), &endpoints, slots, Some(&control)),
		ReserveOutcome::Control { slot: 2 }
	));

	// 数据连接建立完成后按负载复用。
	let handle0 = SessionHandle::for_test("peer-a");
	let handle1 = SessionHandle::for_test("peer-a");
	assert!(pool.mark_created("peer-a", 0, handle0));
	assert!(pool.mark_created("peer-a", 1, handle1));
	let ReserveOutcome::Existing { slot, handle } =
		pool.reserve("peer-a", peer_ip(), &endpoints, slots, Some(&control))
	else {
		panic!("existing data link should be reused");
	};
	assert!(slot < 2);
	assert_eq!(handle.device_id(), "peer-a");
}

/// 一次传输结束后，下一条传输必须复用**已建立的空闲连接**，而不是再拨一条
/// 新连接（否则每次大传输都要付一次 QUIC + OPAQUE 握手）。
#[test]
fn pool_reuses_an_idle_established_link_instead_of_dialing_again() {
	let pool = DataPool::default();
	let control = SessionHandle::for_test("peer-e");
	let endpoints = vec![5001u16, 5002, CONTROL_CONNECTION_SENTINEL];
	let slots = slot_count(3, endpoints.len());
	let ReserveOutcome::Create { slot } =
		pool.reserve("peer-e", peer_ip(), &endpoints, slots, Some(&control))
	else {
		panic!("first reserve must create");
	};
	assert!(pool.mark_created("peer-e", slot, SessionHandle::for_test("peer-e")));
	// 句柄的 load 为 0（空闲）。再次分配应命中同一槽位。
	match pool.reserve("peer-e", peer_ip(), &endpoints, slots, Some(&control)) {
		ReserveOutcome::Existing { slot: reused, .. } => assert_eq!(reused, slot),
		other => panic!("expected reuse of slot {slot}, got {other:?}"),
	}
}

/// 并发传输在"还没有任何连接"时按 cursor 依次铺开到不同槽位（含控制槽位的
/// 轮转），这是 C1 把多个传输分散到多个 endpoint 的核心行为。
#[test]
fn pool_spreads_concurrent_transfers_across_available_slots() {
	let pool = DataPool::default();
	let control = SessionHandle::for_test("peer-f");
	let endpoints = vec![5001u16, 5002, 5003, CONTROL_CONNECTION_SENTINEL];
	let slots = slot_count(3, endpoints.len());
	let mut created = Vec::new();
	for _ in 0..3 {
		let ReserveOutcome::Create { slot } =
			pool.reserve("peer-f", peer_ip(), &endpoints, slots, Some(&control))
		else {
			panic!("concurrent reserves must create data links");
		};
		created.push(slot);
	}
	assert_eq!(created, vec![0, 1, 2]);
	// 三个数据槽位都在建立中：第 4 个并发传输走控制连接（第 4 个 endpoint）。
	assert!(matches!(
		pool.reserve("peer-f", peer_ip(), &endpoints, slots, Some(&control)),
		ReserveOutcome::Control { slot: 3 }
	));
}

#[test]
fn pool_resets_when_advertised_endpoints_change() {
	let pool = DataPool::default();
	let control = SessionHandle::for_test("peer-b");
	let endpoints = vec![5001u16, CONTROL_CONNECTION_SENTINEL];
	let ReserveOutcome::Create { slot } =
		pool.reserve("peer-b", peer_ip(), &endpoints, 2, Some(&control))
	else {
		panic!("reserve must create");
	};
	assert!(pool.mark_created("peer-b", slot, SessionHandle::for_test("peer-b")));
	assert_eq!(pool.sessions().len(), 1);

	// 控制连接重连后发送方轮转了列表：池必须重建，旧数据连接被关闭。
	let new_endpoints = vec![CONTROL_CONNECTION_SENTINEL, 5001u16];
	assert!(matches!(
		pool.reserve("peer-b", peer_ip(), &new_endpoints, 2, Some(&control)),
		ReserveOutcome::Control { slot: 0 }
	));
	assert!(pool.sessions().is_empty());
}

#[test]
fn pool_drop_peer_returns_only_data_handles() {
	let pool = DataPool::default();
	let control = SessionHandle::for_test("peer-c");
	let endpoints = vec![5001u16, CONTROL_CONNECTION_SENTINEL];
	let ReserveOutcome::Create { slot } =
		pool.reserve("peer-c", peer_ip(), &endpoints, 2, Some(&control))
	else {
		panic!("reserve must create");
	};
	assert!(pool.mark_created("peer-c", slot, SessionHandle::for_test("peer-c")));
	let handles = pool.drop_peer("peer-c");
	assert_eq!(handles.len(), 1, "控制连接不属于池的所有权");
	assert!(pool.sessions().is_empty());
	assert!(pool.drop_peer("peer-c").is_empty());
}

/// 池重建时绝不能关闭控制连接：控制槽位不持有句柄，`reset` 只 drain 数据句柄。
#[test]
fn pool_reset_never_shuts_down_control_connection() {
	let (control_tx, mut control_rx) = tokio::sync::mpsc::channel(4);
	let control = SessionHandle {
		ctrl_tx: control_tx,
		..SessionHandle::for_test("peer-d")
	};
	let pool = DataPool::default();
	let old = vec![5001u16, CONTROL_CONNECTION_SENTINEL];
	let _ = pool.reserve("peer-d", peer_ip(), &old, 2, Some(&control));
	let new = vec![5002u16, CONTROL_CONNECTION_SENTINEL];
	let _ = pool.reserve("peer-d", peer_ip(), &new, 2, Some(&control));
	// 控制句柄的队列里不应出现 Shutdown。
	assert!(
		control_rx.try_recv().is_err(),
		"pool reset must not send Shutdown to the control session"
	);
}
