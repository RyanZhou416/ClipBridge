//! M0 mechanical architecture gates (G1-G16 subset).
//!
//! These tests only read source files and Cargo manifests; they have no
//! external dependencies. Rust and C sources are stripped of comments and
//! string literals before scanning so documentation never trips a gate.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const FILE_LINE_BUDGET: usize = 600;
const DIRECTORY_FILE_BUDGET: usize = 8;
const DATA_PLANE_FUNCTIONS: [&str; 5] = [
	"cb_data_ingest_bytes",
	"cb_data_ingest_file",
	"cb_data_open_blob_path",
	"cb_data_read_slice",
	"cb_data_release_lease",
];

#[test]
fn g1_blake3_and_hex_single_source() {
	assert_capability_only_in(
		"cb_core",
		&["blake3::", "sha2::", "hex::encode"],
		"util/hash.rs",
	);
}

#[test]
fn g2_time_single_source() {
	assert_capability_only_in("cb_core", &["SystemTime::now"], "util/time.rs");
}

#[test]
fn g4_uuid_single_source() {
	assert_capability_only_in("cb_core", &["Uuid::now_v7", "Uuid::new_v4"], "util/id.rs");
}

#[test]
fn g8_single_ffi_surface_and_cb_data_header() {
	let root = workspace_root();
	for platform in ["windows", "android", "macos"] {
		for directory in ["core-ffi", "include"] {
			let legacy = root.join("platforms").join(platform).join(directory);
			assert!(
				!legacy.exists(),
				"legacy platform FFI path must not exist: {}",
				label(&legacy)
			);
		}
	}

	let expected: BTreeSet<String> = DATA_PLANE_FUNCTIONS
		.iter()
		.map(|name| (*name).to_owned())
		.collect();

	let header_path = root.join("crates/cb_core_ffi/include/cb_data.h");
	let header_code = strip_c_comments(&read(&header_path));
	let header_names = header_function_names(&header_code);
	assert_eq!(
		header_names,
		expected,
		"{} must declare exactly the five cb_data_* functions",
		label(&header_path)
	);

	let data_plane_path = root.join("crates/cb_core_ffi/src/data_plane.rs");
	let data_plane_code = strip_rust_noise(&read(&data_plane_path));
	let exported = no_mangle_fn_names(&data_plane_code).unwrap_or_else(|error| {
		panic!("{}: {error}", label(&data_plane_path));
	});
	let exported_names: BTreeSet<String> = exported.iter().cloned().collect();
	assert_eq!(
		exported.len(),
		DATA_PLANE_FUNCTIONS.len(),
		"{} must export exactly five `#[no_mangle]` functions, found {exported:?}",
		label(&data_plane_path)
	);
	assert_eq!(
		exported_names,
		expected,
		"{} exports must match cb_data.h exactly",
		label(&data_plane_path)
	);
}

#[test]
fn g9_callbacks_only_in_callback_gate() {
	let files = collect_rs_files(&src_root("cb_core_ffi"));
	assert!(
		!files.is_empty(),
		"crates/cb_core_ffi/src must contain Rust sources"
	);
	let forbidden = [
		".on_event(",
		".on_log_batch(",
		".load_device_key(",
		".store_device_key(",
		".delete_device_key(",
	];
	for file in files {
		if file.file_name().and_then(|name| name.to_str()) == Some("callback_gate.rs") {
			continue;
		}
		let code = strip_rust_noise(&read(&file));
		for pattern in forbidden {
			assert!(
				!code.contains(pattern),
				"{} contains `{pattern}`; host callbacks may only be invoked from callback_gate.rs",
				label(&file)
			);
		}
	}
}

#[test]
fn g10_crate_dependency_dag() {
	let root = workspace_root();
	let checks: [(&str, &[&str]); 3] = [
		("cb_core", &["uniffi", "cb_log_store", "quinn", "mdns-sd"]),
		("cb_core_ffi", &["rusqlite", "iroh"]),
		("cb_log_store", &["cb_core"]),
	];
	for (crate_name, banned) in checks {
		let manifest_path = root.join("crates").join(crate_name).join("Cargo.toml");
		let dependencies = manifest_dependency_names(&read(&manifest_path));
		for dependency in banned {
			assert!(
				!dependencies.contains(*dependency),
				"{crate_name} must not depend on {dependency} (see {})",
				label(&manifest_path)
			);
		}
	}
}

#[test]
fn g11_no_raw_bytes_in_control_plane_dtos() {
	let path = workspace_root().join("crates/cb_core_ffi/src/types.rs");
	let code = strip_rust_noise(&read(&path));
	assert!(
		!code.contains("Vec<u8>"),
		"{} must not contain `Vec<u8>`; control-plane DTOs must not carry raw byte payloads",
		label(&path)
	);
}

#[test]
fn g12_no_raw_spawn_and_lockfree_health() {
	let source_root = src_root("cb_core");
	let allowed_tasks = source_root.join("runtime").join("tasks.rs");
	for file in collect_rs_files(&source_root) {
		if same_file(&file, &allowed_tasks) {
			continue;
		}
		let code = strip_rust_noise(&read(&file));
		for pattern in ["tokio::spawn", "tokio::task::spawn"] {
			assert!(
				!code.contains(pattern),
				"{} contains `{pattern}`; background work must go through runtime::tasks::CoreTasks",
				label(&file)
			);
		}
	}

	let health_path = source_root.join("runtime").join("health.rs");
	let health_code = strip_rust_noise(&read(&health_path));
	for pattern in ["Mutex", "RwLock", "rusqlite"] {
		assert!(
			!health_code.contains(pattern),
			"{} must remain a lock-free, storage-free path: found `{pattern}`",
			label(&health_path)
		);
	}
}

#[test]
fn g16_file_and_directory_budgets() {
	for crate_name in ["cb_core", "cb_core_ffi", "cb_log_store"] {
		let source_root = src_root(crate_name);
		assert!(
			source_root.is_dir(),
			"missing source directory {}",
			label(&source_root)
		);
		let mut directories: BTreeSet<PathBuf> = BTreeSet::new();
		for file in collect_rs_files(&source_root) {
			let line_count = read(&file).lines().count();
			assert!(
				line_count <= FILE_LINE_BUDGET,
				"{} has {line_count} lines (budget: {FILE_LINE_BUDGET})",
				label(&file)
			);
			if let Some(parent) = file.parent() {
				directories.insert(parent.to_path_buf());
			}
		}
		let mut counts: BTreeMap<PathBuf, usize> = BTreeMap::new();
		for directory in directories {
			let count = fs::read_dir(&directory)
				.map(|entries| {
					entries
						.flatten()
						.filter(|entry| {
							entry.path().extension().and_then(|ext| ext.to_str()) == Some("rs")
						})
						.count()
				})
				.unwrap_or(0);
			counts.insert(directory, count);
		}
		for (directory, count) in counts {
			assert!(
				count <= DIRECTORY_FILE_BUDGET,
				"{} contains {count} .rs files (budget: {DIRECTORY_FILE_BUDGET})",
				label(&directory)
			);
		}
	}
}

fn assert_capability_only_in(crate_name: &str, patterns: &[&str], allowed_relative: &str) {
	let source_root = src_root(crate_name);
	let allowed = source_root.join(allowed_relative);
	for file in collect_rs_files(&source_root) {
		if same_file(&file, &allowed) {
			continue;
		}
		let code = strip_rust_noise(&read(&file));
		for pattern in patterns {
			assert!(
				!code.contains(pattern),
				"{} contains `{pattern}`; the capability is only allowed in crates/{crate_name}/src/{allowed_relative}",
				label(&file)
			);
		}
	}
}

fn workspace_root() -> PathBuf {
	Path::new(env!("CARGO_MANIFEST_DIR"))
		.parent()
		.expect("cb_core must live in <workspace>/crates/cb_core")
		.parent()
		.expect("cb_core must live in <workspace>/crates/cb_core")
		.to_path_buf()
}

fn src_root(crate_name: &str) -> PathBuf {
	workspace_root().join("crates").join(crate_name).join("src")
}

fn label(path: &Path) -> String {
	path.strip_prefix(workspace_root())
		.unwrap_or(path)
		.to_string_lossy()
		.replace('\\', "/")
}

fn read(path: &Path) -> String {
	fs::read_to_string(path)
		.unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
}

fn same_file(left: &Path, right: &Path) -> bool {
	match (fs::canonicalize(left), fs::canonicalize(right)) {
		(Ok(left), Ok(right)) => left == right,
		_ => false,
	}
}

fn collect_rs_files(root: &Path) -> Vec<PathBuf> {
	let mut files = Vec::new();
	collect_rs_files_into(root, &mut files);
	files.sort();
	files
}

fn collect_rs_files_into(directory: &Path, files: &mut Vec<PathBuf>) {
	let Ok(entries) = fs::read_dir(directory) else {
		return;
	};
	for entry in entries.flatten() {
		let path = entry.path();
		if path.is_dir() {
			collect_rs_files_into(&path, files);
		} else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
			files.push(path);
		}
	}
}

fn manifest_dependency_names(manifest: &str) -> BTreeSet<String> {
	let mut names = BTreeSet::new();
	let mut in_dependency_section = false;
	for raw_line in manifest.lines() {
		let line = raw_line.trim();
		if line.is_empty() || line.starts_with('#') {
			continue;
		}
		if line.starts_with('[') && line.ends_with(']') {
			let header = &line[1..line.len() - 1];
			match dependency_header(header) {
				Some(None) => in_dependency_section = true,
				Some(Some(name)) => {
					in_dependency_section = true;
					names.insert(name);
				}
				None => in_dependency_section = false,
			}
			continue;
		}
		if !in_dependency_section {
			continue;
		}
		if let Some((key, _)) = line.split_once('=') {
			let key = unquote_key(key.trim());
			if !key.is_empty() {
				names.insert(key);
			}
		}
	}
	names
}

/// Returns `Some(None)` for a dependency table header, `Some(Some(name))` for
/// `[dependencies.name]`-style headers, and `None` for every other table.
fn dependency_header(header: &str) -> Option<Option<String>> {
	let cleaned = header.replace([' ', '\t', '"', '\''], "");
	if cleaned == "workspace" || cleaned.starts_with("workspace.") {
		return None;
	}
	for suffix in ["dependencies", "dev-dependencies", "build-dependencies"] {
		let dotted = format!(".{suffix}");
		if cleaned == suffix || cleaned.ends_with(&dotted) {
			return Some(None);
		}
		let prefixed = format!("{suffix}.");
		if let Some((_, tail)) = cleaned.split_once(prefixed.as_str()) {
			if !tail.is_empty() && !tail.contains('.') {
				return Some(Some(tail.to_owned()));
			}
		}
	}
	None
}

fn unquote_key(key: &str) -> String {
	let key = key.trim();
	key.trim_matches('"').trim_matches('\'').to_owned()
}

fn strip_rust_noise(source: &str) -> String {
	let bytes = source.as_bytes();
	let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
	let mut index = 0usize;
	while index < bytes.len() {
		let byte = bytes[index];
		if byte == b'/' && bytes.get(index + 1) == Some(&b'/') {
			index += 2;
			while index < bytes.len() && bytes[index] != b'\n' {
				index += 1;
			}
			out.push(b' ');
			continue;
		}
		if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
			index += 2;
			let mut depth = 1usize;
			while index < bytes.len() && depth > 0 {
				if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
					depth += 1;
					index += 2;
				} else if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
					depth -= 1;
					index += 2;
				} else {
					index += 1;
				}
			}
			out.push(b' ');
			continue;
		}
		if let Some(end) = raw_string_end(bytes, index) {
			out.push(b' ');
			index = end;
			continue;
		}
		if let Some(end) = char_literal_end(bytes, index) {
			out.push(b' ');
			index = end;
			continue;
		}
		if byte == b'"' {
			index += 1;
			while index < bytes.len() {
				match bytes[index] {
					b'\\' => index += 2,
					b'"' => {
						index += 1;
						break;
					}
					_ => index += 1,
				}
			}
			out.push(b' ');
			continue;
		}
		out.push(byte);
		index += 1;
	}
	String::from_utf8(out).unwrap_or_default()
}

fn raw_string_end(bytes: &[u8], index: usize) -> Option<usize> {
	let mut cursor = index;
	if bytes.get(cursor) == Some(&b'b') {
		cursor += 1;
	}
	if bytes.get(cursor) != Some(&b'r') {
		return None;
	}
	cursor += 1;
	let mut hashes = 0usize;
	while bytes.get(cursor) == Some(&b'#') {
		hashes += 1;
		cursor += 1;
	}
	if bytes.get(cursor) != Some(&b'"') {
		return None;
	}
	cursor += 1;
	while cursor < bytes.len() {
		if bytes[cursor] == b'"' {
			let mut close = cursor + 1;
			let mut matched = 0usize;
			while matched < hashes && bytes.get(close) == Some(&b'#') {
				close += 1;
				matched += 1;
			}
			if matched == hashes {
				return Some(close);
			}
		}
		cursor += 1;
	}
	Some(bytes.len())
}

fn char_literal_end(bytes: &[u8], index: usize) -> Option<usize> {
	if bytes.get(index) != Some(&b'\'') {
		return None;
	}
	let mut cursor = index + 1;
	let lead = *bytes.get(cursor)?;
	if lead == b'\\' {
		cursor += 1;
		let escaped = *bytes.get(cursor)?;
		if escaped == b'u' {
			cursor += 1;
			while cursor < bytes.len() && bytes[cursor] != b'}' {
				cursor += 1;
			}
			cursor += 1;
		} else if escaped == b'x' {
			cursor += 3;
		} else {
			cursor += 1;
		}
	} else {
		cursor += match lead {
			0x00..=0x7f => 1,
			0xc0..=0xdf => 2,
			0xe0..=0xef => 3,
			0xf0..=0xf7 => 4,
			_ => return None,
		};
	}
	if bytes.get(cursor) == Some(&b'\'') {
		Some(cursor + 1)
	} else {
		None
	}
}

fn no_mangle_fn_names(code: &str) -> Result<Vec<String>, String> {
	const ATTRIBUTE: &str = "#[no_mangle]";
	let mut names = Vec::new();
	let mut cursor = 0usize;
	while let Some(relative) = code[cursor..].find(ATTRIBUTE) {
		let attribute_start = cursor + relative;
		let tail = &code[attribute_start + ATTRIBUTE.len()..];
		let fn_offset = tail.find("fn ").ok_or_else(|| {
			format!("`#[no_mangle]` without a function at byte {attribute_start}")
		})?;
		let prefix = &tail[..fn_offset];
		if prefix.contains('{') || prefix.contains(';') || !prefix.contains("extern") {
			return Err(format!(
				"`#[no_mangle]` item at byte {attribute_start} is not an `extern` function"
			));
		}
		let name: String = tail[fn_offset + "fn ".len()..]
			.chars()
			.take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
			.collect();
		if name.is_empty() {
			return Err(format!(
				"`#[no_mangle]` function without a name at byte {attribute_start}"
			));
		}
		names.push(name);
		cursor = attribute_start + ATTRIBUTE.len();
	}
	Ok(names)
}

/// Every function-like identifier declared outside preprocessor directives.
/// For `cb_data.h` this must be exactly the five `cb_data_*` primitives.
fn header_function_names(code: &str) -> BTreeSet<String> {
	let mut names = BTreeSet::new();
	for line in code.lines() {
		if line.trim_start().starts_with('#') {
			continue;
		}
		let bytes = line.as_bytes();
		let mut index = 0usize;
		while index < bytes.len() {
			let byte = bytes[index];
			if !(byte.is_ascii_alphabetic() || byte == b'_') {
				index += 1;
				continue;
			}
			let start = index;
			index += 1;
			while index < bytes.len()
				&& (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
			{
				index += 1;
			}
			let name = &line[start..index];
			if !matches!(
				name,
				"if" | "for" | "while" | "switch" | "return" | "sizeof" | "_Alignof" | "defined"
			) && line[index..].trim_start().starts_with('(')
			{
				names.insert(name.to_owned());
			}
		}
	}
	names
}

fn strip_c_comments(source: &str) -> String {
	let bytes = source.as_bytes();
	let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
	let mut index = 0usize;
	while index < bytes.len() {
		if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'/') {
			index += 2;
			while index < bytes.len() && bytes[index] != b'\n' {
				index += 1;
			}
			out.push(b' ');
			continue;
		}
		if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
			index += 2;
			while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/') {
				index += 1;
			}
			index = (index + 2).min(bytes.len());
			out.push(b' ');
			continue;
		}
		out.push(bytes[index]);
		index += 1;
	}
	String::from_utf8(out).unwrap_or_default()
}
