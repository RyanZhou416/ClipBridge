use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::api::error::CoreError;
use crate::policy::defaults::{GIB, KIB, MIB, TIB};
use crate::policy::types::{PolicyPatch, ProfilePolicy, RelayConfig};
use crate::util::path;

const MIN_HARD_BYTES: u64 = 64 * KIB;
const MAX_HARD_TEXT_BYTES: u64 = 2 * GIB;
const MAX_HARD_IMAGE_BYTES: u64 = 8 * GIB;
const MAX_HARD_FILE_TOTAL_BYTES: u64 = 128 * GIB;
const MIN_CACHE_BYTES: u64 = 64 * MIB;
const MAX_CACHE_BYTES: u64 = TIB;
const MIN_TASK_FILE_BYTES: u64 = MIB;
const MAX_TASK_FILE_BYTES: u64 = TIB;
const MIN_TASK_BYTES: u64 = MIB;
const MAX_TASK_BYTES: u64 = 2 * TIB;
const MIN_PENDING_INCOMING_BYTES: u64 = 256 * MIB;
const MAX_PENDING_INCOMING_BYTES: u64 = 4 * TIB;
const MAX_FILES_PER_LIST: u32 = 512;
const MAX_HISTORY_ITEMS: u32 = 1_000_000;
const MAX_RETENTION_DAYS: u32 = 3650;
const MAX_COMPLETED_RECORDS: u32 = 5000;
const MIN_CANDIDATE_WINDOW: u32 = 500;
const MAX_CANDIDATE_WINDOW: u32 = 5000;
const MAX_PARALLEL_FILES_GLOBAL: u32 = 2;
const MAX_RELAY_URLS: usize = 8;
const MAX_RELAY_URL_BYTES: usize = 512;

/// Apply `patch` to `current` (section replacement) and validate the complete
/// candidate policy. Nothing is mutated when any check fails.
pub fn apply_and_validate_patch(
	current: &ProfilePolicy,
	patch: &PolicyPatch,
	data_root: &Path,
) -> Result<ProfilePolicy, CoreError> {
	let mut candidate = current.clone();
	if let Some(section) = &patch.capture {
		candidate.capture = section.clone();
	}
	if let Some(section) = &patch.limits {
		candidate.limits = section.clone();
	}
	if let Some(section) = &patch.history {
		candidate.history = section.clone();
	}
	if let Some(section) = &patch.cache {
		candidate.cache = section.clone();
	}
	if let Some(section) = &patch.search {
		candidate.search = section.clone();
	}
	if let Some(section) = &patch.transfer {
		candidate.transfer = section.clone();
	}
	if let Some(section) = &patch.trust {
		candidate.trust = *section;
	}
	if let Some(section) = &patch.sync {
		candidate.sync = *section;
	}
	if let Some(section) = &patch.peers {
		candidate.peers = *section;
	}
	if let Some(section) = &patch.network {
		candidate.network = section.clone();
	}
	if let Some(level) = patch.log_level {
		candidate.log_level = level;
	}
	validate_policy(&candidate, data_root)?;
	Ok(candidate)
}

fn validate_policy(policy: &ProfilePolicy, data_root: &Path) -> Result<(), CoreError> {
	check_u32(
		"capture.max_files_per_list",
		policy.capture.max_files_per_list,
		1,
		MAX_FILES_PER_LIST,
	)?;
	let limits = &policy.limits;
	check_u64(
		"limits.hard_text_bytes",
		limits.hard_text_bytes,
		MIN_HARD_BYTES,
		MAX_HARD_TEXT_BYTES,
	)?;
	check_u64(
		"limits.hard_image_bytes",
		limits.hard_image_bytes,
		MIN_HARD_BYTES,
		MAX_HARD_IMAGE_BYTES,
	)?;
	check_u64(
		"limits.hard_file_total_bytes",
		limits.hard_file_total_bytes,
		MIN_HARD_BYTES,
		MAX_HARD_FILE_TOTAL_BYTES,
	)?;
	check_soft(
		"limits.soft_text_bytes",
		limits.soft_text_bytes,
		limits.hard_text_bytes,
	)?;
	check_soft(
		"limits.soft_image_bytes",
		limits.soft_image_bytes,
		limits.hard_image_bytes,
	)?;
	check_soft(
		"limits.soft_file_total_bytes",
		limits.soft_file_total_bytes,
		limits.hard_file_total_bytes,
	)?;
	check_u32(
		"history.max_items",
		policy.history.max_items,
		0,
		MAX_HISTORY_ITEMS,
	)?;
	check_u32(
		"history.max_age_days",
		policy.history.max_age_days,
		0,
		MAX_RETENTION_DAYS,
	)?;
	check_u64(
		"cache.max_bytes",
		policy.cache.max_bytes,
		MIN_CACHE_BYTES,
		MAX_CACHE_BYTES,
	)?;
	check_u32(
		"search.candidate_window",
		policy.search.candidate_window,
		MIN_CANDIDATE_WINDOW,
		MAX_CANDIDATE_WINDOW,
	)?;
	let transfer = &policy.transfer;
	check_u32(
		"transfer.max_task_files",
		transfer.max_task_files,
		1,
		MAX_FILES_PER_LIST,
	)?;
	check_u64(
		"transfer.max_task_file_bytes",
		transfer.max_task_file_bytes,
		MIN_TASK_FILE_BYTES,
		MAX_TASK_FILE_BYTES,
	)?;
	check_u64(
		"transfer.max_task_bytes",
		transfer.max_task_bytes,
		MIN_TASK_BYTES,
		MAX_TASK_BYTES,
	)?;
	check_u64(
		"transfer.max_pending_incoming_bytes",
		transfer.max_pending_incoming_bytes,
		MIN_PENDING_INCOMING_BYTES,
		MAX_PENDING_INCOMING_BYTES,
	)?;
	check_u32(
		"transfer.parallel_files_global",
		transfer.parallel_files_global,
		1,
		MAX_PARALLEL_FILES_GLOBAL,
	)?;
	check_u32(
		"transfer.completed_retention_days",
		transfer.completed_retention_days,
		0,
		MAX_RETENTION_DAYS,
	)?;
	check_u32(
		"transfer.completed_max_records",
		transfer.completed_max_records,
		0,
		MAX_COMPLETED_RECORDS,
	)?;
	validate_download_dir(&transfer.download_dir, data_root)?;
	if let RelayConfig::Custom { urls } = &policy.network.relay {
		validate_relay_urls(urls)?;
	}
	Ok(())
}

fn check_u32(name: &str, value: u32, min: u32, max: u32) -> Result<(), CoreError> {
	if !(min..=max).contains(&value) {
		return Err(invalid_argument(format!(
			"{name} must be in {min}..={max}, got {value}"
		)));
	}
	Ok(())
}

fn check_u64(name: &str, value: u64, min: u64, max: u64) -> Result<(), CoreError> {
	if !(min..=max).contains(&value) {
		return Err(invalid_argument(format!(
			"{name} must be in {min}..={max}, got {value}"
		)));
	}
	Ok(())
}

fn check_soft(name: &str, soft: u64, hard: u64) -> Result<(), CoreError> {
	if soft != 0 && soft > hard {
		return Err(invalid_argument(format!(
			"{name} must be 0 or within 1..={hard}, got {soft}"
		)));
	}
	Ok(())
}

fn validate_download_dir(download_dir: &str, data_root: &Path) -> Result<(), CoreError> {
	let candidate = path::validate_abs_dir(download_dir).map_err(|reason| {
		invalid_argument(format!("transfer.download_dir is invalid: {reason}"))
	})?;
	if is_within_protected_tree(&candidate, data_root) {
		return Err(invalid_argument(
			"transfer.download_dir must not be inside the data_root protected tree",
		));
	}
	Ok(())
}

fn is_within_protected_tree(candidate: &Path, data_root: &Path) -> bool {
	if is_within(candidate, data_root) {
		return true;
	}
	match (
		resolve_existing_prefix(candidate),
		resolve_existing_prefix(data_root),
	) {
		(Some(candidate), Some(root)) => is_within(&candidate, &root),
		_ => false,
	}
}

/// Resolve the deepest existing ancestor through symlinks, then append the
/// remaining components, so a symlink cannot hide a path inside `data_root`.
fn resolve_existing_prefix(path: &Path) -> Option<PathBuf> {
	let mut pending: Vec<OsString> = Vec::new();
	let mut current = path.to_path_buf();
	loop {
		if let Ok(canonical) = fs::canonicalize(&current) {
			let mut resolved = canonical;
			for part in pending.iter().rev() {
				resolved.push(part);
			}
			return Some(resolved);
		}
		pending.push(current.file_name()?.to_os_string());
		current = current.parent()?.to_path_buf();
	}
}

#[cfg(windows)]
fn is_within(path: &Path, root: &Path) -> bool {
	let path_parts: Vec<String> = path
		.components()
		.map(|part| part.as_os_str().to_string_lossy().to_ascii_lowercase())
		.collect();
	let root_parts: Vec<String> = root
		.components()
		.map(|part| part.as_os_str().to_string_lossy().to_ascii_lowercase())
		.collect();
	path_parts.starts_with(&root_parts)
}

#[cfg(not(windows))]
fn is_within(path: &Path, root: &Path) -> bool {
	path.starts_with(root)
}

fn validate_relay_urls(urls: &[String]) -> Result<(), CoreError> {
	if urls.is_empty() || urls.len() > MAX_RELAY_URLS {
		return Err(invalid_argument(format!(
			"network.relay_custom_urls must contain 1..={MAX_RELAY_URLS} URLs, got {}",
			urls.len()
		)));
	}
	for url in urls {
		validate_relay_url(url)?;
	}
	Ok(())
}

fn validate_relay_url(url: &str) -> Result<(), CoreError> {
	if url.len() > MAX_RELAY_URL_BYTES {
		return Err(invalid_argument(
			"network.relay_custom_urls entries must be at most 512 bytes",
		));
	}
	if url
		.chars()
		.any(|character| character.is_control() || character.is_whitespace())
	{
		return Err(invalid_argument(
			"network.relay_custom_urls entries must not contain whitespace or control characters",
		));
	}
	if url.contains('@') {
		return Err(invalid_argument(
			"network.relay_custom_urls entries must not contain userinfo",
		));
	}
	let rest = url
		.strip_prefix("https://")
		.or_else(|| url.strip_prefix("http://"))
		.ok_or_else(|| {
			invalid_argument("network.relay_custom_urls entries must use http:// or https://")
		})?;
	let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
	let host = if let Some(bracketed) = authority.strip_prefix('[') {
		match bracketed.find(']') {
			Some(end) if end > 0 => &bracketed[..end],
			_ => "",
		}
	} else {
		authority.split(':').next().unwrap_or("")
	};
	if host.is_empty() {
		return Err(invalid_argument(
			"network.relay_custom_urls entries must contain a non-empty host",
		));
	}
	Ok(())
}

fn invalid_argument(reason: impl Into<String>) -> CoreError {
	CoreError::InvalidArgument {
		reason: reason.into(),
	}
}
