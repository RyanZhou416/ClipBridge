use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use parking_lot::Mutex;

use crate::api::clipboard_types::{ExportLease, ExportedFile};
use crate::api::error::CoreError;
use crate::util::id::new_uuid_v7;
use crate::util::path::validate_rel_name;

/// Controls `<profile_dir>/exports/<export_id>/` materialization for FileList
/// clipboard items (§4.7.1, Windows §5.3.5).
///
/// Exports are derived, disposable views: every startup clears stale export
/// directories so a crash never leaves orphaned files behind. A lease owns one
/// directory until [`ExportManager::release_export`] (or shutdown
/// [`ExportManager::release_all`]) removes it.
pub struct ExportManager {
	exports_dir: PathBuf,
	active: Mutex<HashMap<String, PathBuf>>,
}

impl ExportManager {
	/// Create `exports/` and clear any residual export directories left by a
	/// previous run.
	pub fn new(profile_dir: &Path) -> Result<Self, CoreError> {
		let exports_dir = profile_dir.join("exports");
		if exports_dir.exists() {
			fs::remove_dir_all(&exports_dir).map_err(|error| {
				CoreError::io(
					format!("clear stale exports directory {}", exports_dir.display()),
					error,
				)
			})?;
		}
		fs::create_dir_all(&exports_dir).map_err(|error| {
			CoreError::io(
				format!("create exports directory {}", exports_dir.display()),
				error,
			)
		})?;
		Ok(Self {
			exports_dir,
			active: Mutex::new(HashMap::new()),
		})
	}

	/// Materialize one item's files under a fresh `exports/<export_id>/`.
	///
	/// Same-volume files are hard-linked (zero-copy); cross-volume or failed
	/// links fall back to a copy. Any failure removes the partial directory.
	pub fn materialize_export(
		&self,
		item_id: &str,
		files: &[(u32, String, PathBuf, u64)],
	) -> Result<ExportLease, CoreError> {
		if files.is_empty() {
			return Err(invalid_argument(
				"export requires at least one representation",
			));
		}
		let export_id = new_uuid_v7();
		let root = self.exports_dir.join(&export_id);
		match materialize_into(&root, files) {
			Ok(exported) => {
				self.active.lock().insert(export_id.clone(), root);
				Ok(ExportLease {
					export_id,
					item_id: item_id.to_owned(),
					files: exported,
				})
			}
			Err(error) => {
				let _ = fs::remove_dir_all(&root);
				Err(error)
			}
		}
	}

	/// Remove one export directory. Idempotent for unknown or released ids.
	pub fn release_export(&self, export_id: &str) -> Result<(), CoreError> {
		let Some(root) = self.active.lock().remove(export_id) else {
			return Ok(());
		};
		match fs::remove_dir_all(&root) {
			Ok(()) => Ok(()),
			Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
			Err(error) => Err(CoreError::io(
				format!("remove export directory {}", root.display()),
				error,
			)),
		}
	}

	/// Clear every outstanding export directory during shutdown.
	pub fn release_all(&self) {
		let drained: Vec<PathBuf> = self.active.lock().drain().map(|(_, path)| path).collect();
		for path in drained {
			let _ = fs::remove_dir_all(&path);
		}
	}
}

fn materialize_into(
	root: &Path,
	files: &[(u32, String, PathBuf, u64)],
) -> Result<Vec<ExportedFile>, CoreError> {
	fs::create_dir_all(root).map_err(|error| {
		CoreError::io(format!("create export directory {}", root.display()), error)
	})?;
	let root = fs::canonicalize(root).map_err(|error| {
		CoreError::io(
			format!("canonicalize export directory {}", root.display()),
			error,
		)
	})?;
	let mut exported = Vec::with_capacity(files.len());
	for (rep_index, rel_name, source, size_bytes) in files {
		let target = safe_join_rel(&root, rel_name)?;
		let metadata = fs::metadata(source).map_err(|error| {
			CoreError::io(format!("stat export source {}", source.display()), error)
		})?;
		if !metadata.is_file() {
			return Err(CoreError::NotFound {
				reason: format!("export source is not a regular file: {}", source.display()),
			});
		}
		if metadata.len() != *size_bytes {
			return Err(CoreError::CorruptData {
				reason: format!(
					"export source size mismatch for {}: expected {size_bytes}, actual {}",
					source.display(),
					metadata.len()
				),
			});
		}
		if let Some(parent) = target.parent() {
			fs::create_dir_all(parent).map_err(|error| {
				CoreError::io(
					format!("create export subdirectory {}", parent.display()),
					error,
				)
			})?;
			ensure_within_root(&root, parent)?;
		}
		if target.exists() {
			return Err(invalid_argument(format!(
				"duplicate or conflicting export rel_name: {rel_name}"
			)));
		}
		if fs::hard_link(source, &target).is_err() {
			fs::copy(source, &target).map_err(|error| {
				CoreError::io(format!("copy export file {}", target.display()), error)
			})?;
		}
		exported.push(ExportedFile {
			rep_index: *rep_index,
			rel_name: rel_name.clone(),
			exported_path: target.to_string_lossy().into_owned(),
			size_bytes: *size_bytes,
		});
	}
	Ok(exported)
}

/// Build `root/<rel_name>` after rejecting every non-normal path component and
/// proving the destination stays inside the canonical export root.
fn safe_join_rel(root: &Path, rel_name: &str) -> Result<PathBuf, CoreError> {
	let rel = validate_rel_name(rel_name).map_err(|reason| {
		invalid_argument(format!("invalid export rel_name {rel_name:?}: {reason}"))
	})?;
	let mut target = root.to_path_buf();
	for component in rel.components() {
		match component {
			Component::Normal(segment) => target.push(segment),
			_ => {
				return Err(invalid_argument(format!(
					"export rel_name {rel_name:?} must contain only normal path segments"
				)));
			}
		}
	}
	ensure_within_root(root, &target)?;
	Ok(target)
}

/// Ensure the nearest existing ancestor of `candidate` still canonicalizes
/// under `root`, defeating symlink/junction escapes.
fn ensure_within_root(root: &Path, candidate: &Path) -> Result<(), CoreError> {
	let mut existing = candidate.to_path_buf();
	while !existing.exists() {
		if !existing.pop() {
			return Err(invalid_argument("export path escapes the exports root"));
		}
	}
	let canonical = fs::canonicalize(&existing).map_err(|error| {
		CoreError::io(
			format!("canonicalize export path {}", existing.display()),
			error,
		)
	})?;
	if !canonical.starts_with(root) {
		return Err(invalid_argument(format!(
			"export path escapes the exports root: {}",
			candidate.display()
		)));
	}
	Ok(())
}

fn invalid_argument(reason: impl Into<String>) -> CoreError {
	CoreError::InvalidArgument {
		reason: reason.into(),
	}
}
