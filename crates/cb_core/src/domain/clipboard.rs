//! Pure clipboard admission validation and normalization (§4.7.6).
//!
//! No SQL and no file I/O live here, so the rules are directly unit-testable
//! and shared by local ingest and remote merge paths.

use unicode_normalization::UnicodeNormalization;

use crate::api::clipboard_types::{ClipboardMeta, ItemKind, LocalRepresentation};
use crate::api::error::CoreError;
use crate::policy::types::ProfilePolicy;
use crate::runtime::budget::{PREVIEW_TEXT_MAX_BYTES, SEARCH_TEXT_MAX_BYTES};
use crate::sync::codec::ItemUpsertBody;
use crate::util::hash::Blake3Hash;
use crate::util::path::validate_rel_name;

const MAX_NON_FILELIST_REPS: usize = 32;
const MAX_MIME_BYTES: usize = 128;
const MAX_REL_NAME_BYTES: usize = 255;

/// Result of [`validate_clipboard_meta`]: the canonicalized representation set
/// and derived display/search fields ready for a single write transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedIngest {
	pub kind: ItemKind,
	pub representations: Vec<LocalRepresentation>,
	pub total_bytes: u64,
	pub over_soft_limit: bool,
	pub preview_text: Option<String>,
	pub search_text: Option<String>,
}

/// Apply the capture gate, structural rules, path/hash gates, byte limits and
/// display/search truncation to a local clipboard ingest request.
pub fn validate_clipboard_meta(
	meta: ClipboardMeta,
	policy: &ProfilePolicy,
) -> Result<ValidatedIngest, CoreError> {
	if !policy.capture.enabled {
		return Err(CoreError::PolicyDenied {
			reason: "clipboard capture is disabled by policy".to_owned(),
		});
	}
	let ClipboardMeta {
		kind,
		representations: raw_representations,
		preview_text,
		search_text,
		acknowledge_over_soft,
	} = meta;
	let count = raw_representations.len();
	if count == 0 {
		return Err(invalid_argument(
			"clipboard item requires at least one representation",
		));
	}
	if kind == ItemKind::FileList {
		if count > policy.capture.max_files_per_list as usize {
			return Err(CoreError::PolicyDenied {
				reason: format!(
					"file_list has {count} entries; policy allows at most {}",
					policy.capture.max_files_per_list
				),
			});
		}
	} else if count > MAX_NON_FILELIST_REPS {
		return Err(invalid_argument(format!(
			"clipboard item has {count} representations; at most {MAX_NON_FILELIST_REPS} are allowed"
		)));
	}

	let mut representations = Vec::with_capacity(count);
	let mut total_bytes: u64 = 0;
	for (index, representation) in raw_representations.into_iter().enumerate() {
		let expected_index = index as u32;
		if representation.rep_index != expected_index {
			return Err(invalid_argument(format!(
				"representation rep_index must be contiguous 0..n-1; expected {expected_index}, got {}",
				representation.rep_index
			)));
		}
		validate_mime(&representation.mime)?;
		if Blake3Hash::from_hex(&representation.blake3_hex).is_err() {
			return Err(invalid_argument(format!(
				"representation {expected_index} has an invalid blake3_hex"
			)));
		}
		if representation.ingest_lease_id == 0 {
			return Err(invalid_argument(format!(
				"representation {expected_index} has a zero ingest_lease_id"
			)));
		}
		match (kind, representation.rel_name.as_deref()) {
			(ItemKind::FileList, Some(rel_name)) => {
				if rel_name.len() > MAX_REL_NAME_BYTES {
					return Err(invalid_argument(format!(
						"file_list rel_name exceeds {MAX_REL_NAME_BYTES} bytes"
					)));
				}
				validate_rel_name(rel_name).map_err(|reason| {
					invalid_argument(format!(
						"file_list rel_name is invalid at representation {expected_index}: {reason}"
					))
				})?;
			}
			(ItemKind::FileList, None) => {
				return Err(invalid_argument(format!(
					"file_list representation {expected_index} requires rel_name"
				)));
			}
			(_, Some(_)) => {
				return Err(invalid_argument(format!(
					"representation {expected_index} must not carry rel_name for {}",
					kind.as_str()
				)));
			}
			(_, None) => {}
		}
		total_bytes =
			total_bytes
				.checked_add(representation.size_bytes)
				.ok_or(CoreError::TooLarge {
					limit_bytes: u64::MAX,
					actual_bytes: u64::MAX,
				})?;
		representations.push(representation);
	}

	let (hard_limit, soft_limit) = match kind {
		ItemKind::Text | ItemKind::RichText => {
			(policy.limits.hard_text_bytes, policy.limits.soft_text_bytes)
		}
		ItemKind::Image => (
			policy.limits.hard_image_bytes,
			policy.limits.soft_image_bytes,
		),
		ItemKind::FileList => (
			policy.limits.hard_file_total_bytes,
			policy.limits.soft_file_total_bytes,
		),
	};
	if total_bytes > hard_limit {
		return Err(CoreError::TooLarge {
			limit_bytes: hard_limit,
			actual_bytes: total_bytes,
		});
	}
	let over_soft_limit = soft_limit > 0 && total_bytes > soft_limit;
	if over_soft_limit && !acknowledge_over_soft {
		return Err(CoreError::SoftLimitExceeded {
			limit_bytes: soft_limit,
			actual_bytes: total_bytes,
		});
	}

	let preview_text = preview_text.map(|text| truncate_utf8(&text, PREVIEW_TEXT_MAX_BYTES));
	let search_text = search_text.or_else(|| {
		preview_text
			.clone()
			.or_else(|| derive_search_from_names(kind, &representations))
	});
	let search_text =
		search_text.map(|text| truncate_utf8(&normalize_search_text(&text), SEARCH_TEXT_MAX_BYTES));

	Ok(ValidatedIngest {
		kind,
		representations,
		total_bytes,
		over_soft_limit,
		preview_text,
		search_text,
	})
}

/// Validate the decrypted `item_upsert` body before applying it to the local
/// projection (same structural rules as a local ingest).
pub(crate) fn validate_upsert_body(body: &ItemUpsertBody) -> Result<(), CoreError> {
	if body.representations.is_empty() {
		return Err(corrupt("item_upsert has no representations"));
	}
	if body.kind != ItemKind::FileList && body.representations.len() > MAX_NON_FILELIST_REPS {
		return Err(corrupt(
			"item_upsert has too many non-file_list representations",
		));
	}
	let mut total = 0u64;
	for representation in &body.representations {
		validate_mime(&representation.mime)?;
		if let Some(rel_name) = representation.rel_name.as_deref() {
			if rel_name.len() > MAX_REL_NAME_BYTES {
				return Err(corrupt("item_upsert rel_name exceeds 255 bytes"));
			}
		}
		total = total
			.checked_add(representation.size_bytes)
			.ok_or_else(|| corrupt("item_upsert total_bytes overflow"))?;
	}
	if total != body.total_bytes {
		return Err(corrupt(
			"item_upsert total_bytes does not equal sum of representation sizes",
		));
	}
	Ok(())
}

/// Normalize a display summary or search query: Unicode NFKC, lowercase,
/// fold control characters and whitespace runs to a single space, trim both
/// ends. Ingest and search MUST share this one function (§4.7.6).
pub fn normalize_search_text(raw: &str) -> String {
	let mut out = String::with_capacity(raw.len());
	let mut pending_space = false;
	for character in raw.nfkc() {
		if character.is_control() || character.is_whitespace() {
			pending_space = !out.is_empty();
			continue;
		}
		if pending_space {
			out.push(' ');
			pending_space = false;
		}
		for lower in character.to_lowercase() {
			out.push(lower);
		}
	}
	out
}

fn validate_mime(mime: &str) -> Result<(), CoreError> {
	if mime.is_empty() || mime.len() > MAX_MIME_BYTES {
		return Err(invalid_argument(format!(
			"representation mime must be 1..={MAX_MIME_BYTES} UTF-8 bytes"
		)));
	}
	if mime.chars().any(char::is_control) {
		return Err(invalid_argument(
			"representation mime must not contain control characters",
		));
	}
	Ok(())
}

fn derive_search_from_names(
	kind: ItemKind,
	representations: &[LocalRepresentation],
) -> Option<String> {
	if kind != ItemKind::FileList {
		return None;
	}
	let names: Vec<&str> = representations
		.iter()
		.filter_map(|representation| representation.rel_name.as_deref())
		.collect();
	if names.is_empty() {
		None
	} else {
		Some(names.join(" "))
	}
}

/// Truncate on a UTF-8 character boundary to at most `max_bytes`.
pub fn truncate_utf8(text: &str, max_bytes: usize) -> String {
	if text.len() <= max_bytes {
		return text.to_owned();
	}
	let mut end = max_bytes;
	while end > 0 && !text.is_char_boundary(end) {
		end -= 1;
	}
	text[..end].to_owned()
}

fn invalid_argument(reason: impl Into<String>) -> CoreError {
	CoreError::InvalidArgument {
		reason: reason.into(),
	}
}

fn corrupt(reason: &str) -> CoreError {
	CoreError::CorruptData {
		reason: reason.to_owned(),
	}
}
