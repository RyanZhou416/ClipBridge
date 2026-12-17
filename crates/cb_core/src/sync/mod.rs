//! Synchronization core: canonical CBOR op payloads, SpaceKey-encrypted OpLog
//! envelopes, and deterministic merge decisions (§4.8).

pub mod codec;
pub mod engine;
pub mod merge;
pub mod oplog;
pub mod space_converge;

pub use codec::{
	canonical_map, decode_op_body, encode_op_body, ItemUpsertBody, OpBody, OpBodyEnvelope, OpRep,
	ENTITY_ITEM_DELETE, ENTITY_ITEM_PIN, ENTITY_ITEM_UPSERT, OP_BODY_VERSION,
};
pub use merge::{check_origin_seq, lww_wins, tombstone_purge_cutoff_ms, SeqDecision};
pub use oplog::{
	build_oplog_aad, decrypt_oplog_payload, encrypt_oplog_payload, format_op_id,
	rewrap_oplog_payload, OpAadMeta, OPLOG_ENVELOPE_VERSION, OPLOG_MIN_ENVELOPE_LEN,
};
