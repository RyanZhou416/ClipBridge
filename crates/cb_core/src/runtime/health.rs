use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};

use crate::api::types::{CorePhase, HealthSnapshot};
use crate::runtime::budget::CORE_VERSION;
use crate::util::time::now_ms;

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
}

fn decrement(counter: &AtomicU32) {
	let _ = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
		value.checked_sub(1)
	});
}
