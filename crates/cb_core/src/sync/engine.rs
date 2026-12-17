//! SpaceKey convergence, Per-Origin Version Vector reads and OpLog batch
//! transport (核心文档 §4.3.4 / §4.8.4). Every function runs inside the caller's
//! transaction and never performs file or network I/O.

use std::collections::HashMap;

use rusqlite::{params, OptionalExtension, Transaction};

use crate::api::error::CoreError;
use crate::domain::remote_apply::{tx_apply_remote_op, RemoteApplyOutcome, RemoteOp};
use crate::identity::space::SpaceKey;
use crate::runtime::budget::MAX_SYNC_BATCH_OPS;
use crate::sync::codec::decode_op_body;
use crate::sync::oplog::{decrypt_oplog_payload, OpAadMeta};
use crate::util::hash::{bytes_to_hex, hex_to_fixed};
use crate::util::hlc::Hlc;

pub use super::space_converge::{
	tx_converge_space_key, tx_list_spaces, tx_load_space_offer, SpaceCompareKey,
	SpaceConvergeOutcome, SpaceOfferInput,
};

const OP_ENTRY_OVERHEAD_BYTES: usize = 96;
const BLOB_HEX_LEN: usize = 64;

/// One origin's applied watermark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncVectorHead {
	pub origin_id: [u8; 32],
	pub max_seq: u64,
}

/// One encrypted OpLog entry on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncOpEntry {
	pub origin_id: [u8; 32],
	pub seq: u64,
	pub hlc_ts_ms: i64,
	pub hlc_counter: u32,
	pub ciphertext: Vec<u8>,
}

/// Result of applying one `OpLogBatch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchApplyOutcome {
	Applied {
		heads: Vec<SyncVectorHead>,
		applied_count: u32,
		outcomes: Vec<RemoteApplyOutcome>,
	},
	Gap {
		heads: Vec<SyncVectorHead>,
	},
	DecryptFailed {
		heads: Vec<SyncVectorHead>,
	},
	ApplyFailed {
		heads: Vec<SyncVectorHead>,
		reason: String,
	},
}

/// Per-origin applied watermarks (`max_origin_seq > 0`), sorted by origin id.
pub fn tx_load_oplog_vector(
	tx: &Transaction<'_>,
	space_id: &str,
) -> Result<Vec<SyncVectorHead>, CoreError> {
	let mut stmt = tx
		.prepare("SELECT origin_device_id, max_origin_seq FROM sync_watermarks WHERE space_id = ?1 AND max_origin_seq > 0 ORDER BY origin_device_id ASC")
		.map_err(|e| db_error("prepare oplog vector", e))?;
	let rows = stmt
		.query_map(params![space_id], |row| {
			Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
		})
		.map_err(|e| db_error("query oplog vector", e))?;
	let mut heads = Vec::new();
	for row in rows {
		let (origin, max_seq) = row.map_err(|e| db_error("read watermark", e))?;
		heads.push(SyncVectorHead {
			origin_id: hex_to_fixed::<32>(&origin)?,
			max_seq: u64::try_from(max_seq)
				.map_err(|_| corrupt("sync_watermarks.max_origin_seq is negative"))?,
		});
	}
	heads.sort_by_key(|left| left.origin_id);
	Ok(heads)
}

/// Collect the strictly contiguous ops each origin has beyond `remote_heads`,
/// copying `payload_blob` verbatim (zero re-encryption), bounded by `max_ops`
/// (capped at 128) and `max_bytes`.
pub fn tx_read_missing_oplog_batch(
	tx: &Transaction<'_>,
	space_id: &str,
	remote_heads: &[SyncVectorHead],
	max_ops: usize,
	max_bytes: usize,
) -> Result<Vec<SyncOpEntry>, CoreError> {
	let op_limit = max_ops.min(MAX_SYNC_BATCH_OPS);
	if op_limit == 0 || max_bytes == 0 {
		return Ok(Vec::new());
	}
	let mut remote: HashMap<[u8; 32], u64> = HashMap::new();
	for head in remote_heads {
		let current = remote.entry(head.origin_id).or_insert(0);
		if head.max_seq > *current {
			*current = head.max_seq;
		}
	}
	let mut stmt = tx
		.prepare("SELECT origin_device_id, origin_seq, hlc_ts_ms, hlc_counter, payload_blob FROM oplog WHERE space_id = ?1 ORDER BY origin_device_id ASC, origin_seq ASC")
		.map_err(|e| db_error("prepare missing oplog batch", e))?;
	let rows = stmt
		.query_map(params![space_id], |row| {
			Ok((
				row.get::<_, String>(0)?,
				row.get::<_, i64>(1)?,
				row.get::<_, i64>(2)?,
				row.get::<_, i64>(3)?,
				row.get::<_, Vec<u8>>(4)?,
			))
		})
		.map_err(|e| db_error("query missing oplog batch", e))?;
	let mut current_origin: Option<String> = None;
	let mut current_origin_id = [0u8; 32];
	let mut next_seq = 0u64;
	let mut batch = Vec::new();
	let mut bytes = 0usize;
	for row in rows {
		let (origin, origin_seq, hlc_ts_ms, hlc_counter, payload) =
			row.map_err(|e| db_error("read oplog batch row", e))?;
		if current_origin.as_deref() != Some(origin.as_str()) {
			let origin_id = hex_to_fixed::<32>(&origin)?;
			next_seq = remote
				.get(&origin_id)
				.copied()
				.unwrap_or(0)
				.saturating_add(1);
			current_origin_id = origin_id;
			current_origin = Some(origin);
		}
		let seq = u64::try_from(origin_seq).map_err(|_| corrupt("oplog.origin_seq is negative"))?;
		if seq != next_seq {
			continue;
		}
		let counter =
			u32::try_from(hlc_counter).map_err(|_| corrupt("oplog.hlc_counter is out of range"))?;
		if batch.len() >= op_limit {
			break;
		}
		let cost = OP_ENTRY_OVERHEAD_BYTES.saturating_add(payload.len());
		if !batch.is_empty() && bytes.saturating_add(cost) > max_bytes {
			break;
		}
		bytes = bytes.saturating_add(cost);
		batch.push(SyncOpEntry {
			origin_id: current_origin_id,
			seq,
			hlc_ts_ms,
			hlc_counter: counter,
			ciphertext: payload,
		});
		next_seq = next_seq.saturating_add(1);
	}
	Ok(batch)
}

/// Apply an incoming `OpLogBatch` atomically. Duplicates are skipped
/// idempotently; a sequence gap or bad ciphertext returns before any write.
pub fn tx_apply_oplog_batch(
	tx: &Transaction<'_>,
	space_id: &str,
	space_key: &SpaceKey,
	ops: &[SyncOpEntry],
	now_ms: i64,
) -> Result<BatchApplyOutcome, CoreError> {
	let heads_before = tx_load_oplog_vector(tx, space_id)?;
	let mut heads: HashMap<[u8; 32], u64> = heads_before
		.iter()
		.map(|head| (head.origin_id, head.max_seq))
		.collect();
	let key_id = space_key.key_id();
	let mut plans = Vec::with_capacity(ops.len());
	for op in ops {
		let applied = heads.get(&op.origin_id).copied().unwrap_or(0);
		if op.seq <= applied {
			plans.push(BatchOpPlan::Duplicate);
			continue;
		}
		if op.seq > applied.saturating_add(1) {
			return Ok(BatchApplyOutcome::Gap {
				heads: heads_before,
			});
		}
		let origin_hex = bytes_to_hex(&op.origin_id);
		let hlc = Hlc::new(op.hlc_ts_ms, op.hlc_counter);
		let meta = OpAadMeta {
			space_id,
			space_key_id: key_id,
			origin_device_id: &origin_hex,
			origin_seq: op.seq,
			hlc,
		};
		let plaintext = match decrypt_oplog_payload(space_key, &meta, &op.ciphertext) {
			Ok(plaintext) => plaintext,
			Err(_) => {
				return Ok(BatchApplyOutcome::DecryptFailed {
					heads: heads_before,
				})
			}
		};
		let envelope = match decode_op_body(&plaintext) {
			Ok(envelope) => envelope,
			Err(error) => {
				return Ok(BatchApplyOutcome::ApplyFailed {
					heads: heads_before,
					reason: format!("oplog batch op body rejected: {error}"),
				})
			}
		};
		heads.insert(op.origin_id, op.seq);
		plans.push(BatchOpPlan::Apply {
			origin_hex,
			seq: op.seq,
			hlc,
			entity_type: envelope.entity_type,
			entity_id: envelope.entity_id,
			ciphertext: op.ciphertext.clone(),
		});
	}
	tx.execute_batch("SAVEPOINT cb_apply_oplog_batch")
		.map_err(|e| db_error("begin oplog batch savepoint", e))?;
	let mut outcomes = Vec::with_capacity(plans.len());
	let mut applied_count = 0u32;
	for plan in &plans {
		let BatchOpPlan::Apply {
			origin_hex,
			seq,
			hlc,
			entity_type,
			entity_id,
			ciphertext,
		} = plan
		else {
			outcomes.push(RemoteApplyOutcome {
				applied: false,
				duplicate: true,
			});
			continue;
		};
		let remote = RemoteOp {
			space_id,
			space_key,
			origin_device_id: origin_hex.as_str(),
			origin_seq: *seq,
			entity_type: entity_type.as_str(),
			entity_id: entity_id.as_str(),
			hlc: *hlc,
			payload_blob: ciphertext.as_slice(),
			now_ms,
		};
		match tx_apply_remote_op(tx, &remote) {
			Ok(outcome) => {
				if outcome.applied {
					applied_count = applied_count.saturating_add(1);
				}
				outcomes.push(outcome);
			}
			Err(error) => {
				tx.execute_batch("ROLLBACK TO cb_apply_oplog_batch; RELEASE cb_apply_oplog_batch")
					.map_err(|rollback| db_error("rollback oplog batch savepoint", rollback))?;
				let heads = tx_load_oplog_vector(tx, space_id)?;
				return Ok(BatchApplyOutcome::ApplyFailed {
					heads,
					reason: format!("oplog apply failed: {error}"),
				});
			}
		}
	}
	tx.execute_batch("RELEASE cb_apply_oplog_batch")
		.map_err(|e| db_error("release oplog batch savepoint", e))?;
	Ok(BatchApplyOutcome::Applied {
		heads: tx_load_oplog_vector(tx, space_id)?,
		applied_count,
		outcomes,
	})
}

/// Authorize a clipboard `BlobRequest` target: a live item must still
/// reference `blake3_hex` through one of its representations (§3.5.2).
pub fn tx_is_clipboard_blob_authorized(
	tx: &Transaction<'_>,
	item_id: &str,
	blake3_hex: &str,
) -> Result<Option<u64>, CoreError> {
	let size: Option<i64> = tx
		.query_row(
			"SELECT ir.size_bytes FROM clipboard_items AS ci JOIN item_representations AS ir ON ir.item_id = ci.item_id WHERE ci.item_id = ?1 AND ci.is_deleted = 0 AND ir.blake3_hex = ?2 LIMIT 1",
			params![item_id, blake3_hex],
			|row| row.get(0),
		)
		.optional()
		.map_err(|e| db_error("authorize clipboard blob", e))?;
	match size {
		Some(size) => {
			Ok(Some(u64::try_from(size).map_err(|_| {
				corrupt("item_representations.size_bytes is negative")
			})?))
		}
		None => Ok(None),
	}
}

/// After a `cb/blob/1` lazy fetch is verified and written to CAS, mark the row
/// `complete`/`durable`, normalize `ref_count`/`pending_gc`, and return every
/// referencing `(item_id, rep_index)`.
pub fn tx_mark_representation_blob_ready(
	tx: &Transaction<'_>,
	blake3_hex: &str,
	size_bytes: u64,
	now_ms: i64,
) -> Result<Vec<(String, u32)>, CoreError> {
	validate_blob_hash(blake3_hex)?;
	let references = load_blob_references(tx, blake3_hex)?;
	let ref_count = i64::try_from(references.len()).map_err(|_| CoreError::Internal {
		reason: "blob reference count overflow".to_owned(),
	})?;
	let pending_gc = if references.is_empty() { 1i64 } else { 0i64 };
	let size_i64 = i64::try_from(size_bytes).map_err(|_| CoreError::TooLarge {
		limit_bytes: i64::MAX as u64,
		actual_bytes: size_bytes,
	})?;
	tx.execute(
		"INSERT INTO blobs (blake3_hex, size_bytes, origin, state, durable, ref_count, pending_gc, last_access_ms, created_ms, verified_groups) VALUES (?1, ?2, 'remote_cache', 'complete', 1, ?3, ?4, ?5, ?5, NULL) ON CONFLICT(blake3_hex) DO UPDATE SET size_bytes = excluded.size_bytes, state = 'complete', durable = 1, ref_count = excluded.ref_count, pending_gc = excluded.pending_gc, last_access_ms = excluded.last_access_ms, verified_groups = NULL",
		params![blake3_hex, size_i64, ref_count, pending_gc, now_ms],
	)
	.map_err(|e| db_error("mark representation blob ready", e))?;
	Ok(references)
}

// ---------------------------------------------------------------------------

enum BatchOpPlan {
	Duplicate,
	Apply {
		origin_hex: String,
		seq: u64,
		hlc: Hlc,
		entity_type: String,
		entity_id: String,
		ciphertext: Vec<u8>,
	},
}

fn load_blob_references(
	tx: &Transaction<'_>,
	blake3_hex: &str,
) -> Result<Vec<(String, u32)>, CoreError> {
	let mut stmt = tx
		.prepare("SELECT item_id, rep_index FROM item_representations WHERE blake3_hex = ?1 ORDER BY item_id ASC, rep_index ASC")
		.map_err(|e| db_error("prepare blob references", e))?;
	let rows = stmt
		.query_map(params![blake3_hex], |row| {
			Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
		})
		.map_err(|e| db_error("query blob references", e))?;
	let mut references = Vec::new();
	for row in rows {
		let (item_id, rep_index) = row.map_err(|e| db_error("read blob reference", e))?;
		let rep_index = u32::try_from(rep_index)
			.map_err(|_| corrupt("item_representations.rep_index is negative"))?;
		references.push((item_id, rep_index));
	}
	Ok(references)
}

fn validate_blob_hash(blake3_hex: &str) -> Result<(), CoreError> {
	let bytes = blake3_hex.as_bytes();
	let valid = bytes.len() == BLOB_HEX_LEN
		&& bytes
			.iter()
			.all(|byte| matches!(*byte, b'0'..=b'9' | b'a'..=b'f'));
	if valid {
		Ok(())
	} else {
		Err(CoreError::InvalidArgument {
			reason: "blake3_hex must be 64 lowercase hex characters".to_owned(),
		})
	}
}

fn corrupt(reason: impl Into<String>) -> CoreError {
	CoreError::CorruptData {
		reason: reason.into(),
	}
}

fn db_error(context: &str, error: rusqlite::Error) -> CoreError {
	CoreError::Internal {
		reason: format!("state.db {context}: {error}"),
	}
}
