// cb_core/src/api/queries.rs
//
// t21（§4.5.1 三类入口 · 查询）：只读查询一律**有界同步**，且不跨执行体往返：
// - `list_peers` / `status` 直接读内存快照（`PeerRegistry` / 事件 sink），零往返；
// - 其余查询走只读连接池（WAL 快照），不等待写连接的 checkpoint。
//
// 预算见 [`QUERY_DEADLINE`]。注意：阻塞式 SQLite 调用无法被抢占，所以这里把
// 超预算做成**可观测**（warn + 计数）而不是伪造超时；真正的硬取消需要可取消
// 读池（t30）。命令在 `commands.rs`，摄入在 `ingest.rs`，facade 在 `mod.rs`。

use super::*;
use crate::planes::event::registry::PeerEntry;

/// §4.5.1 / §4.5.4：查询的截止预算（默认 2s）。
///
/// 超预算的查询**不会**被强制中断（读连接池里的 SQLite 调用不可取消），而是记录
/// warn；`QUERY_TIMEOUT` 的强制返回留给可取消读池（t30）。
pub const QUERY_DEADLINE: Duration = Duration::from_secs(2);

/// `PeerEntry`（事件泵维护的内存投影）→ `PeerStatus`（对外 DTO）。
pub(crate) fn peer_status_from_entry(entry: &PeerEntry) -> PeerStatus {
	PeerStatus {
		device_id: entry.device_id.clone(),
		device_name: entry.name.clone(),
		state: if entry.online {
			PeerConnectionState::Online
		} else if entry.requires_attention {
			// 熔断（§4.4.7）：已停止自动重连，按 Backoff 表达“等用户处置”。
			PeerConnectionState::Backoff
		} else {
			PeerConnectionState::Offline
		},
		last_seen_ts_ms: entry.last_seen_ms,
		share_to_peer: entry.share_to_peer,
		accept_from_peer: entry.accept_from_peer,
	}
}

impl Core {
	/**
	 * 查询：当前设备列表（**只读内存快照，零执行体往返**）。
	 *
	 * §4.5.1 硬约束：查询只读内存投影，绝不为了拿设备列表向 NetManager 发命令再等
	 * 回包。快照由 `cb-event-pump` 线程在消费 `PEER_*` 事件时维护（copy-on-write），
	 * 这里只复制一个 `Arc`。
	 */
	pub fn list_peers(&self) -> anyhow::Result<Vec<PeerStatus>> {
		self.ensure_query_ready()?;
		let started = Instant::now();
		let snapshot = self.inner.peers_snapshot();
		let peers: Vec<PeerStatus> = snapshot.peers.iter().map(peer_status_from_entry).collect();
		self.note_query_deadline("list_peers", started);
		Ok(peers)
	}

	/**
	 * §4.5.4 / §4.8.1：Core 状态快照 `{instance_id, event_seq, phase, health, counts}`。
	 *
	 * **只报真实可得的，其余标 `"unknown"`，禁止伪造**：
	 * - `instance_id` / `event_seq`：事件 sink 的真实值（每次 `cb_init` 换 instance）；
	 * - `phase`：当前只有 `RUNNING` / `STOPPED` 两种真实状态（5 态 FSM 由 t23 落地，
	 *   `INITIALIZING` / `DEGRADED` / `SHUTTING_DOWN` 在那之前不会出现）；
	 * - `health`：日志执行体是真实计数，store 只有 healthy 布尔，net 只报
	 *   `enabled` / `disabled`；
	 * - `counts`：只有 `peers` 来自内存投影；`items` / `history` 不做 SQL 全表 COUNT
	 *   （状态查询会被壳周期轮询，不允许触发 DB 扫描）。
	 */
	pub fn status(&self) -> anyhow::Result<serde_json::Value> {
		// t23（§4.4.8）：phase/health 都来自 `runtime::Lifecycle` + `Inner::health`。
		let health = self.inner.health();
		let peers = self.inner.peers_snapshot();

		Ok(serde_json::json!({
			"instance_id": self.inner.event_instance_id(),
			"event_seq": self.inner.event_seq(),
			"phase": health.phase,
			"health": health,
			"counts": {
				"peers": peers.peers.len(),
				"items": "unknown",
				"history": "unknown",
			}
		}))
	}

	/**
	 * 兼容投影：旧 FFI（`cb_get_status`）仍在读的扁平形状。
	 *
	 * 新代码用 [`Self::status`]。这里保持字段名/语义不变，避免外壳在
	 * `cb_get_status` 切到 `status()` 之前出现回归。
	 */
	pub fn get_status(&self) -> anyhow::Result<serde_json::Value> {
		// t23（§4.4.8）：**补字段不删旧字段**（旧 FFI/外壳仍读 status/device_id/…）。
		// `phase`/`health` 来自 5 态 FSM 与各执行体快照；`status` 保留旧值语义。
		let is_shutdown = self.inner.is_shutting_down();
		let health = self.inner.health();

		Ok(serde_json::json!({
			"status": if is_shutdown { "Shutdown" } else { "Running" },
			"device_id": self.inner.config().device_id,
			"account_uid": self.inner.config().account_uid,
			"net_enabled": self.inner.net().is_some(),
			"config": self.inner.config().app_config,
			// --- t23 新增（§4.4.8 / §4.5.4）---
			"instance_id": self.inner.event_instance_id(),
			"event_seq": self.inner.event_seq(),
			"phase": health.phase,
			"health": health,
		}))
	}

	/// §4.8.1：本次 Core 实例的 `instance_id`（**唯一来源** = 事件 sink，事件信封里
	/// 用的就是它）。
	///
	/// C ABI 边界（`cb_init` / `cb_get_status`）必须转发这个值，不许另造第二个 id：
	/// 外壳拿它和事件信封比对，两个 id 会让「正常重启」被误判成「Core 重建」并清空
	/// 本地投影（B1 的 P0 回归点）。
	pub fn instance_id(&self) -> &str {
		self.inner.event_instance_id()
	}

	/// 查询入口的存活检查（关闭中一律拒绝，§4.4.9）。
	///
	/// `pub(crate)`：`api/mod.rs` 的两条 §4.5.4 分页查询（`list_history_page` /
	/// `list_peers_page`）与这里的所有查询共用同一道门与同一条错误文案
	/// （B5/D3：它们曾经漏掉关闭守卫，关闭后仍会读只读池/内存投影）。
	pub(crate) fn ensure_query_ready(&self) -> anyhow::Result<()> {
		if self.inner.is_shutting_down() {
			anyhow::bail!("core already shutdown");
		}
		Ok(())
	}

	/// §4.5.1：查询预算的可观测化（不中断已完成的结果，只把超预算变成可检索信号）。
	fn note_query_deadline(&self, operation: &str, started: Instant) {
		let elapsed = started.elapsed();
		if elapsed > QUERY_DEADLINE {
			self.inner.log_sink().log_warn(
				"Query",
				&format!(
					"{operation} exceeded QUERY_DEADLINE: {elapsed:?} > {QUERY_DEADLINE:?} (result still returned; hard cancellation awaits a cancellable reader pool)"
				),
				Some(&format!(
					"{operation} 超出查询截止时间：{elapsed:?} > {QUERY_DEADLINE:?}（结果仍返回；硬取消需可取消读池）"
				)),
			);
		}
	}

	/// 查询历史元数据（**只保留 `limit`，不支持分页**）。
	///
	/// B5/D5：旧签名带 `cursor: Option<i64>`，但那份实现用**单列** keyset
	/// （`h.sort_ts_ms < cursor`）去翻一个按 `(sort_ts_ms DESC, history_id DESC)`
	/// 复合键排序的结果：同一毫秒有多行时整批同行值的行会被静默漏掉。该参数
	/// 已删除；需要分页请用 §4.5.4 的 [`Core::list_history_page`]（双向 keyset +
	/// `change_seq` 增量）。
	pub fn list_history(&self, limit: usize) -> anyhow::Result<Vec<ItemMeta>> {
		if self.inner.is_shutting_down() {
			anyhow::bail!("core already shutdown");
		}
		// Task B：查询走只读连接池，不再等待写连接的 WAL checkpoint。
		self.inner
			.store_reader()
			.list_history_metas(&self.inner.config().account_uid, limit)
	}

	pub fn get_item_meta(&self, item_id: &str) -> anyhow::Result<Option<ItemMeta>> {
		if self.inner.is_shutting_down() {
			anyhow::bail!("core already shutdown");
		}
		// Task B：只读连接池（WAL 快照），与写路径解耦。
		self.inner.store_reader().get_item_meta_by_id(item_id)
	}

	/// 统计窗口归一化，保持旧 FFI 行为：`end_ts_ms==0` 取当前时间；
	/// 只有 start/end 都为 0 时 start 才使用默认跨度（1h 或 24h）。
	fn stats_window(start_ts_ms: i64, end_ts_ms: i64, default_span_ms: i64) -> (i64, i64) {
		let use_default_start = start_ts_ms == 0 && end_ts_ms == 0;
		let end_ts = if end_ts_ms == 0 { now_ms() } else { end_ts_ms };
		let start_ts = if use_default_start {
			end_ts - default_span_ms
		} else {
			start_ts_ms
		};
		(start_ts, end_ts)
	}

	fn normalize_bucket_sec(bucket_sec: i32, default_sec: i32) -> i32 {
		if bucket_sec > 0 {
			bucket_sec
		} else {
			default_sec
		}
	}

	/// 缓存统计：从 `content_cache` 现算，不再依赖已删除的 `stats.db`。
	///
	/// - `current_cache_bytes` = `SUM(total_bytes) WHERE present=1`（与 GC 的账面口径一致）。
	/// - `series`：把 `present=1` 的行按 `created_ts_ms` 归桶、累加成“截至该桶的缓存占用”。
	///   窗口之前的行作为基线并入第一个点；没有历史指标表，所以这是能从现存数据
	///   诚实还原的全部信息（`created_ts_ms` 是内容创建时间，不是 blob 落盘时间）。
	pub fn query_cache_stats(
		&self,
		start_ts_ms: i64,
		end_ts_ms: i64,
		bucket_sec: i32,
	) -> anyhow::Result<serde_json::Value> {
		let (start_ts, end_ts) = Self::stats_window(start_ts_ms, end_ts_ms, 60 * 60 * 1000);
		let bucket_sec = Self::normalize_bucket_sec(bucket_sec, 10);
		let bucket_ms = i64::from(bucket_sec) * 1000;

		// Task B：统计查询走只读池；两次查询各自拿一条快照连接。
		let rows = self.inner.store_reader().list_present_cache_rows()?;
		let current_cache_bytes = self.inner.store_reader().sum_present_bytes()?;

		let mut baseline = 0i64;
		let mut buckets: Vec<(i64, i64)> = Vec::new();
		for (created_ts_ms, bytes) in rows {
			if created_ts_ms > end_ts {
				// 创建时间在未来（时钟漂移）：不计入当前窗口。
				continue;
			}
			if created_ts_ms < start_ts {
				baseline += bytes;
				continue;
			}
			let bucket_ts = (created_ts_ms / bucket_ms) * bucket_ms;
			match buckets.last_mut() {
				Some((ts, sum)) if *ts == bucket_ts => *sum += bytes,
				_ => buckets.push((bucket_ts, bytes)),
			}
		}

		let mut series = Vec::with_capacity(buckets.len() + 1);
		if baseline > 0 {
			series.push(serde_json::json!({
				"ts_ms": start_ts,
				"cache_bytes": baseline
			}));
		}
		let mut cumulative = baseline;
		for (ts_ms, bytes) in buckets {
			cumulative += bytes;
			series.push(serde_json::json!({
				"ts_ms": ts_ms,
				"cache_bytes": cumulative
			}));
		}

		Ok(serde_json::json!({
			"window": {
				"start_ts_ms": start_ts,
				"end_ts_ms": end_ts,
				"bucket_sec": bucket_sec
			},
			"series": series,
			"current_cache_bytes": current_cache_bytes
		}))
	}

	/// 网络统计：核心从未记录线上字节计数器（`Session` 的 `bytes_sent` 只活在单次
	/// 传输对象里，传输结束即释放；也没有历史采样表），因此 `bytes_sent` /
	/// `bytes_recv` 无法被如实计算。
	///
	/// 这里只返回一个显式的 0 点（字段按契约给 0），不生成整段假的零曲线，也不把
	/// 设备数/在线数硬塞进字节字段——那会是伪造趋势。设备列表请走 `cb_list_peers`。
	pub fn query_net_stats(
		&self,
		start_ts_ms: i64,
		end_ts_ms: i64,
		bucket_sec: i32,
	) -> anyhow::Result<serde_json::Value> {
		let (start_ts, end_ts) = Self::stats_window(start_ts_ms, end_ts_ms, 60 * 60 * 1000);
		let bucket_sec = Self::normalize_bucket_sec(bucket_sec, 10);

		Ok(serde_json::json!({
			"window": {
				"start_ts_ms": start_ts,
				"end_ts_ms": end_ts,
				"bucket_sec": bucket_sec
			},
			"series": [{
				"ts_ms": end_ts,
				"bytes_sent": 0,
				"bytes_recv": 0
			}]
		}))
	}

	/// 活动统计：把 `history` 行按时间桶聚合，返回每个桶的 text/image/file_list 计数。
	///
	/// 默认窗口最近 24 小时、桶宽 60s（与旧 FFI 默认值一致）；图表因此能显示真实
	/// 摄入活动，而不是永远为空。
	pub fn query_activity_stats(
		&self,
		start_ts_ms: i64,
		end_ts_ms: i64,
		bucket_sec: i32,
	) -> anyhow::Result<serde_json::Value> {
		let (start_ts, end_ts) = Self::stats_window(start_ts_ms, end_ts_ms, 24 * 60 * 60 * 1000);
		let bucket_sec = Self::normalize_bucket_sec(bucket_sec, 60);
		let bucket_ms = i64::from(bucket_sec) * 1000;

		// Task B：活动统计走只读池，避免被写连接的 checkpoint 拖慢。
		let buckets = self
			.inner
			.store_reader()
			.activity_buckets(start_ts, end_ts, bucket_ms)?;

		let series: Vec<serde_json::Value> = buckets
			.iter()
			.map(|b| {
				serde_json::json!({
					"ts_ms": b.ts_ms,
					"text_count": b.text_count,
					"image_count": b.image_count,
					"files_count": b.file_list_count
				})
			})
			.collect();

		Ok(serde_json::json!({
			"window": {
				"start_ts_ms": start_ts,
				"end_ts_ms": end_ts,
				"bucket_sec": bucket_sec
			},
			"series": series
		}))
	}
}
