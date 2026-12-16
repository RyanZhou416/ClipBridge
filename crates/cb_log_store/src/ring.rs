//! Bounded, non-blocking ring that decouples log producers from the SQLite flush thread.

use std::collections::VecDeque;

use crate::types::{StoreLogLevel, StoreLogRecord};

/// Default number of buffered records before producers start evicting.
pub(crate) const DEFAULT_RING_CAPACITY: usize = 4096;

/// Ring plus the producer acceptance flag; both are guarded by the caller's mutex.
pub(crate) struct RingGate {
	pub(crate) ring: BoundedLogRing,
	pub(crate) accepting: bool,
}

impl RingGate {
	pub(crate) fn new() -> Self {
		Self {
			ring: BoundedLogRing::new(DEFAULT_RING_CAPACITY),
			accepting: true,
		}
	}
}

impl Default for RingGate {
	fn default() -> Self {
		Self::new()
	}
}

/// Bounded FIFO of pending log records with eviction accounting.
pub(crate) struct BoundedLogRing {
	capacity: usize,
	records: VecDeque<StoreLogRecord>,
	dropped_since_last: u64,
	dropped_total: u64,
}

impl BoundedLogRing {
	pub(crate) fn new(capacity: usize) -> Self {
		Self {
			capacity,
			records: VecDeque::with_capacity(capacity),
			dropped_since_last: 0,
			dropped_total: 0,
		}
	}

	pub(crate) fn len(&self) -> usize {
		self.records.len()
	}

	pub(crate) fn is_empty(&self) -> bool {
		self.records.is_empty()
	}

	/// Enqueues `record`, evicting the oldest `Trace`/`Debug` entry first and the
	/// oldest entry otherwise. Returns `false` only when nothing could be retained
	/// (zero capacity); a retained record never re-inserts evicted entries.
	pub(crate) fn push(&mut self, record: StoreLogRecord) -> bool {
		if self.capacity == 0 {
			self.note_eviction();
			return false;
		}
		if self.records.len() >= self.capacity {
			let victim = self
				.records
				.iter()
				.position(|queued| is_low_priority(queued.level))
				.unwrap_or(0);
			self.records.remove(victim);
			self.note_eviction();
		}
		self.records.push_back(record);
		true
	}

	/// Removes up to `max` records in arrival order and returns them together with
	/// the number of ring evictions observed since the previous drain.
	pub(crate) fn drain_up_to(&mut self, max: usize) -> (Vec<StoreLogRecord>, u64) {
		let take = max.min(self.records.len());
		let records: Vec<StoreLogRecord> = self.records.drain(..take).collect();
		let dropped = self.dropped_since_last;
		self.dropped_since_last = 0;
		(records, dropped)
	}

	/// Accounts for a batch that was discarded after the flush retry budget ran out.
	pub(crate) fn note_flush_dropped(&mut self, count: u64) {
		self.dropped_total = self.dropped_total.saturating_add(count);
	}

	pub(crate) fn dropped_total(&self) -> u64 {
		self.dropped_total
	}

	fn note_eviction(&mut self) {
		self.dropped_since_last = self.dropped_since_last.saturating_add(1);
		self.dropped_total = self.dropped_total.saturating_add(1);
	}
}

fn is_low_priority(level: StoreLogLevel) -> bool {
	matches!(level, StoreLogLevel::Trace | StoreLogLevel::Debug)
}
