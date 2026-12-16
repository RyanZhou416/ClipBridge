use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};

use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::api::error::CoreError;
use crate::api::types::CorePhase;
use crate::runtime::budget::CORE_VERSION;

const PROFILE_LOCK_FILE: &str = ".profile.lock";

#[derive(Debug, Serialize)]
struct LockDiagnostics<'a> {
	pid: u32,
	instance_id: u64,
	started_ms: i64,
	core_version: &'a str,
}

/// Exclusive OS-level `<profile_dir>/.profile.lock` held for the lifetime of
/// one Core. Dropping it closes the handle and releases the lock.
pub struct ProfileLock {
	path: PathBuf,
	_file: File,
}

impl ProfileLock {
	/// Acquire the exclusive lock for `profile_dir`.
	///
	/// The file content is diagnostic only; ownership is decided by the OS
	/// lock, never by reading the file.
	pub fn acquire(
		profile_dir: &Path,
		profile_id: &str,
		instance_id: u64,
		started_ms: i64,
	) -> Result<Self, CoreError> {
		let path = profile_dir.join(PROFILE_LOCK_FILE);
		let mut file = OpenOptions::new()
			.read(true)
			.write(true)
			.create(true)
			.truncate(false)
			.open(&path)
			.map_err(|error| {
				CoreError::io(format!("open profile lock {}", path.display()), error)
			})?;
		match file.try_lock() {
			Ok(()) => {}
			Err(TryLockError::WouldBlock) => {
				return Err(CoreError::ProfileLocked {
					profile_id: profile_id.to_owned(),
				});
			}
			Err(TryLockError::Error(error)) => {
				return Err(CoreError::io(
					format!("lock profile {}", path.display()),
					error,
				));
			}
		}

		let diagnostics = LockDiagnostics {
			pid: std::process::id(),
			instance_id,
			started_ms,
			core_version: CORE_VERSION,
		};
		let bytes = serde_json::to_vec(&diagnostics).map_err(|error| CoreError::Internal {
			reason: format!("serialize profile lock diagnostics: {error}"),
		})?;
		file.set_len(0).map_err(|error| {
			CoreError::io(format!("truncate profile lock {}", path.display()), error)
		})?;
		file.seek(SeekFrom::Start(0)).map_err(|error| {
			CoreError::io(format!("seek profile lock {}", path.display()), error)
		})?;
		file.write_all(&bytes).map_err(|error| {
			CoreError::io(format!("write profile lock {}", path.display()), error)
		})?;
		file.flush().map_err(|error| {
			CoreError::io(format!("flush profile lock {}", path.display()), error)
		})?;

		Ok(Self { path, _file: file })
	}

	pub fn path(&self) -> &Path {
		&self.path
	}
}

/// Core lifecycle phase plus the root cancellation token.
pub struct Lifecycle {
	phase: AtomicU8,
	cancel: CancellationToken,
}

impl Lifecycle {
	pub fn new() -> Self {
		Self {
			phase: AtomicU8::new(encode_phase(CorePhase::Starting)),
			cancel: CancellationToken::new(),
		}
	}

	pub fn phase(&self) -> CorePhase {
		decode_phase(self.phase.load(Ordering::Acquire))
	}

	pub fn set_phase(&self, phase: CorePhase) {
		self.phase.store(encode_phase(phase), Ordering::Release);
	}

	pub fn cancel_token(&self) -> CancellationToken {
		self.cancel.clone()
	}

	pub fn begin_shutdown(&self) {
		self.set_phase(CorePhase::Stopping);
		self.cancel.cancel();
	}

	pub fn mark_stopped(&self) {
		self.set_phase(CorePhase::Stopped);
	}

	pub fn is_shutting_down(&self) -> bool {
		self.cancel.is_cancelled()
			|| matches!(self.phase(), CorePhase::Stopping | CorePhase::Stopped)
	}
}

impl Default for Lifecycle {
	fn default() -> Self {
		Self::new()
	}
}

fn encode_phase(phase: CorePhase) -> u8 {
	match phase {
		CorePhase::Starting => 0,
		CorePhase::Running => 1,
		CorePhase::Degraded => 2,
		CorePhase::Stopping => 3,
		CorePhase::Stopped => 4,
	}
}

fn decode_phase(raw: u8) -> CorePhase {
	match raw {
		0 => CorePhase::Starting,
		1 => CorePhase::Running,
		2 => CorePhase::Degraded,
		3 => CorePhase::Stopping,
		_ => CorePhase::Stopped,
	}
}
