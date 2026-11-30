// cb_core/src/session/transfer/send/job.rs
//
// t52 阶段 3（纯移动，零语义变更）：一个出站传输的分片发送任务（流级自适应控制器）。

use super::*;

/// 一个传输的分片发送任务（发送端）。
///
/// 控制器在此任务里以 `T = clamp(4×srtt, 300ms, 2s)` 评估窗口 goodput / 丢包 /
/// srtt，并用纯函数 [`StreamAdapt::decide`] 决定目标并发 N：
///
/// - 从 N=1 起步，每个窗口在"还有未发送区间"时尝试 N+1；
/// - 下个窗口若 goodput 增益 ≤ 8%：回退 N 并标记 `ceiling`（本传输不再上探）；
/// - 丢包 > 1% 或 srtt > 2.5× 基线：回退一条并冷却 2T；
/// - 剩余 ≤ 16 MiB：强制 N=1，不再探针；
/// - 区间流失败：先降 N、冷却 2T，再重试同一区间（最多 3 次）。
///
/// 计划区间是**固定**的（见 [`initial_range_plan`]）：N 只决定"同时消费几个
/// 尚未发送的区间"。因此 `target_n` 调小时，已经在飞的区间不会被中断（不会
/// 留下空洞）；它只是不再领取新区间，等活跃数自然降到目标后继续。
pub(crate) struct PayloadPlanJob {
	pub(crate) conn: Connection,
	pub(crate) path: PathBuf,
	pub(crate) req_id: String,
	pub(crate) item_id: String,
	pub(crate) file_id: Option<String>,
	pub(crate) sha256: String,
	pub(crate) mime: String,
	pub(crate) total_bytes: u64,
	pub(crate) ranges: Vec<TransferRange>,
	pub(crate) budget: Arc<Semaphore>,
	pub(crate) log_sink: crate::logs::LogSink,
}

#[allow(clippy::cast_precision_loss)]
pub(crate) async fn drive_payload_plan(
	job: PayloadPlanJob,
) -> std::result::Result<u64, (u64, String)> {
	let PayloadPlanJob {
		conn,
		path,
		req_id,
		item_id,
		file_id,
		sha256,
		mime,
		total_bytes,
		ranges,
		budget,
		log_sink,
	} = job;

	let bytes_sent = Arc::new(AtomicU64::new(0));
	let mut pending: VecDeque<usize> = (0..ranges.len()).collect();
	// 失败区间的重试不能"立刻用同一个 N 重开"：先进 deferred，等 2T 冷却结束
	// 后（由下面的 tick 唤醒）再放回 pending，以降低后的 N 重试。
	let mut deferred_retries: Vec<usize> = Vec::new();
	let mut retries = vec![0u8; ranges.len()];
	let mut join_set: tokio::task::JoinSet<(usize, std::result::Result<u64, RangeSendError>)> =
		tokio::task::JoinSet::new();
	let mut active = 0usize;

	let mut target_n: u8 = 1;
	let mut ceiling = false;
	let mut probing = false;
	let mut probe_baseline_goodput = 0.0f64;
	let mut cooldown_until = tokio::time::Instant::now();

	let initial_stats = conn.stats();
	let srtt_base = initial_stats.path.rtt.max(Duration::from_millis(2));
	let mut last_bytes = 0u64;
	let mut last_lost = initial_stats.path.lost_packets;
	let mut last_sent = initial_stats.path.sent_packets;
	let mut last_sample_at = tokio::time::Instant::now();
	let mut tick = tokio::time::interval_at(
		tokio::time::Instant::now() + stream_probe_interval(srtt_base),
		stream_probe_interval(srtt_base),
	);
	tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

	loop {
		// 冷却结束：把退避中的失败区间放回待发送队列（以降低后的 N 重试）。
		if !deferred_retries.is_empty() && tokio::time::Instant::now() >= cooldown_until {
			pending.extend(deferred_retries.drain(..));
		}

		// 领取新区间：只受目标并发 N 与剩余区间数限制。
		while active < target_n as usize {
			let Some(index) = pending.pop_front() else {
				break;
			};
			let range = ranges[index];
			let header = TransferHeader {
				req_id: req_id.clone(),
				item_id: item_id.clone(),
				file_id: file_id.clone(),
				offset: range.offset,
				length: range.length,
				sha256: sha256.clone(),
				mime: mime.clone(),
			};
			let conn = conn.clone();
			let path = path.clone();
			let counter = bytes_sent.clone();
			let budget = budget.clone();
			join_set.spawn(async move {
				let result = send_payload_range(&conn, &path, header, &counter, budget).await;
				(index, result)
			});
			active += 1;
		}

		if active == 0 && pending.is_empty() && deferred_retries.is_empty() {
			break;
		}

		tokio::select! {
			joined = join_set.join_next(), if active > 0 => {
				let Some(joined) = joined else { break };
				active = active.saturating_sub(1);
				let (index, result) = match joined {
					Ok(value) => value,
					Err(e) => {
						return Err((
							bytes_sent.load(Ordering::Relaxed),
							format!("payload range task panicked: {e}"),
						));
					}
				};
				match result {
					Ok(sent) => {
						let expected = ranges[index].length;
						if sent != expected {
							return Err((
								bytes_sent.load(Ordering::Relaxed),
								format!(
									"range {} sent {sent} bytes, expected {expected}",
									ranges[index].offset
								),
							));
						}
					}
					Err(error) => {
						let total = bytes_sent.load(Ordering::Relaxed);
						if error.retryable() && retries[index] < MAX_RANGE_STREAM_RETRIES {
							retries[index] += 1;
							// 关键：失败后**不能**立刻用同一个 N 重试；降一条流并冷却 2T。
							target_n = target_n.saturating_sub(1).max(1);
							probing = false;
							let cooldown = stream_probe_interval(conn.stats().path.rtt);
							cooldown_until = tokio::time::Instant::now() + cooldown.saturating_mul(2);
							log_sink.log_warn(
								"Session",
								&format!(
									"Range stream failed, backing off before retry: transfer_id={req_id}, offset={}, attempt={}/{}, new_n={target_n}, error={}",
									ranges[index].offset,
									retries[index],
									MAX_RANGE_STREAM_RETRIES,
									error.message()
								),
								Some(&format!(
									"区间数据流失败，先退避再重试: 传输ID={req_id}，偏移={}，第 {}/{} 次，新并发={target_n}，错误={}",
									ranges[index].offset,
									retries[index],
									MAX_RANGE_STREAM_RETRIES,
									error.message()
								)),
							);
							deferred_retries.push(index);
						} else {
							return Err((
								total,
								format!(
									"range {} failed after {} attempt(s) (last attempt sent {} bytes): {}",
									ranges[index].offset,
									retries[index] + 1,
									error.bytes(),
									error.message()
								),
							));
						}
					}
				}
			}
			_ = tick.tick() => {
				let now = tokio::time::Instant::now();
				let stats = conn.stats();
				let elapsed = now.duration_since(last_sample_at).as_secs_f64().max(1e-3);
				let bytes_now = bytes_sent.load(Ordering::Relaxed);
				let window_goodput =
					bytes_now.saturating_sub(last_bytes) as f64 / elapsed;
				let sent_delta = stats.path.sent_packets.saturating_sub(last_sent);
				let lost_delta = stats.path.lost_packets.saturating_sub(last_lost);
				let loss_rate = if sent_delta > 0 {
					lost_delta as f64 / sent_delta as f64
				} else {
					0.0
				};
				let srtt = stats.path.rtt.max(Duration::from_micros(50));
				let srtt_ratio = srtt.as_secs_f64() / srtt_base.as_secs_f64();
				let remaining = total_bytes.saturating_sub(bytes_now);

				last_bytes = bytes_now;
				last_lost = stats.path.lost_packets;
				last_sent = stats.path.sent_packets;
				last_sample_at = now;

				let interval = stream_probe_interval(srtt);
				tick = tokio::time::interval_at(now + interval, interval);
				tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

				// 冷却期内只采样，不做决策（退避后的 N 保持至少 2T）。
				if now < cooldown_until {
					continue;
				}

				let gain = if probing && probe_baseline_goodput > 0.0 {
					Some((window_goodput - probe_baseline_goodput) / probe_baseline_goodput)
				} else {
					None
				};
				let decision = StreamAdapt::decide(StreamAdaptInput {
					current_n: target_n,
					gain,
					loss_rate,
					srtt_ratio,
					remaining_bytes: remaining,
					ceiling_reached: ceiling,
				});
				if decision.next_n != target_n || decision.reason != StreamAdaptReason::Hold {
					log_sink.log_info(
						"Session",
						&format!(
							"transfer.adapt transfer_id={req_id} old_n={target_n} new_n={} reason={:?} gain={gain:?} loss_rate={loss_rate:.4} srtt_ratio={srtt_ratio:.2} window_goodput={window_goodput:.0}B/s remaining={remaining}",
							decision.next_n, decision.reason
						),
						Some(&format!(
							"传输流数自适应: 传输ID={req_id}，旧并发={target_n}，新并发={}，原因={:?}，增益={gain:?}，丢包率={loss_rate:.4}，RTT倍数={srtt_ratio:.2}，窗口吞吐={window_goodput:.0}B/s，剩余={remaining}",
							decision.next_n, decision.reason
						)),
					);
				}

				match decision.reason {
					StreamAdaptReason::ProbeStarted | StreamAdaptReason::ProbeAccepted => {
						probing = true;
						probe_baseline_goodput = window_goodput;
					}
					StreamAdaptReason::ProbeRejected => {
						// decision 已把 ceiling 置 true，本传输不再上探。
						probing = false;
					}
					StreamAdaptReason::CongestionReduce => {
						probing = false;
						cooldown_until = now + interval.saturating_mul(2);
					}
					StreamAdaptReason::SmallTransfer
					| StreamAdaptReason::Ceiling
					| StreamAdaptReason::Hold => {
						probing = false;
					}
				}
				// 目标并发不能超过计划区间数（LAN 只切 2 段时，探针最多到 2）。
				let plan_cap = ranges.len().clamp(1, MAX_PAYLOAD_STREAMS_PER_TRANSFER) as u8;
				target_n = decision.next_n.min(plan_cap);
				ceiling = decision.ceiling_reached;
			}
		}
	}

	Ok(bytes_sent.load(Ordering::Relaxed))
}
