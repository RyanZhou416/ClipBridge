use crate::runtime::budget::TOMBSTONE_RETENTION_MS;
use crate::util::hlc::{cmp_hlc_origin, Hlc};

/// Result of checking `origin_seq` against the local per-origin watermark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqDecision {
	/// `origin_seq <= local_head`: already applied; skip idempotently.
	Duplicate,
	/// `origin_seq == local_head + 1`: contiguous; apply.
	ApplyNext,
	/// `origin_seq == 0` or `origin_seq > local_head + 1`: reject the batch.
	Gap { expected: u64, got: u64 },
}

pub fn check_origin_seq(local_head: u64, origin_seq: u64) -> SeqDecision {
	let expected = local_head.saturating_add(1);
	if origin_seq == 0 {
		return SeqDecision::Gap { expected, got: 0 };
	}
	if origin_seq <= local_head {
		SeqDecision::Duplicate
	} else if origin_seq == expected {
		SeqDecision::ApplyNext
	} else {
		SeqDecision::Gap {
			expected,
			got: origin_seq,
		}
	}
}

/// LWW: true only when `(new_hlc, new_origin)` is strictly greater.
pub fn lww_wins(existing_hlc: Hlc, existing_origin: &str, new_hlc: Hlc, new_origin: &str) -> bool {
	cmp_hlc_origin(new_hlc, new_origin, existing_hlc, existing_origin)
		== std::cmp::Ordering::Greater
}

/// Timestamp before which tombstones may be physically purged.
pub fn tombstone_purge_cutoff_ms(now_ms: i64) -> i64 {
	now_ms.saturating_sub(TOMBSTONE_RETENTION_MS)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn origin_sequences_are_classified_against_the_watermark() {
		assert_eq!(
			check_origin_seq(0, 0),
			SeqDecision::Gap {
				expected: 1,
				got: 0
			}
		);
		assert_eq!(check_origin_seq(4, 1), SeqDecision::Duplicate);
		assert_eq!(check_origin_seq(4, 4), SeqDecision::Duplicate);
		assert_eq!(check_origin_seq(4, 5), SeqDecision::ApplyNext);
		assert_eq!(check_origin_seq(0, 1), SeqDecision::ApplyNext);
		assert_eq!(
			check_origin_seq(4, 7),
			SeqDecision::Gap {
				expected: 5,
				got: 7
			}
		);
		assert_eq!(check_origin_seq(u64::MAX, u64::MAX), SeqDecision::Duplicate);
	}

	#[test]
	fn lww_prefers_the_higher_hlc_then_the_higher_origin() {
		assert!(lww_wins(Hlc::new(100, 1), "a", Hlc::new(101, 0), "a"));
		assert!(!lww_wins(Hlc::new(101, 0), "a", Hlc::new(100, 9), "a"));
		assert!(lww_wins(Hlc::new(100, 1), "a", Hlc::new(100, 2), "a"));
		assert!(lww_wins(Hlc::new(100, 1), "a", Hlc::new(100, 1), "b"));
		assert!(!lww_wins(Hlc::new(100, 1), "b", Hlc::new(100, 1), "a"));
		assert!(!lww_wins(Hlc::new(100, 1), "a", Hlc::new(100, 1), "a"));
	}

	#[test]
	fn tombstone_cutoff_is_now_minus_the_retention_window() {
		let now = 1_700_000_000_000 + TOMBSTONE_RETENTION_MS;
		assert_eq!(tombstone_purge_cutoff_ms(now), 1_700_000_000_000);
		assert_eq!(tombstone_purge_cutoff_ms(0), -TOMBSTONE_RETENTION_MS);
		assert_eq!(tombstone_purge_cutoff_ms(i64::MIN), i64::MIN);
	}
}
