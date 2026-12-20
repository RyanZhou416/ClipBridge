use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};

use crate::api::types::{CorePhase, HealthSnapshot};
use crate::runtime::budget::CORE_VERSION;
use crate::util::time::now_ms;

/// Lock-free operational metrics backing Zero-PII [`crate::api::types::CoreDiagnosticsSnapshot`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OperationalCounters {
	pub blob_ingests_total: u64,
	pub blob_dedup_hits_total: u64,
	pub blob_dedup_bytes_saved: u64,
	pub blob_reads_total: u64,
	pub blob_read_bytes_total: u64,
	pub clipboard_items_ingested: u64,
	pub clipboard_bytes_ingested: u64,
	pub gc_runs_total: u64,
	pub gc_bytes_freed_total: u64,
}

/// Lock-free atomic counters backing [`HealthSnapshot`].
///
/// Every field is a plain atomic load; [`HealthCounters::snapshot`] performs no
/// blocking, no SQL, and no file I/O.
pub struct HealthCounters {
	started_ms: AtomicI64,
	blob_cache_bytes: AtomicU64,
	active_ingest_leases: AtomicU32,
	active_read_leases: AtomicU32,
	connected_peers: AtomicU32,
	active_transfer_tasks: AtomicU32,
	blob_ingests_total: AtomicU64,
	blob_dedup_hits_total: AtomicU64,
	blob_dedup_bytes_saved: AtomicU64,
	blob_reads_total: AtomicU64,
	blob_read_bytes_total: AtomicU64,
	clipboard_items_ingested: AtomicU64,
	clipboard_bytes_ingested: AtomicU64,
	gc_runs_total: AtomicU64,
	gc_bytes_freed_total: AtomicU64,
}

impl HealthCounters {
	pub fn new(started_ms: i64) -> Self {
		Self {
			started_ms: AtomicI64::new(started_ms),
			blob_cache_bytes: AtomicU64::new(0),
			active_ingest_leases: AtomicU32::new(0),
			active_read_leases: AtomicU32::new(0),
			connected_peers: AtomicU32::new(0),
			active_transfer_tasks: AtomicU32::new(0),
			blob_ingests_total: AtomicU64::new(0),
			blob_dedup_hits_total: AtomicU64::new(0),
			blob_dedup_bytes_saved: AtomicU64::new(0),
			blob_reads_total: AtomicU64::new(0),
			blob_read_bytes_total: AtomicU64::new(0),
			clipboard_items_ingested: AtomicU64::new(0),
			clipboard_bytes_ingested: AtomicU64::new(0),
			gc_runs_total: AtomicU64::new(0),
			gc_bytes_freed_total: AtomicU64::new(0),
		}
	}

	pub fn snapshot(&self, phase: CorePhase, profile_id: &str, instance_id: u64) -> HealthSnapshot {
		let started_ms = self.started_ms.load(Ordering::Relaxed);
		let now = now_ms().max(started_ms);
		HealthSnapshot {
			core_version: CORE_VERSION.to_owned(),
			phase,
			profile_id: profile_id.to_owned(),
			instance_id,
			uptime_ms: u64::try_from(now - started_ms).unwrap_or(0),
			blob_cache_bytes: self.blob_cache_bytes.load(Ordering::Relaxed),
			active_ingest_leases: self.active_ingest_leases.load(Ordering::Relaxed),
			active_read_leases: self.active_read_leases.load(Ordering::Relaxed),
			connected_peers: self.connected_peers.load(Ordering::Relaxed),
			active_transfer_tasks: self.active_transfer_tasks.load(Ordering::Relaxed),
		}
	}

	pub fn add_blob_cache_bytes(&self, bytes: u64) {
		self.blob_cache_bytes.fetch_add(bytes, Ordering::Relaxed);
	}

	pub fn set_blob_cache_bytes(&self, bytes: u64) {
		self.blob_cache_bytes.store(bytes, Ordering::Relaxed);
	}

	pub fn sub_blob_cache_bytes(&self, bytes: u64) {
		let _ = self
			.blob_cache_bytes
			.try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
				value.checked_sub(bytes)
			});
	}

	pub fn inc_active_ingest_leases(&self) {
		self.active_ingest_leases.fetch_add(1, Ordering::Relaxed);
	}

	pub fn dec_active_ingest_leases(&self) {
		decrement(&self.active_ingest_leases);
	}

	pub fn inc_active_read_leases(&self) {
		self.active_read_leases.fetch_add(1, Ordering::Relaxed);
	}

	pub fn dec_active_read_leases(&self) {
		decrement(&self.active_read_leases);
	}

	pub fn set_connected_peers(&self, count: u32) {
		self.connected_peers.store(count, Ordering::Relaxed);
	}

	pub fn set_active_transfer_tasks(&self, count: u32) {
		self.active_transfer_tasks.store(count, Ordering::Relaxed);
	}

	pub fn operational_snapshot(&self) -> OperationalCounters {
		OperationalCounters {
			blob_ingests_total: self.blob_ingests_total.load(Ordering::Relaxed),
			blob_dedup_hits_total: self.blob_dedup_hits_total.load(Ordering::Relaxed),
			blob_dedup_bytes_saved: self.blob_dedup_bytes_saved.load(Ordering::Relaxed),
			blob_reads_total: self.blob_reads_total.load(Ordering::Relaxed),
			blob_read_bytes_total: self.blob_read_bytes_total.load(Ordering::Relaxed),
			clipboard_items_ingested: self.clipboard_items_ingested.load(Ordering::Relaxed),
			clipboard_bytes_ingested: self.clipboard_bytes_ingested.load(Ordering::Relaxed),
			gc_runs_total: self.gc_runs_total.load(Ordering::Relaxed),
			gc_bytes_freed_total: self.gc_bytes_freed_total.load(Ordering::Relaxed),
		}
	}

	pub fn record_blob_ingest(&self) {
		self.blob_ingests_total.fetch_add(1, Ordering::Relaxed);
	}

	pub fn record_blob_dedup_hit(&self, saved_bytes: u64) {
		self.blob_dedup_hits_total.fetch_add(1, Ordering::Relaxed);
		self.blob_dedup_bytes_saved
			.fetch_add(saved_bytes, Ordering::Relaxed);
	}

	pub fn record_blob_read(&self, size_bytes: u64) {
		self.blob_reads_total.fetch_add(1, Ordering::Relaxed);
		self.blob_read_bytes_total
			.fetch_add(size_bytes, Ordering::Relaxed);
	}

	pub fn record_clipboard_ingest(&self, total_bytes: u64) {
		self.clipboard_items_ingested
			.fetch_add(1, Ordering::Relaxed);
		self.clipboard_bytes_ingested
			.fetch_add(total_bytes, Ordering::Relaxed);
	}

	pub fn record_gc_run(&self, bytes_freed: u64) {
		self.gc_runs_total.fetch_add(1, Ordering::Relaxed);
		self.gc_bytes_freed_total
			.fetch_add(bytes_freed, Ordering::Relaxed);
	}
}

fn decrement(counter: &AtomicU32) {
	let _ = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
		value.checked_sub(1)
	});
}
