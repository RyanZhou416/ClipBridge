//! Canonical CBOR encoding for OpLog payloads (§4.8.3).
//!
//! This is the single canonical CBOR entry point. Maps are sorted by the
//! deterministic encoding order of their text keys (shorter keys first, then
//! bytewise), so any key set has exactly one byte representation.

use ciborium::value::Integer;
use ciborium::Value;

use crate::api::error::CoreError;
use crate::api::ItemKind;
use crate::runtime::budget::{MAX_OP_PAYLOAD_BYTES, PREVIEW_TEXT_MAX_BYTES, SEARCH_TEXT_MAX_BYTES};
use crate::util::hash::Blake3Hash;
use crate::util::path::validate_rel_name;

pub const OP_BODY_VERSION: u64 = 1;
pub const ENTITY_ITEM_UPSERT: &str = "item_upsert";
pub const ENTITY_ITEM_PIN: &str = "item_pin";
pub const ENTITY_ITEM_DELETE: &str = "item_delete";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpRep {
	pub rep_index: u32,
	pub mime: String,
	pub rel_name: Option<String>,
	pub blake3_hex: String,
	pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemUpsertBody {
	pub kind: ItemKind,
	pub sort_ts_ms: i64,
	pub total_bytes: u64,
	pub preview_text: Option<String>,
	pub search_text: Option<String>,
	pub representations: Vec<OpRep>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpBody {
	ItemUpsert(ItemUpsertBody),
	ItemPin {
		pinned: bool,
	},
	ItemDelete,
	/// An unknown `entity_type` (for example a future `blob_key`); the whole
	/// original CBOR payload is preserved verbatim and never discarded.
	Unknown {
		entity_type: String,
		raw_cbor: Vec<u8>,
	},
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpBodyEnvelope {
	pub entity_type: String,
	pub entity_id: String,
	pub body: OpBody,
}

/// Build a deterministic CBOR map from text-keyed entries.
pub fn canonical_map(mut entries: Vec<(&str, Value)>) -> Value {
	entries.sort_by(|left, right| {
		(left.0.len(), left.0.as_bytes()).cmp(&(right.0.len(), right.0.as_bytes()))
	});
	Value::Map(
		entries
			.into_iter()
			.map(|(key, value)| (Value::Text(key.to_owned()), value))
			.collect(),
	)
}

pub fn encode_op_body(envelope: &OpBodyEnvelope) -> Result<Vec<u8>, CoreError> {
	match &envelope.body {
		OpBody::ItemUpsert(body) if envelope.entity_type == ENTITY_ITEM_UPSERT => {
			let body =
				encode_upsert_body(body).map_err(|reason| CoreError::InvalidArgument { reason })?;
			encode_envelope(envelope, body)
		}
		OpBody::ItemPin { pinned } if envelope.entity_type == ENTITY_ITEM_PIN => encode_envelope(
			envelope,
			canonical_map(vec![("pinned", Value::Bool(*pinned))]),
		),
		OpBody::ItemDelete if envelope.entity_type == ENTITY_ITEM_DELETE => {
			encode_envelope(envelope, Value::Map(Vec::new()))
		}
		OpBody::Unknown { raw_cbor, .. } if !is_known_entity_type(&envelope.entity_type) => {
			ensure_size(raw_cbor)?;
			Ok(raw_cbor.clone())
		}
		_ => Err(invalid("entity_type does not match the op body")),
	}
}

pub fn decode_op_body(bytes: &[u8]) -> Result<OpBodyEnvelope, CoreError> {
	if bytes.len() > MAX_OP_PAYLOAD_BYTES {
		return Err(too_large(bytes.len()));
	}
	let mut remaining: &[u8] = bytes;
	let value: Value = ciborium::de::from_reader(&mut remaining)
		.map_err(|_| corrupt("op body is not valid CBOR"))?;
	if !remaining.is_empty() {
		return Err(corrupt("op body has trailing bytes"));
	}
	let entries = match value {
		Value::Map(entries) => entries,
		_ => return Err(corrupt("op body must be a map")),
	};
	let version = int_field::<u64>(&entries, "v")?;
	if version != OP_BODY_VERSION {
		return Err(CoreError::VersionIncompatible {
			reason: format!("op body version {version} is not supported"),
		});
	}
	let entity_type = text_field(&entries, "entity_type")?;
	let entity_id = text_field(&entries, "entity_id")?;
	let body_value = field(&entries, "body").ok_or_else(|| corrupt("missing field body"))?;
	let body = if is_known_entity_type(&entity_type) {
		decode_known_body(&entity_type, body_value)?
	} else {
		OpBody::Unknown {
			entity_type: entity_type.clone(),
			raw_cbor: bytes.to_vec(),
		}
	};
	Ok(OpBodyEnvelope {
		entity_type,
		entity_id,
		body,
	})
}

fn is_known_entity_type(entity_type: &str) -> bool {
	matches!(
		entity_type,
		ENTITY_ITEM_UPSERT | ENTITY_ITEM_PIN | ENTITY_ITEM_DELETE
	)
}

fn encode_envelope(envelope: &OpBodyEnvelope, body: Value) -> Result<Vec<u8>, CoreError> {
	let value = canonical_map(vec![
		("v", Value::from(OP_BODY_VERSION)),
		("entity_type", Value::Text(envelope.entity_type.clone())),
		("entity_id", Value::Text(envelope.entity_id.clone())),
		("body", body),
	]);
	let bytes = encode_value(&value)?;
	ensure_size(&bytes)?;
	Ok(bytes)
}

fn encode_upsert_body(body: &ItemUpsertBody) -> Result<Value, String> {
	validate_upsert(body)?;
	let representations = body
		.representations
		.iter()
		.map(|rep| {
			canonical_map(vec![
				("rep_index", Value::from(rep.rep_index)),
				("mime", Value::Text(rep.mime.clone())),
				("rel_name", optional_text(&rep.rel_name)),
				("blake3_hex", Value::Text(rep.blake3_hex.clone())),
				("size_bytes", Value::from(rep.size_bytes)),
			])
		})
		.collect();
	Ok(canonical_map(vec![
		("kind", Value::Text(body.kind.as_str().to_owned())),
		("sort_ts_ms", Value::from(body.sort_ts_ms)),
		("total_bytes", Value::from(body.total_bytes)),
		("preview_text", optional_text(&body.preview_text)),
		("search_text", optional_text(&body.search_text)),
		("representations", Value::Array(representations)),
	]))
}

fn validate_upsert(body: &ItemUpsertBody) -> Result<(), String> {
	let limited = [
		(&body.preview_text, PREVIEW_TEXT_MAX_BYTES, "preview_text"),
		(&body.search_text, SEARCH_TEXT_MAX_BYTES, "search_text"),
	];
	for (value, limit, name) in limited {
		if value.as_ref().is_some_and(|text| text.len() > limit) {
			return Err(format!("{name} exceeds {limit} UTF-8 bytes"));
		}
	}
	for (index, rep) in body.representations.iter().enumerate() {
		let expected = u32::try_from(index).map_err(|_| "too many representations".to_owned())?;
		if rep.rep_index != expected {
			return Err(format!(
				"representation {index} must have rep_index {expected}, got {}",
				rep.rep_index
			));
		}
		match (&body.kind, &rep.rel_name) {
			(ItemKind::FileList, Some(name)) => {
				validate_rel_name(name).map_err(|error| format!("invalid rel_name: {error}"))?;
			}
			(ItemKind::FileList, None) => {
				return Err("file_list representation requires rel_name".to_owned());
			}
			(_, Some(_)) => return Err("rel_name is only allowed for file_list".to_owned()),
			(_, None) => {}
		}
		Blake3Hash::from_hex(&rep.blake3_hex)
			.map_err(|error| format!("invalid blake3_hex: {error}"))?;
	}
	Ok(())
}

fn decode_known_body(entity_type: &str, value: &Value) -> Result<OpBody, CoreError> {
	let entries = as_map(value, "op body body")?;
	match entity_type {
		ENTITY_ITEM_UPSERT => Ok(OpBody::ItemUpsert(decode_upsert_body(entries)?)),
		ENTITY_ITEM_PIN => {
			let pinned = match field(entries, "pinned") {
				Some(Value::Bool(pinned)) => *pinned,
				Some(_) => return Err(corrupt("item_pin pinned must be a bool")),
				None => return Err(corrupt("item_pin body is missing pinned")),
			};
			Ok(OpBody::ItemPin { pinned })
		}
		ENTITY_ITEM_DELETE => Ok(OpBody::ItemDelete),
		_ => Err(corrupt("unknown entity type in known body decoder")),
	}
}

fn decode_upsert_body(entries: &[(Value, Value)]) -> Result<ItemUpsertBody, CoreError> {
	let raw_kind = text_field(entries, "kind")?;
	let kind = ItemKind::parse(&raw_kind)
		.ok_or_else(|| corrupt(format!("unknown item kind {raw_kind}")))?;
	let representations = match field(entries, "representations") {
		Some(Value::Array(items)) => {
			let mut reps = Vec::with_capacity(items.len());
			for item in items {
				let rep_entries = as_map(item, "representation")?;
				reps.push(OpRep {
					rep_index: int_field::<u32>(rep_entries, "rep_index")?,
					mime: text_field(rep_entries, "mime")?,
					rel_name: nullable_text_field(rep_entries, "rel_name")?,
					blake3_hex: text_field(rep_entries, "blake3_hex")?,
					size_bytes: int_field::<u64>(rep_entries, "size_bytes")?,
				});
			}
			reps
		}
		Some(_) => return Err(corrupt("representations must be an array")),
		None => return Err(corrupt("missing field representations")),
	};
	let body = ItemUpsertBody {
		kind,
		sort_ts_ms: int_field::<i64>(entries, "sort_ts_ms")?,
		total_bytes: int_field::<u64>(entries, "total_bytes")?,
		preview_text: nullable_text_field(entries, "preview_text")?,
		search_text: nullable_text_field(entries, "search_text")?,
		representations,
	};
	validate_upsert(&body).map_err(|reason| CoreError::CorruptData { reason })?;
	Ok(body)
}

fn field<'a>(entries: &'a [(Value, Value)], key: &str) -> Option<&'a Value> {
	entries
		.iter()
		.find_map(|(candidate, value)| (candidate.as_text() == Some(key)).then_some(value))
}

fn as_map<'a>(value: &'a Value, what: &str) -> Result<&'a [(Value, Value)], CoreError> {
	match value {
		Value::Map(entries) => Ok(entries.as_slice()),
		_ => Err(corrupt(format!("{what} must be a map"))),
	}
}

fn text_field(entries: &[(Value, Value)], key: &str) -> Result<String, CoreError> {
	match field(entries, key) {
		Some(Value::Text(text)) => Ok(text.clone()),
		Some(_) => Err(corrupt(format!("field {key} must be text"))),
		None => Err(corrupt(format!("missing field {key}"))),
	}
}

fn nullable_text_field(entries: &[(Value, Value)], key: &str) -> Result<Option<String>, CoreError> {
	match field(entries, key) {
		Some(Value::Text(text)) => Ok(Some(text.clone())),
		Some(Value::Null) => Ok(None),
		Some(_) => Err(corrupt(format!("field {key} must be text or null"))),
		None => Err(corrupt(format!("missing field {key}"))),
	}
}

fn int_field<T>(entries: &[(Value, Value)], key: &str) -> Result<T, CoreError>
where
	T: TryFrom<Integer>,
{
	let value = field(entries, key).ok_or_else(|| corrupt(format!("missing field {key}")))?;
	let integer = value
		.as_integer()
		.ok_or_else(|| corrupt(format!("field {key} must be an integer")))?;
	T::try_from(integer).map_err(|_| corrupt(format!("field {key} is out of range")))
}

fn optional_text(value: &Option<String>) -> Value {
	value
		.as_ref()
		.map_or(Value::Null, |text| Value::Text(text.clone()))
}

fn encode_value(value: &Value) -> Result<Vec<u8>, CoreError> {
	let mut out = Vec::new();
	ciborium::ser::into_writer(value, &mut out).map_err(|_| CoreError::Internal {
		reason: "canonical CBOR encoding failed".to_owned(),
	})?;
	Ok(out)
}

fn ensure_size(bytes: &[u8]) -> Result<(), CoreError> {
	if bytes.len() > MAX_OP_PAYLOAD_BYTES {
		return Err(too_large(bytes.len()));
	}
	Ok(())
}

fn too_large(actual: usize) -> CoreError {
	CoreError::TooLarge {
		limit_bytes: MAX_OP_PAYLOAD_BYTES as u64,
		actual_bytes: actual as u64,
	}
}

fn invalid(reason: impl Into<String>) -> CoreError {
	CoreError::InvalidArgument {
		reason: reason.into(),
	}
}

fn corrupt(reason: impl Into<String>) -> CoreError {
	CoreError::CorruptData {
		reason: reason.into(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn upsert_body() -> ItemUpsertBody {
		ItemUpsertBody {
			kind: ItemKind::Text,
			sort_ts_ms: 1_700_000_000_123,
			total_bytes: 7,
			preview_text: Some("hello".to_owned()),
			search_text: None,
			representations: vec![OpRep {
				rep_index: 0,
				mime: "text/plain".to_owned(),
				rel_name: None,
				blake3_hex: Blake3Hash::from_bytes([0xab; 32]).to_hex(),
				size_bytes: 7,
			}],
		}
	}

	fn envelope(body: OpBody) -> OpBodyEnvelope {
		let entity_type = match &body {
			OpBody::ItemUpsert(_) => ENTITY_ITEM_UPSERT,
			OpBody::ItemPin { .. } => ENTITY_ITEM_PIN,
			OpBody::ItemDelete => ENTITY_ITEM_DELETE,
			OpBody::Unknown { entity_type, .. } => entity_type.as_str(),
		};
		let entity_type = entity_type.to_owned();
		OpBodyEnvelope {
			entity_type,
			entity_id: "item-1".to_owned(),
			body,
		}
	}

	fn upsert_envelope(body: ItemUpsertBody) -> OpBodyEnvelope {
		envelope(OpBody::ItemUpsert(body))
	}

	fn raw_op_body(version: u64, entity_type: &str, body: Value) -> Vec<u8> {
		encode_value(&canonical_map(vec![
			("v", Value::from(version)),
			("entity_type", Value::Text(entity_type.to_owned())),
			("entity_id", Value::Text("item-1".to_owned())),
			("body", body),
		]))
		.expect("encode raw op body")
	}

	fn assert_invalid_with(mutate: impl FnOnce(&mut ItemUpsertBody)) {
		let mut body = upsert_body();
		mutate(&mut body);
		let result = encode_op_body(&upsert_envelope(body));
		assert!(matches!(result, Err(CoreError::InvalidArgument { .. })));
	}

	#[test]
	fn canonical_map_orders_keys_and_is_byte_stable() {
		let value = canonical_map(vec![
			("zz", Value::from(1u64)),
			("aa", Value::from(2u64)),
			("b", Value::from(3u64)),
		]);
		let bytes = encode_value(&value).expect("encode canonical map");
		assert_eq!(
			bytes,
			vec![0xa3, 0x61, b'b', 0x03, 0x62, b'a', b'a', 0x02, 0x62, b'z', b'z', 0x01]
		);
		let pin = encode_op_body(&envelope(OpBody::ItemPin { pinned: true })).expect("encode pin");
		assert_eq!(&pin[..4], &[0xa4u8, 0x61, b'v', 0x01][..]);
		assert_eq!(&pin[4..9], &b"\x64body"[..]);
	}

	#[test]
	fn known_bodies_round_trip_and_encode_deterministically() {
		let mut file_list = upsert_body();
		file_list.kind = ItemKind::FileList;
		file_list.representations[0].rel_name = Some("dir/file.txt".to_owned());
		let cases = vec![
			upsert_envelope(upsert_body()),
			upsert_envelope(file_list),
			envelope(OpBody::ItemPin { pinned: true }),
			envelope(OpBody::ItemDelete),
		];
		for case in cases {
			let first = encode_op_body(&case).expect("encode");
			let second = encode_op_body(&case).expect("encode again");
			assert_eq!(first, second, "canonical encoding must be deterministic");
			assert_eq!(decode_op_body(&first).expect("decode"), case);
		}
	}

	#[test]
	fn invalid_upserts_are_rejected() {
		assert_invalid_with(|body| body.kind = ItemKind::FileList);
		assert_invalid_with(|body| {
			body.representations[0].rel_name = Some("file.txt".to_owned());
		});
		assert_invalid_with(|body| {
			body.kind = ItemKind::FileList;
			body.representations[0].rel_name = Some("../escape".to_owned());
		});
		assert_invalid_with(|body| body.representations[0].rep_index = 1);
		assert_invalid_with(|body| body.representations[0].blake3_hex = "not-a-hash".to_owned());
		assert_invalid_with(|body| {
			body.preview_text = Some("x".repeat(PREVIEW_TEXT_MAX_BYTES + 1));
		});
		assert_invalid_with(|body| {
			body.search_text = Some("x".repeat(SEARCH_TEXT_MAX_BYTES + 1));
		});
	}

	#[test]
	fn oversized_bodies_are_rejected() {
		let mut huge = upsert_body();
		huge.representations[0].mime = "x".repeat(MAX_OP_PAYLOAD_BYTES);
		let error = encode_op_body(&upsert_envelope(huge)).expect_err("oversized upsert");
		assert!(matches!(
			error,
			CoreError::TooLarge { limit_bytes, .. } if limit_bytes == MAX_OP_PAYLOAD_BYTES as u64
		));
		let unknown = envelope(OpBody::Unknown {
			entity_type: "blob_key".to_owned(),
			raw_cbor: vec![0u8; MAX_OP_PAYLOAD_BYTES + 1],
		});
		assert!(matches!(
			encode_op_body(&unknown),
			Err(CoreError::TooLarge { .. })
		));
		let oversized = vec![0u8; MAX_OP_PAYLOAD_BYTES + 1];
		assert!(matches!(
			decode_op_body(&oversized),
			Err(CoreError::TooLarge { .. })
		));
	}

	#[test]
	fn unknown_entity_type_is_preserved_verbatim() {
		let raw = raw_op_body(
			OP_BODY_VERSION,
			"blob_key",
			canonical_map(vec![("key", Value::Bytes(vec![1, 2, 3]))]),
		);
		let decoded = decode_op_body(&raw).expect("decode unknown body");
		assert_eq!(decoded.entity_type, "blob_key");
		let expected = OpBody::Unknown {
			entity_type: "blob_key".to_owned(),
			raw_cbor: raw.clone(),
		};
		assert_eq!(decoded.body, expected);
		assert_eq!(encode_op_body(&decoded).expect("re-encode unknown"), raw);
	}

	#[test]
	fn unknown_fields_are_ignored_for_forward_compatibility() {
		let raw = encode_value(&canonical_map(vec![
			("v", Value::from(OP_BODY_VERSION)),
			("entity_type", Value::Text(ENTITY_ITEM_PIN.to_owned())),
			("entity_id", Value::Text("item-9".to_owned())),
			(
				"body",
				canonical_map(vec![
					("pinned", Value::Bool(true)),
					("future", Value::from(7u64)),
				]),
			),
			("extra", Value::Text("ignored".to_owned())),
		]))
		.expect("encode forward-compatible body");
		let decoded = decode_op_body(&raw).expect("decode forward-compatible body");
		assert_eq!(decoded.entity_id, "item-9");
		assert_eq!(decoded.body, OpBody::ItemPin { pinned: true });
	}

	#[test]
	fn unsupported_version_and_malformed_bodies_are_rejected() {
		let v2 = raw_op_body(2, ENTITY_ITEM_DELETE, Value::Map(Vec::new()));
		let error = decode_op_body(&v2).expect_err("v2 must be rejected");
		assert!(matches!(error, CoreError::VersionIncompatible { .. }));
		let bad_pin = raw_op_body(
			OP_BODY_VERSION,
			ENTITY_ITEM_PIN,
			canonical_map(vec![("pinned", Value::from(1u64))]),
		);
		assert!(matches!(
			decode_op_body(&bad_pin),
			Err(CoreError::CorruptData { .. })
		));
		let mut trailing = encode_op_body(&envelope(OpBody::ItemDelete)).expect("encode delete");
		trailing.push(0x00);
		assert!(matches!(
			decode_op_body(&trailing),
			Err(CoreError::CorruptData { .. })
		));
		assert!(matches!(
			decode_op_body(&[0xff]),
			Err(CoreError::CorruptData { .. })
		));
	}
}
