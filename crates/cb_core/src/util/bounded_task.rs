//! Bounded-budget async operation wrapper with lock-free slow/timeout telemetry.
//!
//! Isolates potentially slow I/O, network probe, or OS calls behind explicit
//! time budgets so callers degrade gracefully instead of stalling pipelines.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Execution budget for a bounded task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundedBudget {
	pub wait_budget: Duration,
	pub slow_threshold: Duration,
	pub stale_after: Duration,
}

impl Default for BoundedBudget {
	fn default() -> Self {
		Self {
			wait_budget: Duration::from_millis(250),
			slow_threshold: Duration::from_millis(120),
			stale_after: Duration::from_secs(10),
		}
	}
}

/// Immutable numeric snapshot of bounded-task execution health (zero-PII).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BoundedMetricsSnapshot {
	pub total_calls: u64,
	pub timeouts: u64,
	pub slow_calls: u64,
	pub stale_drops: u64,
	pub max_elapsed_ms: u64,
}

/// Lock-free telemetry counters for bounded operations.
#[derive(Debug, Default)]
pub struct BoundedMetrics {
	total_calls: AtomicU64,
	timeouts: AtomicU64,
	slow_calls: AtomicU64,
	stale_drops: AtomicU64,
	max_elapsed_ms: AtomicU64,
}

impl BoundedMetrics {
	pub const fn new() -> Self {
		Self {
			total_calls: AtomicU64::new(0),
			timeouts: AtomicU64::new(0),
			slow_calls: AtomicU64::new(0),
			stale_drops: AtomicU64::new(0),
			max_elapsed_ms: AtomicU64::new(0),
		}
	}

	pub fn record_stale_drop(&self) {
		self.stale_drops.fetch_add(1, Ordering::Relaxed);
	}

	pub fn snapshot(&self) -> BoundedMetricsSnapshot {
		BoundedMetricsSnapshot {
			total_calls: self.total_calls.load(Ordering::Relaxed),
			timeouts: self.timeouts.load(Ordering::Relaxed),
			slow_calls: self.slow_calls.load(Ordering::Relaxed),
			stale_drops: self.stale_drops.load(Ordering::Relaxed),
			max_elapsed_ms: self.max_elapsed_ms.load(Ordering::Relaxed),
		}
	}

	fn record_elapsed(&self, elapsed: Duration) {
		let ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
		let _ = self.max_elapsed_ms.fetch_max(ms, Ordering::Relaxed);
	}
}

/// Result of running a future inside a [`BoundedBudget`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundedOutcome<T> {
	Completed { value: T, elapsed: Duration },
	TimedOut { elapsed: Duration },
}

/// Runs `fut` under `budget.wait_budget` without spawning an untracked task.
pub async fn run_bounded<T, F>(
	budget: BoundedBudget,
	metrics: &BoundedMetrics,
	fut: F,
) -> BoundedOutcome<T>
where
	F: Future<Output = T>,
{
	metrics.total_calls.fetch_add(1, Ordering::Relaxed);
	let started = Instant::now();
	match tokio::time::timeout(budget.wait_budget, fut).await {
		Ok(value) => {
			let elapsed = started.elapsed();
			metrics.record_elapsed(elapsed);
			if elapsed >= budget.slow_threshold {
				metrics.slow_calls.fetch_add(1, Ordering::Relaxed);
			}
			BoundedOutcome::Completed { value, elapsed }
		}
		Err(_) => {
			let elapsed = started.elapsed();
			metrics.record_elapsed(elapsed);
			metrics.timeouts.fetch_add(1, Ordering::Relaxed);
			BoundedOutcome::TimedOut { elapsed }
		}
	}
}

/// Returns true when a sample captured at `captured_at` is older than `stale_after`.
pub fn is_stale(captured_at: Instant, now: Instant, stale_after: Duration) -> bool {
	now.saturating_duration_since(captured_at) > stale_after
}

#[cfg(test)]
mod tests {
	use super::*;

	#[tokio::test]
	async fn completed_and_timed_out_update_metrics() {
		let metrics = BoundedMetrics::new();
		let budget = BoundedBudget {
			wait_budget: Duration::from_millis(80),
			slow_threshold: Duration::from_millis(20),
			stale_after: Duration::from_secs(5),
		};

		let fast = run_bounded(budget, &metrics, async { 42u32 }).await;
		assert!(matches!(fast, BoundedOutcome::Completed { value: 42, .. }));

		let timed = run_bounded(budget, &metrics, async {
			tokio::time::sleep(Duration::from_millis(250)).await;
			7u32
		})
		.await;
		assert!(matches!(timed, BoundedOutcome::TimedOut { .. }));

		metrics.record_stale_drop();
		let snap = metrics.snapshot();
		assert_eq!(snap.total_calls, 2);
		assert_eq!(snap.timeouts, 1);
		assert_eq!(snap.stale_drops, 1);
		assert!(snap.max_elapsed_ms >= 50);

		let t0 = Instant::now();
		assert!(!is_stale(
			t0,
			t0 + Duration::from_secs(2),
			budget.stale_after
		));
		assert!(is_stale(
			t0,
			t0 + Duration::from_secs(6),
			budget.stale_after
		));
	}
}
