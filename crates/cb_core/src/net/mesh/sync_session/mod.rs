//! SpaceKey convergence (`space`) and OpLog batch sync (`oplog`) helpers for one
//! trusted control session (§3.4.4, §3.4.8).

mod oplog;
mod space;

pub(crate) use oplog::{handle_oplog_ack, handle_oplog_batch, handle_oplog_vector};
pub(crate) use space::{
	handle_space_key_ack, handle_space_key_offer, on_trusted, push_local_change, tick_offer,
};

use crate::net::protocol::wire::{WireOpEntry, WireVectorHead};
use crate::sync::engine::{SyncOpEntry, SyncVectorHead};

const SYNC_BATCH_BYTES: usize = 220 * 1024;

fn to_wire_heads(heads: &[SyncVectorHead]) -> Vec<WireVectorHead> {
	heads
		.iter()
		.map(|head| WireVectorHead {
			origin_id: head.origin_id,
			max_seq: head.max_seq,
		})
		.collect()
}

fn to_sync_heads(heads: &[WireVectorHead]) -> Vec<SyncVectorHead> {
	heads
		.iter()
		.map(|head| SyncVectorHead {
			origin_id: head.origin_id,
			max_seq: head.max_seq,
		})
		.collect()
}

fn to_sync_ops(ops: Vec<WireOpEntry>) -> Vec<SyncOpEntry> {
	ops.into_iter()
		.map(|op| SyncOpEntry {
			origin_id: op.origin_id,
			seq: op.seq,
			hlc_ts_ms: op.hlc_ts_ms,
			hlc_counter: op.hlc_counter,
			ciphertext: op.ciphertext,
		})
		.collect()
}

fn to_wire_ops(ops: Vec<SyncOpEntry>) -> Vec<WireOpEntry> {
	ops.into_iter()
		.map(|op| WireOpEntry {
			origin_id: op.origin_id,
			seq: op.seq,
			hlc_ts_ms: op.hlc_ts_ms,
			hlc_counter: op.hlc_counter,
			ciphertext: op.ciphertext,
		})
		.collect()
}
