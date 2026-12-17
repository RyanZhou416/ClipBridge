use std::cmp::Ordering;

use parking_lot::Mutex;

use crate::util::time;

/// Hybrid Logical Clock value (§4.8.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hlc {
	pub ts_ms: i64,
	pub counter: u32,
}

impl Hlc {
	pub const ZERO: Self = Self {
		ts_ms: 0,
		counter: 0,
	};

	pub fn new(ts_ms: i64, counter: u32) -> Self {
		Self { ts_ms, counter }
	}
}

/// Total order over `(ts_ms, counter, origin_device_id)`.
pub fn cmp_hlc_origin(a: Hlc, a_origin: &str, b: Hlc, b_origin: &str) -> Ordering {
	a.cmp(&b).then_with(|| a_origin.cmp(b_origin))
}

/// Process-wide HLC generator; every allocation is serialized by a mutex.
pub struct HlcClock {
	state: Mutex<Hlc>,
}

impl HlcClock {
	pub fn new(initial: Hlc) -> Self {
		Self {
			state: Mutex::new(initial),
		}
	}

	/// Raise the clock to at least `min_hlc`; never moves it backwards.
	pub fn seed(&self, min_hlc: Hlc) {
		let mut state = self.state.lock();
		if min_hlc > *state {
			*state = min_hlc;
		}
	}

	pub fn current(&self) -> Hlc {
		*self.state.lock()
	}

	/// Allocate the next locally generated HLC using the shared wall clock.
	pub fn send(&self) -> Hlc {
		self.send_at(time::now_ms())
	}

	/// Allocate the next HLC with an injected wall-clock value.
	pub fn send_at(&self, now_ms: i64) -> Hlc {
		let mut state = self.state.lock();
		let last = *state;
		let next = if now_ms > last.ts_ms {
			Hlc::new(now_ms, 0)
		} else {
			match last.counter.checked_add(1) {
				Some(counter) => Hlc::new(last.ts_ms, counter),
				None => Hlc::new(last.ts_ms.saturating_add(1), 0),
			}
		};
		*state = next;
		next
	}

	/// Adopt a remote HLC when it is ahead of the local clock.
	pub fn observe(&self, remote: Hlc) {
		let mut state = self.state.lock();
		if remote > *state {
			*state = remote;
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn send_is_monotonic_and_rolls_forward_when_wall_clock_regresses() {
		let clock = HlcClock::new(Hlc::ZERO);
		assert_eq!(clock.send_at(1_000), Hlc::new(1_000, 0));
		assert_eq!(clock.send_at(1_000), Hlc::new(1_000, 1));
		assert_eq!(clock.send_at(999), Hlc::new(1_000, 2));
		assert_eq!(clock.send_at(2_000), Hlc::new(2_000, 0));
		assert_eq!(clock.current(), Hlc::new(2_000, 0));
	}

	#[test]
	fn send_carries_into_the_timestamp_when_the_counter_overflows() {
		let clock = HlcClock::new(Hlc::new(500, u32::MAX));
		assert_eq!(clock.send_at(100), Hlc::new(501, 0));
		assert_eq!(clock.current(), Hlc::new(501, 0));
	}

	#[test]
	fn observe_only_moves_the_clock_forward() {
		let clock = HlcClock::new(Hlc::new(10, 0));
		clock.observe(Hlc::new(100, 5));
		assert_eq!(clock.current(), Hlc::new(100, 5));
		clock.observe(Hlc::new(50, 0));
		assert_eq!(clock.current(), Hlc::new(100, 5));
		assert_eq!(clock.send_at(60), Hlc::new(100, 6));
	}

	#[test]
	fn seed_raises_the_initial_clock_only() {
		let clock = HlcClock::new(Hlc::new(10, 0));
		clock.seed(Hlc::new(20, 3));
		assert_eq!(clock.current(), Hlc::new(20, 3));
		clock.seed(Hlc::new(5, 0));
		assert_eq!(clock.current(), Hlc::new(20, 3));
	}

	#[test]
	fn send_allocates_strictly_increasing_values() {
		let clock = HlcClock::new(Hlc::ZERO);
		let first = clock.send();
		let second = clock.send();
		assert!(second > first);
	}

	#[test]
	fn origin_breaks_hlc_ties_lexicographically() {
		assert_eq!(
			cmp_hlc_origin(Hlc::new(1, 0), "a", Hlc::new(2, 0), "a"),
			Ordering::Less
		);
		assert_eq!(
			cmp_hlc_origin(Hlc::new(2, 0), "a", Hlc::new(2, 1), "a"),
			Ordering::Less
		);
		assert_eq!(
			cmp_hlc_origin(Hlc::new(2, 1), "a", Hlc::new(2, 1), "b"),
			Ordering::Less
		);
		assert_eq!(
			cmp_hlc_origin(Hlc::new(2, 1), "b", Hlc::new(2, 1), "b"),
			Ordering::Equal
		);
	}
}
