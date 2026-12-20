//! Zero-PII numeric diagnostics ledger for core subsystems.
//!
//! Owners report only item counts and estimated byte footprints—never keys,
//! clipboard contents, file paths, or secret material. Large collections use
//! bounded sampling so lock hold times stay O(1).

use std::collections::HashMap;
use std::mem::size_of;

use crate::api::types::{CoreDiagnosticsSnapshot, HealthSnapshot, SubsystemEstimate};
use crate::runtime::health::OperationalCounters;

const MAX_SAMPLE_ITEMS: usize = 32;

/// Estimates the memory footprint of a map by sampling at most 32 entries.
pub fn estimate_map_sampled<K, V, S, F>(
	name: &str,
	map: &HashMap<K, V, S>,
	mut payload_bytes: F,
) -> SubsystemEstimate
where
	F: FnMut(&K, &V) -> usize,
{
	let count = map.len();
	let mut bytes = map.capacity().saturating_mul(size_of::<(K, V)>());
	let sample_count = count.min(MAX_SAMPLE_ITEMS);
	if sample_count > 0 {
		let sampled: usize = map
			.iter()
			.take(sample_count)
			.map(|(k, v)| payload_bytes(k, v))
			.sum();
		bytes = bytes.saturating_add(sampled.saturating_mul(count) / sample_count);
	}
	SubsystemEstimate {
		name: name.to_owned(),
		count: u64::try_from(count).unwrap_or(u64::MAX),
		bytes: u64::try_from(bytes).unwrap_or(u64::MAX),
	}
}

/// Builds a lock-free Zero-PII [`CoreDiagnosticsSnapshot`] from [`HealthSnapshot`].
pub fn build_core_diagnostics(
	health: &HealthSnapshot,
	ops: &OperationalCounters,
) -> CoreDiagnosticsSnapshot {
	let subsystems = vec![
		SubsystemEstimate {
			name: "blob_cache".to_owned(),
			count: ops.blob_ingests_total.max(1),
			bytes: health.blob_cache_bytes,
		},
		SubsystemEstimate {
			name: "blob_dedup_saved".to_owned(),
			count: ops.blob_dedup_hits_total,
			bytes: ops.blob_dedup_bytes_saved,
		},
		SubsystemEstimate {
			name: "blob_reads".to_owned(),
			count: ops.blob_reads_total,
			bytes: ops.blob_read_bytes_total,
		},
		SubsystemEstimate {
			name: "clipboard_ingests".to_owned(),
			count: ops.clipboard_items_ingested,
			bytes: ops.clipboard_bytes_ingested,
		},
		SubsystemEstimate {
			name: "gc_reclaimed".to_owned(),
			count: ops.gc_runs_total,
			bytes: ops.gc_bytes_freed_total,
		},
		SubsystemEstimate {
			name: "active_ingest_leases".to_owned(),
			count: u64::from(health.active_ingest_leases),
			bytes: u64::from(health.active_ingest_leases).saturating_mul(256),
		},
		SubsystemEstimate {
			name: "active_read_leases".to_owned(),
			count: u64::from(health.active_read_leases),
			bytes: u64::from(health.active_read_leases).saturating_mul(256),
		},
		SubsystemEstimate {
			name: "connected_peers".to_owned(),
			count: u64::from(health.connected_peers),
			bytes: u64::from(health.connected_peers).saturating_mul(1024),
		},
		SubsystemEstimate {
			name: "active_transfer_tasks".to_owned(),
			count: u64::from(health.active_transfer_tasks),
			bytes: u64::from(health.active_transfer_tasks).saturating_mul(2048),
		},
	];

	CoreDiagnosticsSnapshot {
		core_version: health.core_version.clone(),
		phase: health.phase,
		uptime_ms: health.uptime_ms,
		subsystems,
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::api::types::CorePhase;

	#[test]
	fn sampled_map_and_core_diagnostics_emit_only_numeric_estimates() {
		let mut map = HashMap::new();
		for i in 0..64u32 {
			map.insert(format!("k{i}"), vec![0u8; 100]);
		}
		let est = estimate_map_sampled("test_cache", &map, |k, v| k.len() + v.len());
		assert_eq!(est.name, "test_cache");
		assert_eq!(est.count, 64);
		assert!(est.bytes >= 64 * 100);

		let health = HealthSnapshot {
			core_version: "0.1.0".to_owned(),
			phase: CorePhase::Running,
			profile_id: "profile-secret".to_owned(),
			instance_id: 1,
			uptime_ms: 1234,
			blob_cache_bytes: 8192,
			active_ingest_leases: 2,
			active_read_leases: 1,
			connected_peers: 3,
			active_transfer_tasks: 1,
		};
		let ops = OperationalCounters {
			blob_ingests_total: 4,
			blob_dedup_hits_total: 2,
			blob_dedup_bytes_saved: 4096,
			blob_reads_total: 7,
			blob_read_bytes_total: 16384,
			clipboard_items_ingested: 6,
			clipboard_bytes_ingested: 12288,
			gc_runs_total: 1,
			gc_bytes_freed_total: 512,
		};
		let diag = build_core_diagnostics(&health, &ops);
		assert_eq!(diag.subsystems.len(), 9);
		assert_eq!(diag.subsystems[0].name, "blob_cache");
		assert_eq!(diag.subsystems[0].bytes, 8192);
		assert_eq!(diag.subsystems[1].name, "blob_dedup_saved");
		assert_eq!(diag.subsystems[1].count, 2);
		assert_eq!(diag.subsystems[1].bytes, 4096);
	}
}
