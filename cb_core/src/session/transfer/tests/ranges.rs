//! B2 区间计划、流级自适应控制器、接收端区间账本与数据流路由的单元测试（socket-free）。

use super::super::*;

// -----------------------------------------------------------------------
// B2 区间计划 / 流数控制器 / 接收端区间账本（socket-free）
// -----------------------------------------------------------------------

const MB: u64 = 1024 * 1024;

fn controller_input(
	current_n: u8,
	gain: Option<f64>,
	loss_rate: f64,
	srtt_ratio: f64,
	remaining_bytes: u64,
	ceiling_reached: bool,
) -> StreamAdaptInput {
	StreamAdaptInput {
		current_n,
		gain,
		loss_rate,
		srtt_ratio,
		remaining_bytes,
		ceiling_reached,
	}
}

/// 计划必须无空洞、无重叠、并集恰好等于请求区间，且各段长度差 ≤ 1。
#[allow(clippy::assert_is_empty)]
fn assert_ranges_cover(plan: &[TransferRange], offset: u64, length: u64) {
	if length == 0 {
		assert!(plan.is_empty(), "空文件不应有数据流区间: {plan:?}");
		return;
	}
	assert!(!plan.is_empty());
	assert_eq!(plan[0].offset, offset);
	let mut cursor = offset;
	for range in plan {
		assert_eq!(range.offset, cursor, "区间不连续: {plan:?}");
		assert!(range.length > 0, "区间长度必须 > 0: {plan:?}");
		cursor = cursor.saturating_add(range.length);
	}
	assert_eq!(
		cursor,
		offset.saturating_add(length),
		"区间并集必须等于请求区间"
	);
}

#[test]
fn range_plan_invariants_cover_requested_range_disjointly() {
	for (offset, length, count) in [
		(0u64, 64 * MB, 6usize),
		(0, 256 * MB, 6),
		(1024, 1000, 3),
		(u64::from(u32::MAX), 1024 * 1024 + 7, 4),
	] {
		let plan = plan_ranges(offset, length, count);
		assert!(
			plan.len() <= MAX_PAYLOAD_STREAMS_PER_TRANSFER,
			"区间数不能超过上限: {}",
			plan.len()
		);
		assert!(
			plan.len() <= count.max(1),
			"count={count} 时不应生成更多区间"
		);
		assert_ranges_cover(&plan, offset, length);
		let smallest = plan.iter().map(|range| range.length).min().unwrap();
		let largest = plan.iter().map(|range| range.length).max().unwrap();
		assert!(
			largest - smallest <= 1,
			"区间长度必须均匀（差 ≤ 1）: {plan:?}"
		);
	}

	// count 超过上限、超过字节数、或为 0 时都要安全折叠。
	let clamped_by_cap = plan_ranges(0, 600, 100);
	assert_eq!(clamped_by_cap.len(), MAX_PAYLOAD_STREAMS_PER_TRANSFER);
	assert_ranges_cover(&clamped_by_cap, 0, 600);
	let folded = plan_ranges(0, 3, 6);
	assert_eq!(folded.len(), 3);
	assert_ranges_cover(&folded, 0, 3);
	assert_eq!(plan_ranges(0, 0, 6), Vec::<TransferRange>::new());
	assert_eq!(plan_ranges(0, 10, 0).len(), 1);
}

/// 小传输（≤ 16 MiB）必须保持单流；超过阈值后 LAN 只切 2 段、WAN 切 6 段。
#[test]
fn tiny_transfers_stay_single_stream_and_do_not_probe() {
	for length in [1u64, 8 * MB, PROBE_MIN_REMAINING_BYTES] {
		for srtt in [Duration::from_millis(1), Duration::from_millis(100)] {
			let plan = initial_range_plan(0, length, srtt);
			assert_eq!(plan.len(), 1, "length={length} 必须单流");
			assert_ranges_cover(&plan, 0, length);
		}
	}

	// LAN：2 段 = 主区间 + 小探针区间（尾部），保证回退代价有限。
	let lan = initial_range_plan(0, PROBE_MIN_REMAINING_BYTES + 1, Duration::from_millis(1));
	assert_eq!(lan.len(), 2);
	assert_ranges_cover(&lan, 0, PROBE_MIN_REMAINING_BYTES + 1);
	assert!(lan[0].length > 0 && lan[1].length > 0);
	let big_lan = initial_range_plan(0, 256 * MB, Duration::from_millis(1));
	assert_eq!(big_lan.len(), 2);
	assert!(
		big_lan[1].length <= LAN_PROBE_SLICE_MAX_BYTES,
		"LAN 探针区间必须有上限: {big_lan:?}"
	);
	assert_ranges_cover(&big_lan, 0, 256 * MB);

	// WAN：切满 6 段。
	let wan = initial_range_plan(0, PROBE_MIN_REMAINING_BYTES + 1, Duration::from_millis(100));
	assert_eq!(wan.len(), MAX_PAYLOAD_STREAMS_PER_TRANSFER);
	assert_ranges_cover(&wan, 0, PROBE_MIN_REMAINING_BYTES + 1);

	// 断点续传：计划从非 0 起点连续覆盖到文件末尾。
	let resumed = initial_range_plan(1024, 64 * MB, Duration::from_millis(100));
	assert_eq!(resumed[0].offset, 1024);
	assert_ranges_cover(&resumed, 1024, 64 * MB - 1024);
}

#[test]
fn range_plan_validation_rejects_gaps_overlaps_and_oversize() {
	let total = 1000u64;
	assert!(validate_range_plan(
		&[
			TransferRange {
				offset: 0,
				length: 400,
			},
			TransferRange {
				offset: 400,
				length: 600,
			},
		],
		total
	)
	.is_ok());

	let gap = validate_range_plan(
		&[
			TransferRange {
				offset: 0,
				length: 400,
			},
			TransferRange {
				offset: 500,
				length: 500,
			},
		],
		total,
	)
	.unwrap_err();
	assert_eq!(gap.0, "TRANSFER_RANGE_GAP");

	let overlap = validate_range_plan(
		&[
			TransferRange {
				offset: 0,
				length: 600,
			},
			TransferRange {
				offset: 500,
				length: 500,
			},
		],
		total,
	)
	.unwrap_err();
	assert_eq!(overlap.0, "TRANSFER_RANGE_OVERLAP");

	let short = validate_range_plan(
		&[TransferRange {
			offset: 0,
			length: 500,
		}],
		total,
	)
	.unwrap_err();
	assert_eq!(short.0, "TRANSFER_RANGE_GAP");

	let long = validate_range_plan(
		&[TransferRange {
			offset: 0,
			length: 1200,
		}],
		total,
	)
	.unwrap_err();
	assert_eq!(long.0, "TRANSFER_RANGE_OVERRUN");

	let too_many: Vec<TransferRange> = (0..=MAX_PAYLOAD_STREAMS_PER_TRANSFER as u64)
		.map(|index| TransferRange {
			offset: index,
			length: 1,
		})
		.collect();
	assert_eq!(
		validate_range_plan(&too_many, 7).unwrap_err().0,
		"TRANSFER_RANGE_TOO_MANY"
	);

	assert!(validate_range_plan(&[], 0).is_ok());
	assert_eq!(
		validate_range_plan(&[], total).unwrap_err().0,
		"TRANSFER_RANGE_EMPTY"
	);
}

/// 乱序完成：任何区间未 FIN 都不能 finalize；全部 FIN 后仍需 ContentEnd。
#[test]
fn receiver_ranges_complete_out_of_order_and_need_content_end() {
	let plan = vec![
		TransferRange {
			offset: 0,
			length: 100,
		},
		TransferRange {
			offset: 100,
			length: 200,
		},
		TransferRange {
			offset: 300,
			length: 300,
		},
	];
	let mut ranges = ReceiverRanges::from_plan(&plan, 600);
	assert_eq!(ranges.slots.len(), 3);
	assert!(!ranges.all_finished());

	for index in [2usize, 0] {
		ranges.set_state(index, RangeSlotState::Finished);
		assert!(!ranges.all_finished(), "index={index} 之后仍应有区间未完成");
		assert_eq!(
			content_end_route(ranges.all_finished(), false),
			ContentEndRoute::WaitForPayload
		);
	}

	ranges.set_state(1, RangeSlotState::Finished);
	assert!(ranges.all_finished());
	assert_eq!(
		content_end_route(ranges.all_finished(), false),
		ContentEndRoute::FinalizeNow
	);
	// 重复 ContentEnd 不得再次 commit。
	assert_eq!(content_end_route(true, true), ContentEndRoute::Ignore);
	assert_eq!(content_end_route(false, true), ContentEndRoute::Ignore);

	// 空计划（空文件）视为完成。
	assert!(ReceiverRanges::from_plan(&[], 0).all_finished());
}

/// 接收端区间路由：重复/重试/长度不符/重叠/未声明都必须可区分。
#[test]
fn receiver_range_routing_detects_duplicate_overlap_and_unexpected() {
	let plan = vec![
		TransferRange {
			offset: 0,
			length: 100,
		},
		TransferRange {
			offset: 100,
			length: 100,
		},
	];
	let mut ranges = ReceiverRanges::from_plan(&plan, 200);
	assert_eq!(route_range_header(&ranges, 100, 100), RangeRoute::Attach(1));

	// 已完成的区间再收到一条流：Duplicate(index)，由调用方按槽位状态决定丢弃
	// （T4：不再把"还在跑的旧流"与"已完成的区间"混为一谈）。
	ranges.set_state(1, RangeSlotState::Finished);
	assert_eq!(
		route_range_header(&ranges, 100, 100),
		RangeRoute::Duplicate(1)
	);

	// 失败区间允许重试（同 offset/length）。
	ranges.set_state(0, RangeSlotState::Failed);
	assert_eq!(route_range_header(&ranges, 0, 100), RangeRoute::Retry(0));

	// 同 offset 不同 length：长度不符。
	assert_eq!(
		route_range_header(&ranges, 0, 99),
		RangeRoute::LengthMismatch
	);
	// 与计划区间部分重叠。
	assert_eq!(route_range_header(&ranges, 50, 100), RangeRoute::Overlap);
	// 完全在计划之外。
	assert_eq!(route_range_header(&ranges, 200, 10), RangeRoute::Unexpected);
}

/// T4：同一区间连续两条流 —— 第一条还在跑时第二条**必须接管**（发送端的合法
/// 重试不能被静默丢弃），已完成区间则丢弃重复流；其它错位仍然整传输失败。
#[test]
fn same_range_second_stream_supersedes_the_in_flight_one() {
	let plan = vec![
		TransferRange {
			offset: 0,
			length: 100,
		},
		TransferRange {
			offset: 100,
			length: 100,
		},
	];
	let mut ranges = ReceiverRanges::from_plan(&plan, 200);

	// 第一条流：计划内未接入 → 正常接入。
	assert_eq!(
		range_stream_action(&ranges, 100, 100),
		Ok(RangeStreamAction::Attach(1))
	);
	// 旧流仍在跑（Attached）时，同区间第二条流到达 → 新流接管（作废旧流）。
	ranges.set_state(1, RangeSlotState::Attached);
	assert_eq!(
		range_stream_action(&ranges, 100, 100),
		Ok(RangeStreamAction::Supersede(1)),
		"同区间的第二条流不能被当成 Duplicate 静默丢弃（合法重试必须继续）"
	);
	// 旧流失败后（Failed）的重试仍然直接接入。
	ranges.set_state(1, RangeSlotState::Failed);
	assert_eq!(
		range_stream_action(&ranges, 100, 100),
		Ok(RangeStreamAction::Attach(1))
	);
	// 区间已完成：丢弃重复流（重写已校验完成的区间会把账本拉回未完成）。
	ranges.set_state(1, RangeSlotState::Finished);
	assert_eq!(
		range_stream_action(&ranges, 100, 100),
		Ok(RangeStreamAction::FinishedDuplicate(1))
	);

	// 接管语义只针对"精确同区间"：重叠/长度不符/未声明仍然是整传输失败。
	ranges.set_state(1, RangeSlotState::Awaiting);
	assert_eq!(
		range_stream_action(&ranges, 150, 100).unwrap_err().0,
		"TRANSFER_RANGE_OVERLAP"
	);
	assert_eq!(
		range_stream_action(&ranges, 100, 99).unwrap_err().0,
		"TRANSFER_RANGE_LENGTH_MISMATCH"
	);
	assert_eq!(
		range_stream_action(&ranges, 200, 10).unwrap_err().0,
		"TRANSFER_RANGE_UNEXPECTED"
	);
}

/// 控制器：稳定期探针 +1；有收益继续 +1；无收益回退并置 ceiling。
#[test]
fn controller_probes_up_on_gain_and_reverts_with_ceiling() {
	let probe = StreamAdapt::decide(controller_input(1, None, 0.0, 1.0, 64 * MB, false));
	assert_eq!(probe.next_n, 2);
	assert_eq!(probe.reason, StreamAdaptReason::ProbeStarted);
	assert!(!probe.ceiling_reached);

	let accepted = StreamAdapt::decide(controller_input(2, Some(0.20), 0.0, 1.0, 64 * MB, false));
	assert_eq!(accepted.next_n, 3);
	assert_eq!(accepted.reason, StreamAdaptReason::ProbeAccepted);
	assert!(!accepted.ceiling_reached);

	let rejected = StreamAdapt::decide(controller_input(3, Some(0.05), 0.0, 1.0, 64 * MB, false));
	assert_eq!(rejected.next_n, 2, "收益 ≤ 8% 必须回退一条");
	assert_eq!(rejected.reason, StreamAdaptReason::ProbeRejected);
	assert!(rejected.ceiling_reached, "探针失败后本传输不再上探");

	// ceiling 粘性：后续稳定窗口保持 N，不再探针。
	let held = StreamAdapt::decide(controller_input(2, None, 0.0, 1.0, 64 * MB, true));
	assert_eq!(held.next_n, 2);
	assert_eq!(held.reason, StreamAdaptReason::Ceiling);
	assert!(held.ceiling_reached);
}

/// 控制器：丢包 > 1% 或 srtt > 2.5× 基线时退避（不低于 1）。
#[test]
fn controller_backs_off_on_loss_and_srtt() {
	// 非探针窗口的偶发丢包：只退避，不置 ceiling（冷却后仍可再探）。
	let loss = StreamAdapt::decide(controller_input(4, None, 0.02, 1.0, 64 * MB, false));
	assert_eq!(loss.next_n, 3);
	assert_eq!(loss.reason, StreamAdaptReason::CongestionReduce);
	assert!(
		!loss.ceiling_reached,
		"非探针窗口的退避不是 ceiling，可在冷却后再次探针"
	);

	// 探针窗口出现丢包：说明加流本身导致劣化，回退并标记 ceiling（滞回）。
	let probe_loss =
		StreamAdapt::decide(controller_input(2, Some(0.10), 0.02, 1.0, 64 * MB, false));
	assert_eq!(probe_loss.next_n, 1);
	assert_eq!(probe_loss.reason, StreamAdaptReason::CongestionReduce);
	assert!(probe_loss.ceiling_reached);

	let srtt = StreamAdapt::decide(controller_input(4, None, 0.0, 3.0, 64 * MB, false));
	assert_eq!(srtt.next_n, 3);
	assert_eq!(srtt.reason, StreamAdaptReason::CongestionReduce);

	let floor = StreamAdapt::decide(controller_input(1, None, 0.5, 5.0, 64 * MB, false));
	assert_eq!(floor.next_n, 1, "退避不能低于 1 条流");
}

/// 小传输（剩余 ≤ 16 MiB）强制 N=1；上限 6 也不越界。
#[test]
fn controller_small_transfer_stays_single_and_respects_cap() {
	let small = StreamAdapt::decide(controller_input(
		4,
		Some(0.5),
		0.0,
		1.0,
		PROBE_MIN_REMAINING_BYTES,
		false,
	));
	assert_eq!(small.next_n, 1);
	assert_eq!(small.reason, StreamAdaptReason::SmallTransfer);

	let at_cap = StreamAdapt::decide(controller_input(6, None, 0.0, 1.0, 64 * MB, false));
	assert_eq!(at_cap.next_n, 6);
	// 已到上限且探针有收益：保持 6，不能误判为"收益不足"而回退。
	let cap_gain = StreamAdapt::decide(controller_input(6, Some(0.5), 0.0, 1.0, 64 * MB, false));
	assert_eq!(cap_gain.next_n, 6);
	assert!(!cap_gain.ceiling_reached);
}

/// 评估周期 T = clamp(4×srtt, 300ms, 2s)。
#[test]
fn probe_interval_clamps_to_adr_bounds() {
	assert_eq!(
		stream_probe_interval(Duration::from_millis(1)),
		Duration::from_millis(300)
	);
	assert_eq!(
		stream_probe_interval(Duration::from_millis(100)),
		Duration::from_millis(400)
	);
	assert_eq!(
		stream_probe_interval(Duration::from_secs(10)),
		Duration::from_secs(2)
	);
}

// -----------------------------------------------------------------------
// 数据流路由（B2：按 req_id / 区间两级判定）
// -----------------------------------------------------------------------

/// 未知 req_id：先暂存等待 ContentBegin（有宽限上限），绝不直接接入。
#[test]
fn payload_route_unknown_waits_for_registration() {
	assert_eq!(
		route_payload_stream(false, false, false),
		PayloadRoute::AwaitRegistration
	);
}

/// 已有 Receiving receiver：交给区间路由判定（不是直接接入）。
#[test]
fn payload_route_accepts_registered_transfer() {
	assert_eq!(
		route_payload_stream(true, false, false),
		PayloadRoute::ReceiverReady
	);
}

/// 同一 req_id 进入最终化/已完成后必须拒绝。
#[test]
fn payload_route_rejects_duplicate_and_finalizing() {
	assert_eq!(
		route_payload_stream(true, true, false),
		PayloadRoute::Duplicate
	);
	assert_eq!(
		route_payload_stream(false, true, false),
		PayloadRoute::Duplicate
	);
}

/// 已取消的 req_id：即使状态看起来可接入也必须拒绝（取消与数据流可能交叉）。
#[test]
fn payload_route_rejects_cancelled_transfer() {
	assert_eq!(
		route_payload_stream(true, false, true),
		PayloadRoute::Cancelled
	);
	assert_eq!(
		route_payload_stream(false, false, true),
		PayloadRoute::Cancelled
	);
}

/// 头部与 ContentBegin 的 item/file/整文件 sha 必须逐字段一致。
#[test]
fn payload_header_validation_matches_content_begin() {
	let sha = "a".repeat(64);
	let header = TransferHeader {
		req_id: "t-1".into(),
		item_id: "item-1".into(),
		file_id: Some("file-1".into()),
		offset: 0,
		length: 1024,
		sha256: sha.clone(),
		mime: "application/octet-stream".into(),
	};
	assert!(SessionActor::validate_payload_header(&header, "item-1", Some("file-1"), &sha).is_ok());
	assert!(
		SessionActor::validate_payload_header(&header, "item-2", Some("file-1"), &sha).is_err()
	);
	assert!(SessionActor::validate_payload_header(&header, "item-1", None, &sha).is_err());
	assert!(SessionActor::validate_payload_header(
		&header,
		"item-1",
		Some("file-1"),
		&"b".repeat(64)
	)
	.is_err());
}
