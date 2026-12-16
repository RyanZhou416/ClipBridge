use std::fs;
use std::io::ErrorKind;
use std::path::{Component, PathBuf};

const MAX_PROFILE_ID_LEN: usize = 64;

/// Gate 1: a profile identifier is a single safe path segment.
///
/// Allowed: 1..=64 bytes from `[a-zA-Z0-9_-]`. Dots and path separators are
/// rejected by the whitelist, so `..` can never pass.
pub fn validate_profile_id(profile_id: &str) -> Result<(), String> {
	if profile_id.is_empty() {
		return Err("profile_id must not be empty".to_owned());
	}
	if profile_id.len() > MAX_PROFILE_ID_LEN {
		return Err(format!(
			"profile_id must be at most {MAX_PROFILE_ID_LEN} bytes"
		));
	}
	if !profile_id
		.bytes()
		.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
	{
		return Err("profile_id may only contain ASCII letters, digits, '_' and '-'".to_owned());
	}
	Ok(())
}

/// Gate 2: an absolute directory path without control characters or `..`.
pub fn validate_abs_dir(path: &str) -> Result<PathBuf, String> {
	if path.is_empty() {
		return Err("path must not be empty".to_owned());
	}
	if path.chars().any(char::is_control) {
		return Err("path must not contain control characters".to_owned());
	}
	let candidate = PathBuf::from(path);
	if !candidate.is_absolute() {
		return Err("path must be absolute".to_owned());
	}
	if candidate
		.components()
		.any(|component| matches!(component, Component::ParentDir))
	{
		return Err("path must not contain '..' components".to_owned());
	}
	Ok(candidate)
}

/// Gate 3: an absolute file path. Same rules as [`validate_abs_dir`], plus
/// existing targets must be regular files (never a directory or a symlink).
pub fn validate_abs_file(path: &str) -> Result<PathBuf, String> {
	let candidate = validate_abs_dir(path)?;
	match fs::symlink_metadata(&candidate) {
		Ok(metadata) => {
			if metadata.file_type().is_symlink() {
				return Err("path must not be a symbolic link".to_owned());
			}
			if metadata.is_dir() {
				return Err("path must not be a directory".to_owned());
			}
			if !metadata.is_file() {
				return Err("path must be a regular file".to_owned());
			}
		}
		Err(error) if error.kind() == ErrorKind::NotFound => {}
		Err(error) => return Err(format!("failed to inspect path: {error}")),
	}
	Ok(candidate)
}

/// Validate a peer-supplied relative name and rebuild it as a `PathBuf`.
///
/// Both `/` and `\` are treated as separators on every platform so that a
/// peer cannot smuggle a Windows separator past a Unix-only check. Absolute
/// paths, empty segments, `.`/`..`, control characters, `:`, trailing dots or
/// spaces, and Windows reserved device names are rejected unconditionally.
pub fn validate_rel_name(rel: &str) -> Result<PathBuf, String> {
	if rel.is_empty() {
		return Err("relative name must not be empty".to_owned());
	}
	if rel.chars().any(char::is_control) {
		return Err("relative name must not contain control characters".to_owned());
	}
	let mut out = PathBuf::new();
	for segment in rel.split(['/', '\\']) {
		validate_rel_segment(segment)?;
		out.push(segment);
	}
	Ok(out)
}

fn validate_rel_segment(segment: &str) -> Result<(), String> {
	if segment.is_empty() {
		return Err("relative name must not contain empty path segments".to_owned());
	}
	if segment == "." || segment == ".." {
		return Err("relative name must not contain '.' or '..' segments".to_owned());
	}
	if segment.ends_with(' ') || segment.ends_with('.') {
		return Err("relative name segments must not end with a space or a dot".to_owned());
	}
	if segment.contains(':') {
		return Err("relative name segments must not contain ':'".to_owned());
	}
	let base = segment
		.split('.')
		.next()
		.unwrap_or(segment)
		.to_ascii_uppercase();
	if is_windows_reserved_name(&base) {
		return Err(format!(
			"relative name uses a reserved Windows device name: {segment}"
		));
	}
	Ok(())
}

fn is_windows_reserved_name(base: &str) -> bool {
	if matches!(base, "CON" | "PRN" | "AUX" | "NUL") {
		return true;
	}
	let suffix = match base
		.strip_prefix("COM")
		.or_else(|| base.strip_prefix("LPT"))
	{
		Some(suffix) => suffix,
		None => return false,
	};
	let bytes = suffix.as_bytes();
	bytes.len() == 1 && (b'1'..=b'9').contains(&bytes[0])
}
