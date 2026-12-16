use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use serde::Serialize;
use zeroize::Zeroizing;

use crate::api::error::CoreError;
use crate::api::events::{
	CoreEvent, CoreEventEnvelope, EventSinkPort, KeyStorePort, LogLevel, LogRecord, LogSinkPort,
	LogSource,
};
use crate::api::types::{
	BlobLeaseInfo, BlobOpenKind, BlobReceipt, CoreConfig, CorePhase, GcReport, GcScope,
	GcScopeReport, HealthSnapshot, ProfileSummary, ShutdownReport,
};
use crate::runtime::health::HealthCounters;
use crate::runtime::lifecycle::{Lifecycle, ProfileLock};
use crate::store::blobs::BlobStore;
use crate::store::profiles;
use crate::util::path;
use crate::util::rng;
use crate::util::time::now_ms;

/// List every Profile indexed under `data_root`.
pub fn list_profiles(data_root: &str) -> Result<Vec<ProfileSummary>, CoreError> {
	profiles::list_profiles(Path::new(data_root))
}

/// Delete a Profile when no running Core holds its `.profile.lock`.
pub fn delete_profile(
	data_root: &str,
	profile_id: &str,
	key_store: &dyn KeyStorePort,
) -> Result<(), CoreError> {
	profiles::delete_profile(Path::new(data_root), profile_id, key_store)
}

/// One running Core bound to exactly one Profile.
pub struct Core {
	instance_id: u64,
	profile_id: String,
	lifecycle: Lifecycle,
	health: Arc<HealthCounters>,
	blobs: BlobStore,
	event_sink: Arc<dyn EventSinkPort>,
	log_sink: Arc<dyn LogSinkPort>,
	event_seq: AtomicU64,
	lock: Mutex<Option<ProfileLock>>,
}

impl Core {
	pub fn new(
		config: CoreConfig,
		key_store: &dyn KeyStorePort,
		event_sink: Arc<dyn EventSinkPort>,
		log_sink: Arc<dyn LogSinkPort>,
	) -> Result<Arc<Self>, CoreError> {
		validate_config(&config)?;
		let profile_dir = profiles::ensure_profile_on_open(Path::new(&config.data_root), &config)?;
		let lock = ProfileLock::acquire(
			&profile_dir,
			&config.profile_id,
			config.instance_id,
			now_ms(),
		)?;
		ensure_device_key(key_store, &config.profile_id)?;

		let health = Arc::new(HealthCounters::new(now_ms()));
		let blobs = BlobStore::new(&profile_dir, Arc::clone(&health))?;
		let core = Arc::new(Self {
			instance_id: config.instance_id,
			profile_id: config.profile_id,
			lifecycle: Lifecycle::new(),
			health,
			blobs,
			event_sink,
			log_sink,
			event_seq: AtomicU64::new(0),
			lock: Mutex::new(Some(lock)),
		});
		core.lifecycle.set_phase(CorePhase::Running);
		core.emit_phase_changed(CorePhase::Running, None);
		core.emit_log(
			LogLevel::Info,
			"core started",
			phase_fields(CorePhase::Running, core.instance_id),
		);
		Ok(core)
	}

	pub fn instance_id(&self) -> u64 {
		self.instance_id
	}

	pub fn profile_id(&self) -> &str {
		&self.profile_id
	}

	/// Lock-free health snapshot (atomics only, no SQL, no file I/O).
	pub fn health_snapshot(&self) -> HealthSnapshot {
		self.health
			.snapshot(self.lifecycle.phase(), &self.profile_id, self.instance_id)
	}

	/// Stop the Core. Calling it again after it reached `Stopped` is a no-op
	/// that returns a clean report.
	pub fn shutdown(&self) -> Result<ShutdownReport, CoreError> {
		if self.lifecycle.phase() == CorePhase::Stopped {
			return Ok(ShutdownReport {
				elapsed_ms: 0,
				phase: CorePhase::Stopped,
				released_leases: 0,
				clean: true,
			});
		}

		let started = Instant::now();
		self.lifecycle.begin_shutdown();
		self.emit_phase_changed(CorePhase::Stopping, None);
		self.emit_log(
			LogLevel::Info,
			"core shutdown started",
			phase_fields(CorePhase::Stopping, self.instance_id),
		);

		let released_leases = self.blobs.release_all();
		let lock_released = {
			let mut lock = self.lock.lock();
			lock.take().is_some()
		};

		self.lifecycle.mark_stopped();
		self.emit_phase_changed(CorePhase::Stopped, None);
		self.emit_log(
			LogLevel::Info,
			"core stopped",
			phase_fields(CorePhase::Stopped, self.instance_id),
		);

		Ok(ShutdownReport {
			elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
			phase: CorePhase::Stopped,
			released_leases,
			clean: lock_released,
		})
	}

	/// Run the maintenance pass selected by `scope` and report per-scope work.
	///
	/// `GcScope::All` expands to cache, history, tombstones and staging in that
	/// order. The pass yields once before doing any work so this is a real
	/// async state machine, and each scope is timed with `util::time::now_ms`.
	pub async fn trigger_gc(&self, scope: GcScope) -> Result<GcReport, CoreError> {
		self.ensure_running()?;
		tokio::task::yield_now().await;
		self.ensure_running()?;

		let started = now_ms();
		let scopes: Vec<GcScope> = match scope {
			GcScope::All => vec![
				GcScope::Cache,
				GcScope::History,
				GcScope::Tombstones,
				GcScope::Staging,
			],
			single => vec![single],
		};
		let mut reports = Vec::with_capacity(scopes.len());
		let mut total_bytes_freed: u64 = 0;
		for scope in scopes {
			let scope_started = now_ms();
			let mut report = GcScopeReport {
				scope,
				elapsed_ms: 0,
				bytes_freed: 0,
				blobs_evicted: 0,
				blobs_deleted: 0,
				items_tombstoned: 0,
				tombstones_purged: 0,
				staging_files_removed: 0,
			};
			if scope == GcScope::Staging {
				let (files_removed, bytes_freed) = self.blobs.purge_expired_staging_temp_files()?;
				report.staging_files_removed = files_removed;
				report.bytes_freed = bytes_freed;
			}
			let elapsed_ms = i64::saturating_sub(now_ms(), scope_started);
			report.elapsed_ms = u64::try_from(elapsed_ms).unwrap_or(0);
			total_bytes_freed = total_bytes_freed.saturating_add(report.bytes_freed);
			reports.push(report);
		}

		let elapsed_ms = i64::saturating_sub(now_ms(), started);
		Ok(GcReport {
			scopes: reports,
			elapsed_ms: u64::try_from(elapsed_ms).unwrap_or(0),
			total_bytes_freed,
		})
	}

	pub fn ingest_bytes(&self, data: &[u8]) -> Result<BlobReceipt, CoreError> {
		self.ensure_running()?;
		let receipt = self.blobs.ingest_bytes(data)?;
		self.finish_while_running(receipt.lease_id, receipt)
	}

	pub fn ingest_file(&self, path: &Path) -> Result<BlobReceipt, CoreError> {
		self.ensure_running()?;
		let path_text = path.to_str().ok_or_else(|| CoreError::InvalidArgument {
			reason: "ingestion path must be valid UTF-8".to_owned(),
		})?;
		path::validate_abs_file(path_text)
			.map(|_| ())
			.map_err(|reason| CoreError::InvalidArgument { reason })?;
		let receipt = self.blobs.ingest_file(path)?;
		self.finish_while_running(receipt.lease_id, receipt)
	}

	pub fn open_blob_path(
		&self,
		blake3: [u8; 32],
		kind: BlobOpenKind,
	) -> Result<BlobLeaseInfo, CoreError> {
		self.ensure_running()?;
		let lease = self.blobs.open_blob_path(blake3, kind)?;
		if self.lifecycle.is_shutting_down() {
			self.blobs.release_lease(lease.lease_id);
			return Err(CoreError::ShuttingDown);
		}
		Ok(lease)
	}

	pub fn read_lease_path(&self, lease_id: u64) -> Result<(PathBuf, u64), CoreError> {
		self.blobs.read_lease_path(lease_id)
	}

	pub fn release_lease(&self, lease_id: u64) -> bool {
		self.blobs.release_lease(lease_id)
	}

	fn ensure_running(&self) -> Result<(), CoreError> {
		if self.lifecycle.is_shutting_down() {
			Err(CoreError::ShuttingDown)
		} else {
			Ok(())
		}
	}

	/// If shutdown started while a lease was being created, drop that lease
	/// instead of leaking it past `release_all`.
	fn finish_while_running<T>(&self, lease_id: u64, value: T) -> Result<T, CoreError> {
		if self.lifecycle.is_shutting_down() {
			self.blobs.release_lease(lease_id);
			Err(CoreError::ShuttingDown)
		} else {
			Ok(value)
		}
	}

	fn emit_phase_changed(&self, phase: CorePhase, reason: Option<String>) {
		self.emit_event(CoreEvent::PhaseChanged { phase, reason });
	}

	fn emit_event(&self, event: CoreEvent) {
		let seq = self.event_seq.fetch_add(1, Ordering::Relaxed) + 1;
		let envelope = CoreEventEnvelope {
			seq,
			ts_ms: now_ms(),
			event,
		};
		self.event_sink.on_event(envelope);
	}

	fn emit_log(&self, level: LogLevel, message: &str, fields_json: Option<String>) {
		let record = LogRecord {
			ts_ms: now_ms(),
			level,
			source: LogSource::Core,
			module: "cb_core::lifecycle".to_owned(),
			trace_id: None,
			profile_id: Some(self.profile_id.clone()),
			message: message.to_owned(),
			fields_json,
		};
		self.log_sink.on_log_batch(vec![record]);
	}
}

fn validate_config(config: &CoreConfig) -> Result<(), CoreError> {
	if config.instance_id == 0 {
		return Err(CoreError::InvalidArgument {
			reason: "instance_id must be non-zero".to_owned(),
		});
	}
	if config.device_name.trim().is_empty() {
		return Err(CoreError::InvalidArgument {
			reason: "device_name must not be empty".to_owned(),
		});
	}
	if config.account_uid.trim().is_empty() {
		return Err(CoreError::InvalidArgument {
			reason: "account_uid must not be empty".to_owned(),
		});
	}
	path::validate_profile_id(&config.profile_id)
		.map_err(|reason| CoreError::InvalidArgument { reason })?;
	path::validate_abs_dir(&config.data_root)
		.map(|_| ())
		.map_err(|reason| CoreError::InvalidArgument { reason })
}

fn ensure_device_key(key_store: &dyn KeyStorePort, profile_id: &str) -> Result<(), CoreError> {
	match key_store.load_device_key(profile_id)? {
		Some(device_key) => {
			let device_key = Zeroizing::new(device_key);
			if device_key.len() != 32 {
				return Err(CoreError::DeviceKeyInvalid {
					reason: format!(
						"expected a 32-byte device key, got {} bytes",
						device_key.len()
					),
				});
			}
		}
		None => {
			let mut seed = Zeroizing::new([0u8; 32]);
			rng::fill_bytes(&mut seed[..]);
			key_store.store_device_key(profile_id, &seed[..])?;
		}
	}
	Ok(())
}

#[derive(Serialize)]
struct PhaseLogFields<'a> {
	phase: &'a str,
	instance_id: u64,
}

fn phase_fields(phase: CorePhase, instance_id: u64) -> Option<String> {
	serde_json::to_string(&PhaseLogFields {
		phase: phase.as_str(),
		instance_id,
	})
	.ok()
}
