use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::api::error::CoreError;
use crate::api::events::KeyStorePort;
use crate::api::types::{CoreAuthMode, CoreConfig, ProfileSummary};
use crate::runtime::lifecycle::ProfileLock;
use crate::util::id::new_uuid_v7;
use crate::util::path;
use crate::util::time::now_ms;

const PROFILE_INDEX_VERSION: u32 = 1;
const PROFILE_READY_FORMAT: u32 = 1;
const PROFILES_DIR: &str = "profiles";
const PROFILE_INDEX_FILE: &str = "profiles.json";
const PROFILE_READY_FILE: &str = ".profile-ready";
const PROFILE_SUBDIRS: [&str; 7] = [
	"blobs",
	"outboard",
	"previews",
	"exports",
	"staging",
	"staging/blobs",
	"staging/tasks",
];

#[derive(Debug, Serialize, Deserialize)]
struct ProfileIndex {
	#[serde(default = "default_index_version")]
	version: u32,
	#[serde(default)]
	active_profile_id: Option<String>,
	#[serde(default)]
	profiles: Vec<ProfileRecord>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ProfileRecord {
	#[serde(default)]
	profile_id: String,
	#[serde(default)]
	account_uid: String,
	#[serde(default)]
	device_name: String,
	#[serde(default)]
	created_ms: i64,
	#[serde(default)]
	last_opened_ms: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ProfileReady {
	format: u32,
	profile_id: String,
	created_ms: i64,
}

fn default_index_version() -> u32 {
	PROFILE_INDEX_VERSION
}

/// List every Profile known to `<data_root>/profiles.json`.
///
/// A missing or unreadable index is rebuilt in memory from ready Profile
/// directories; listing never writes files.
pub fn list_profiles(data_root: &Path) -> Result<Vec<ProfileSummary>, CoreError> {
	let data_root = validate_data_root(data_root)?;
	let index = load_index(&data_root)?;
	let active = index.active_profile_id;
	Ok(index
		.profiles
		.into_iter()
		.map(|record| ProfileSummary {
			is_active: active.as_deref() == Some(record.profile_id.as_str()),
			profile_id: record.profile_id,
			account_uid: record.account_uid,
			device_name: record.device_name,
			created_ms: record.created_ms,
			last_opened_ms: record.last_opened_ms,
		})
		.collect())
}

/// Result of the first half of opening a Profile: the directory layout exists
/// and the Profile is ready to be initialized, but `.profile-ready` and
/// `profiles.json` have not been written yet.
#[derive(Debug, Clone)]
pub struct PreparedProfile {
	pub data_root: PathBuf,
	pub profile_dir: PathBuf,
	pub created_ms: i64,
	pub is_new: bool,
}

/// Validate the Profile for `config.auth` and prepare its directory layout.
///
/// `CreateProfile` clears an interrupted directory (one without
/// `.profile-ready`) and rebuilds the layout without writing the ready marker
/// or the index. `Unlock` / `RecoverWithKey` require an existing
/// `.profile-ready`.
pub fn prepare_profile_open(
	data_root: &Path,
	config: &CoreConfig,
) -> Result<PreparedProfile, CoreError> {
	let data_root = validate_data_root(data_root)?;
	validate_profile_id(&config.profile_id)?;
	let profile_dir = profile_dir_path(&data_root, &config.profile_id);

	match &config.auth {
		CoreAuthMode::CreateProfile { .. } => {
			if profile_dir.join(PROFILE_READY_FILE).exists() {
				return Err(CoreError::ProfileAlreadyExists {
					profile_id: config.profile_id.clone(),
				});
			}
			// A directory without `.profile-ready` is an interrupted creation.
			if profile_dir.exists() {
				fs::remove_dir_all(&profile_dir).map_err(|error| {
					CoreError::io(
						format!(
							"remove incomplete profile directory {}",
							profile_dir.display()
						),
						error,
					)
				})?;
			}
			create_profile_layout(&profile_dir)?;
			Ok(PreparedProfile {
				data_root,
				profile_dir,
				created_ms: now_ms(),
				is_new: true,
			})
		}
		CoreAuthMode::Unlock { .. } | CoreAuthMode::RecoverWithKey { .. } => {
			let ready = require_ready(&profile_dir, &config.profile_id)?;
			Ok(PreparedProfile {
				data_root,
				profile_dir,
				created_ms: ready.created_ms,
				is_new: false,
			})
		}
	}
}

/// Finish opening a Profile: write `.profile-ready` for a new Profile and
/// atomically update `<data_root>/profiles.json`.
pub fn finalize_profile_open(
	prepared: &PreparedProfile,
	config: &CoreConfig,
	canonical_account_uid: &str,
	now_ms: i64,
) -> Result<(), CoreError> {
	if prepared.is_new {
		write_ready(
			&prepared.profile_dir,
			&config.profile_id,
			prepared.created_ms,
		)?;
	}
	activate_profile(
		&prepared.data_root,
		config,
		canonical_account_uid,
		prepared.created_ms,
		now_ms,
	)
}

/// Delete a Profile after proving it is not locked by a running Core.
///
/// The device key is removed first; a key store failure leaves both the index
/// and the directory untouched.
pub fn delete_profile(
	data_root: &Path,
	profile_id: &str,
	key_store: &dyn KeyStorePort,
) -> Result<(), CoreError> {
	let data_root = validate_data_root(data_root)?;
	validate_profile_id(profile_id)?;
	let profile_dir = profile_dir_path(&data_root, profile_id);
	let mut index = load_index(&data_root)?;
	let record_position = index
		.profiles
		.iter()
		.position(|record| record.profile_id == profile_id);
	if !profile_dir.exists() && record_position.is_none() {
		return Err(CoreError::ProfileNotFound {
			profile_id: profile_id.to_owned(),
		});
	}

	let lock = if profile_dir.is_dir() {
		Some(ProfileLock::acquire(&profile_dir, profile_id, 0, now_ms())?)
	} else {
		None
	};

	key_store.delete_device_key(profile_id)?;

	// Remove the activation marker while the lock is still held so the Profile
	// cannot be reopened through the gap between unlock and directory removal.
	let ready_path = profile_dir.join(PROFILE_READY_FILE);
	if ready_path.is_file() {
		fs::remove_file(&ready_path).map_err(|error| {
			CoreError::io(
				format!("remove profile ready marker {}", ready_path.display()),
				error,
			)
		})?;
	}

	let was_active = index.active_profile_id.as_deref() == Some(profile_id);
	if let Some(position) = record_position {
		index.profiles.remove(position);
	}
	if was_active {
		index.active_profile_id = None;
	}
	if record_position.is_some() || was_active {
		save_index(&data_root, &index)?;
	}

	// Close the OS lock before deleting the directory (Windows cannot remove an
	// open file).
	drop(lock);
	if profile_dir.exists() {
		fs::remove_dir_all(&profile_dir).map_err(|error| {
			CoreError::io(
				format!("remove profile directory {}", profile_dir.display()),
				error,
			)
		})?;
	}
	Ok(())
}

fn validate_data_root(data_root: &Path) -> Result<PathBuf, CoreError> {
	let text = data_root
		.to_str()
		.ok_or_else(|| CoreError::InvalidArgument {
			reason: "data_root must be valid UTF-8".to_owned(),
		})?;
	path::validate_abs_dir(text).map_err(|reason| CoreError::InvalidArgument { reason })
}

fn validate_profile_id(profile_id: &str) -> Result<(), CoreError> {
	path::validate_profile_id(profile_id).map_err(|reason| CoreError::InvalidArgument { reason })
}

fn profile_dir_path(data_root: &Path, profile_id: &str) -> PathBuf {
	data_root.join(PROFILES_DIR).join(profile_id)
}

fn create_profile_layout(profile_dir: &Path) -> Result<(), CoreError> {
	fs::create_dir_all(profile_dir).map_err(|error| {
		CoreError::io(
			format!("create profile directory {}", profile_dir.display()),
			error,
		)
	})?;
	for subdir in PROFILE_SUBDIRS {
		let path = profile_dir.join(subdir);
		fs::create_dir_all(&path).map_err(|error| {
			CoreError::io(
				format!("create profile subdirectory {}", path.display()),
				error,
			)
		})?;
	}
	Ok(())
}

fn write_ready(profile_dir: &Path, profile_id: &str, created_ms: i64) -> Result<(), CoreError> {
	let ready = ProfileReady {
		format: PROFILE_READY_FORMAT,
		profile_id: profile_id.to_owned(),
		created_ms,
	};
	let bytes = serde_json::to_vec(&ready).map_err(|error| CoreError::Internal {
		reason: format!("serialize profile ready marker: {error}"),
	})?;
	atomic_write(&profile_dir.join(PROFILE_READY_FILE), &bytes)
}

fn read_ready(profile_dir: &Path, profile_id: &str) -> Option<ProfileReady> {
	let text = fs::read_to_string(profile_dir.join(PROFILE_READY_FILE)).ok()?;
	let ready: ProfileReady = serde_json::from_str(&text).ok()?;
	if ready.format != PROFILE_READY_FORMAT || ready.profile_id != profile_id {
		return None;
	}
	Some(ready)
}

fn require_ready(profile_dir: &Path, profile_id: &str) -> Result<ProfileReady, CoreError> {
	read_ready(profile_dir, profile_id).ok_or_else(|| CoreError::ProfileNotFound {
		profile_id: profile_id.to_owned(),
	})
}

fn activate_profile(
	data_root: &Path,
	config: &CoreConfig,
	canonical_account_uid: &str,
	created_ms: i64,
	opened_ms: i64,
) -> Result<(), CoreError> {
	let mut index = load_index(data_root)?;
	if index.version != PROFILE_INDEX_VERSION {
		index.version = PROFILE_INDEX_VERSION;
	}
	index.active_profile_id = Some(config.profile_id.clone());
	match index
		.profiles
		.iter_mut()
		.find(|record| record.profile_id == config.profile_id)
	{
		Some(record) => {
			record.last_opened_ms = Some(opened_ms);
			if record.account_uid.is_empty() {
				record.account_uid = canonical_account_uid.to_owned();
			}
			if record.device_name.is_empty() {
				record.device_name = config.device_name.clone();
			}
		}
		None => index.profiles.push(ProfileRecord {
			profile_id: config.profile_id.clone(),
			account_uid: canonical_account_uid.to_owned(),
			device_name: config.device_name.clone(),
			created_ms,
			last_opened_ms: Some(opened_ms),
		}),
	}
	save_index(data_root, &index)
}

fn load_index(data_root: &Path) -> Result<ProfileIndex, CoreError> {
	let index_path = data_root.join(PROFILE_INDEX_FILE);
	match fs::read_to_string(&index_path) {
		Ok(text) => match serde_json::from_str::<ProfileIndex>(&text) {
			Ok(mut index) => {
				sanitize_index(&mut index);
				Ok(index)
			}
			Err(_) => scan_profiles(data_root),
		},
		Err(error) if error.kind() == ErrorKind::NotFound => scan_profiles(data_root),
		Err(error) => Err(CoreError::io(
			format!("read profile index {}", index_path.display()),
			error,
		)),
	}
}

fn sanitize_index(index: &mut ProfileIndex) {
	if index.version != PROFILE_INDEX_VERSION {
		index.version = PROFILE_INDEX_VERSION;
	}
	index
		.profiles
		.retain(|record| path::validate_profile_id(&record.profile_id).is_ok());
	let active_is_known = match &index.active_profile_id {
		Some(active) => index
			.profiles
			.iter()
			.any(|record| &record.profile_id == active),
		None => true,
	};
	if !active_is_known {
		index.active_profile_id = None;
	}
}

fn scan_profiles(data_root: &Path) -> Result<ProfileIndex, CoreError> {
	let profiles_dir = data_root.join(PROFILES_DIR);
	let mut profiles = Vec::new();
	match fs::read_dir(&profiles_dir) {
		Ok(entries) => {
			for entry in entries {
				let entry = entry.map_err(|error| {
					CoreError::io(
						format!("scan profiles directory {}", profiles_dir.display()),
						error,
					)
				})?;
				let file_name = entry.file_name();
				let Some(profile_id) = file_name.to_str() else {
					continue;
				};
				if path::validate_profile_id(profile_id).is_err() {
					continue;
				}
				let Some(ready) = read_ready(&entry.path(), profile_id) else {
					continue;
				};
				profiles.push(ProfileRecord {
					profile_id: profile_id.to_owned(),
					account_uid: String::new(),
					device_name: String::new(),
					created_ms: ready.created_ms,
					last_opened_ms: None,
				});
			}
		}
		Err(error) if error.kind() == ErrorKind::NotFound => {}
		Err(error) => {
			return Err(CoreError::io(
				format!("scan profiles directory {}", profiles_dir.display()),
				error,
			));
		}
	}
	profiles.sort_by(|left, right| {
		left.created_ms
			.cmp(&right.created_ms)
			.then_with(|| left.profile_id.cmp(&right.profile_id))
	});
	Ok(ProfileIndex {
		version: PROFILE_INDEX_VERSION,
		active_profile_id: None,
		profiles,
	})
}

fn save_index(data_root: &Path, index: &ProfileIndex) -> Result<(), CoreError> {
	let bytes = serde_json::to_vec_pretty(index).map_err(|error| CoreError::Internal {
		reason: format!("serialize profile index: {error}"),
	})?;
	atomic_write(&data_root.join(PROFILE_INDEX_FILE), &bytes)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
	let parent = path.parent().ok_or_else(|| CoreError::Internal {
		reason: format!("path has no parent directory: {}", path.display()),
	})?;
	fs::create_dir_all(parent)
		.map_err(|error| CoreError::io(format!("create directory {}", parent.display()), error))?;
	let file_name = path
		.file_name()
		.map(|name| name.to_string_lossy().into_owned())
		.unwrap_or_else(|| "index".to_owned());
	let temp_path = parent.join(format!(".{file_name}.tmp-{}", new_uuid_v7()));

	if let Err(error) = write_temp_file(&temp_path, bytes) {
		let _ = fs::remove_file(&temp_path);
		return Err(error);
	}
	if let Err(error) = fs::rename(&temp_path, path) {
		let _ = fs::remove_file(&temp_path);
		return Err(CoreError::io(format!("replace {}", path.display()), error));
	}
	Ok(())
}

fn write_temp_file(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
	let mut file = fs::File::create(path).map_err(|error| {
		CoreError::io(format!("create temporary file {}", path.display()), error)
	})?;
	file.write_all(bytes).map_err(|error| {
		CoreError::io(format!("write temporary file {}", path.display()), error)
	})?;
	file.sync_all()
		.map_err(|error| CoreError::io(format!("sync temporary file {}", path.display()), error))?;
	Ok(())
}
