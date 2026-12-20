use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use zeroize::Zeroizing;

use crate::api::error::CoreError;
use crate::api::events::{
	CoreEvent, CoreEventEnvelope, EventSinkPort, KeyStorePort, LogLevel, LogRecord, LogSinkPort,
	LogSource,
};
use crate::api::identity::{open_profile, prepare_auth, rotate_blocking, CoreSecrets};
use crate::api::peers::{allow_http_relay, CoreMeshBridge};
use crate::api::types::{
	BlobLeaseInfo, BlobOpenKind, BlobReceipt, CoreConfig, CorePhase, HealthSnapshot,
	ProfileSummary, RotatePasswordOutcome, RotatePasswordRequest, ShutdownReport,
};
use crate::identity::account::canonicalize_account_uid;
use crate::identity::space::{SpaceKey, DEFAULT_SPACE_ID};
use crate::net::mesh::{MeshCallbacks, MeshManager, MeshStartConfig};
use crate::net::protocol::opaque::OpaqueMaterial;
use crate::policy::{self, PolicyPatch, ProfilePolicy};
use crate::runtime::health::HealthCounters;
use crate::runtime::lifecycle::{Lifecycle, ProfileLock};
use crate::runtime::tasks::{self, CoreTasks};
use crate::store::blobs::BlobStore;
use crate::store::clipboard_read::tx_load_initial_hlc_and_seq;
use crate::store::db::StateDb;
use crate::store::exports::ExportManager;
use crate::store::profiles;
use crate::util::hlc::HlcClock;
use crate::util::path;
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

/// Generate a fresh 160-bit recovery key in `XXXX-...` display form.
pub fn generate_recovery_key() -> String {
	crate::identity::recovery::generate_recovery_key().to_string()
}

/// One running Core bound to exactly one Profile.
pub struct Core {
	instance_id: u64,
	pub(super) profile_id: String,
	device_name: String,
	data_root: PathBuf,
	pub(super) profile_dir: PathBuf,
	pub(super) canonical_account_uid: String,
	pub(super) endpoint_id: String,
	pub(super) key_store: Arc<dyn KeyStorePort>,
	pub(super) state_db: Arc<StateDb>,
	pub(super) policy: RwLock<ProfilePolicy>,
	pub(super) secrets: Arc<Mutex<Option<CoreSecrets>>>,
	lifecycle: Lifecycle,
	pub(super) health: Arc<HealthCounters>,
	pub(super) blobs: Arc<BlobStore>,
	pub(super) exports: Arc<ExportManager>,
	pub(super) hlc: Arc<HlcClock>,
	pub(super) active_fetches: Arc<Mutex<HashSet<String>>>,
	pub(super) tasks: CoreTasks,
	/// `None` while the network is starting or after a failed startup
	/// (`CorePhase::Degraded`); local clipboard/history stay fully usable.
	pub(super) mesh: RwLock<Option<Arc<MeshManager>>>,
	event_sink: Arc<dyn EventSinkPort>,
	log_sink: Arc<dyn LogSinkPort>,
	event_seq: AtomicU64,
	lock: Mutex<Option<ProfileLock>>,
}

impl Core {
	pub fn new(
		config: CoreConfig,
		key_store: Arc<dyn KeyStorePort>,
		event_sink: Arc<dyn EventSinkPort>,
		log_sink: Arc<dyn LogSinkPort>,
	) -> Result<Arc<Self>, CoreError> {
		validate_config(&config)?;
		let canonical_uid = canonicalize_account_uid(&config.account_uid)?;
		let auth = prepare_auth(&config.auth, &canonical_uid)?;
		let prepared = profiles::prepare_profile_open(Path::new(&config.data_root), &config)?;
		let lock = ProfileLock::acquire(
			&prepared.profile_dir,
			&config.profile_id,
			config.instance_id,
			now_ms(),
		)?;
		let health = Arc::new(HealthCounters::new(now_ms()));
		let blobs = Arc::new(BlobStore::new(&prepared.profile_dir, Arc::clone(&health))?);
		let tasks = CoreTasks::new()?;
		let (state_db, policy, secrets) = open_profile(
			&prepared,
			&config,
			key_store.as_ref(),
			&canonical_uid,
			&auth,
		)?;
		let _ = state_db
			.run_write_tx(|tx| crate::domain::transfers::tx_reconcile_on_startup(tx, now_ms()))?;
		let exports = Arc::new(ExportManager::new(&prepared.profile_dir)?);
		let endpoint_id = secrets.device.endpoint_id().to_owned();
		let device_seed = Zeroizing::new(*secrets.device.seed_bytes());
		let opaque_material = Arc::new(OpaqueMaterial::from_ark(&secrets.ark)?);
		let (initial_hlc, _initial_seq) = state_db
			.run_read_tx(|tx| tx_load_initial_hlc_and_seq(tx, DEFAULT_SPACE_ID, &endpoint_id))?;
		let hlc = Arc::new(HlcClock::new(initial_hlc));
		hlc.seed(initial_hlc);
		let core = Arc::new(Self {
			instance_id: config.instance_id,
			profile_id: config.profile_id,
			device_name: config.device_name,
			data_root: prepared.data_root,
			profile_dir: prepared.profile_dir,
			canonical_account_uid: canonical_uid,
			endpoint_id,
			key_store,
			state_db,
			policy: RwLock::new(policy),
			secrets: Arc::new(Mutex::new(Some(secrets))),
			lifecycle: Lifecycle::new(),
			health,
			blobs,
			exports,
			hlc,
			active_fetches: Arc::new(Mutex::new(HashSet::new())),
			tasks,
			mesh: RwLock::new(None),
			event_sink,
			log_sink,
			event_seq: AtomicU64::new(0),
			lock: Mutex::new(Some(lock)),
		});
		start_mesh(&core, device_seed, opaque_material);
		Ok(core)
	}

	pub fn instance_id(&self) -> u64 {
		self.instance_id
	}

	pub fn profile_id(&self) -> &str {
		&self.profile_id
	}

	pub fn endpoint_id(&self) -> &str {
		&self.endpoint_id
	}

	/// Snapshot of the in-memory policy (pure memory read, zero SQL).
	pub fn get_policy(&self) -> Result<ProfilePolicy, CoreError> {
		Ok(self.policy.read().clone())
	}

	/// Lock-free health snapshot (atomics only, no SQL, no file I/O).
	pub fn health_snapshot(&self) -> HealthSnapshot {
		self.health
			.snapshot(self.lifecycle.phase(), &self.profile_id, self.instance_id)
	}

	/// Lock-free Zero-PII diagnostics ledger snapshot across core subsystems.
	pub fn diagnostics_snapshot(&self) -> crate::api::types::CoreDiagnosticsSnapshot {
		let health = self.health_snapshot();
		let ops = self.health.operational_snapshot();
		crate::runtime::diagnostics::build_core_diagnostics(&health, &ops)
	}

	/// Merge, validate and persist a section-replacement policy patch.
	pub async fn update_policy(&self, patch: PolicyPatch) -> Result<ProfilePolicy, CoreError> {
		self.ensure_running()?;
		let current = self.policy.read().clone();
		let previous_network = current.network.clone();
		let data_root = self.data_root.clone();
		let state_db = Arc::clone(&self.state_db);
		let next = tasks::run_blocking(move || {
			let next = policy::apply_and_validate_patch(&current, &patch, &data_root)?;
			let kvs = policy::patch_to_kvs(&patch)?;
			state_db.write_policy_kvs(&kvs, now_ms())?;
			Ok(next)
		})
		.await?;
		*self.policy.write() = next.clone();
		self.emit_event(CoreEvent::PolicyUpdated {
			policy: next.clone(),
		});
		if next.network != previous_network {
			let mesh = self.mesh.read().clone();
			if let Some(mesh) = mesh {
				if let Err(error) = mesh.reconfigure_network(next.network.clone()) {
					self.emit_log(
						LogLevel::Warn,
						&format!("network policy persisted but reconfigure failed: {error}"),
						None,
					);
				}
			}
		}
		Ok(next)
	}

	/// Re-wrap every `SpaceKey` with a new password and advance `key_epoch`.
	pub async fn rotate_account_password(
		&self,
		req: RotatePasswordRequest,
	) -> Result<RotatePasswordOutcome, CoreError> {
		self.ensure_running()?;
		let canonical_uid = self.canonical_account_uid.clone();
		let state_db = Arc::clone(&self.state_db);
		let (outcome, ark) = tasks::run_blocking(move || {
			rotate_blocking(
				&state_db,
				&canonical_uid,
				&req.old_password,
				&req.new_password,
			)
		})
		.await?;
		let mut guard = self.secrets.lock();
		let Some(secrets) = guard.as_mut() else {
			return Err(CoreError::ShuttingDown);
		};
		secrets.ark = ark;
		secrets.account_key_epoch = outcome.account_key_epoch;
		let material = OpaqueMaterial::from_ark(&secrets.ark).map(Arc::new);
		drop(guard);
		match material {
			Ok(material) => {
				let mesh = self.mesh.read().clone();
				if let Some(mesh) = mesh {
					mesh.update_opaque_material(material);
				}
			}
			Err(error) => self.emit_log(
				LogLevel::Warn,
				&format!("account key rotated but OPAQUE material refresh failed: {error}"),
				None,
			),
		}
		self.emit_event(CoreEvent::AccountKeyRotated {
			account_key_epoch: outcome.account_key_epoch,
		});
		Ok(outcome)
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
		let released_leases = self.teardown_subsystems();
		let lock_released = self.release_lock_and_mark_stopped();

		Ok(ShutdownReport {
			elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
			phase: CorePhase::Stopped,
			released_leases,
			clean: lock_released,
		})
	}

	/// Stop every subsystem and close `state.db` while keeping `.profile.lock`
	/// held so maintenance restore/import can atomically swap files on disk.
	pub(super) fn stop_for_maintenance_swap(&self) {
		let _ = self.teardown_subsystems();
	}

	/// Release `.profile.lock`, transition to `CorePhase::Stopped`, and emit
	/// `PhaseChanged(Stopped)` after a maintenance swap completes or fails.
	pub(super) fn finish_maintenance_shutdown(&self) {
		let _ = self.release_lock_and_mark_stopped();
	}

	fn teardown_subsystems(&self) -> u32 {
		self.lifecycle.begin_shutdown();
		self.emit_phase_changed(CorePhase::Stopping, None);
		self.emit_log(
			LogLevel::Info,
			"core shutdown started",
			phase_fields(CorePhase::Stopping, self.instance_id),
		);

		// Tear the mesh down first so no network callback can outlive the Core.
		let mesh = self.mesh.write().take();
		if let Some(mesh) = mesh {
			mesh.shutdown();
		}
		// Cancel in-flight lightweight fetches before any subsystem teardown.
		self.active_fetches.lock().clear();
		self.tasks.shutdown();
		self.exports.release_all();
		let released_leases = self.blobs.release_all();
		// Close the state.db writer thread before releasing `.profile.lock`.
		self.state_db.shutdown();
		drop(self.secrets.lock().take());
		released_leases
	}

	fn release_lock_and_mark_stopped(&self) -> bool {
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
		lock_released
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

	pub(super) fn ensure_running(&self) -> Result<(), CoreError> {
		if self.lifecycle.is_shutting_down() {
			Err(CoreError::ShuttingDown)
		} else {
			Ok(())
		}
	}

	pub(super) fn is_shutting_down(&self) -> bool {
		self.lifecycle.is_shutting_down()
	}

	/// Clone the default `SpaceKey` for one write transaction.
	pub(super) fn default_space_key(&self) -> Result<SpaceKey, CoreError> {
		let guard = self.secrets.lock();
		let Some(secrets) = guard.as_ref() else {
			return Err(CoreError::ShuttingDown);
		};
		secrets.default_space_key()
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

	pub(super) fn emit_event(&self, event: CoreEvent) {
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

	/// Emit one structured log record attributed to `module` (mesh callbacks).
	pub(super) fn emit_log_with_module(&self, level: LogLevel, module: &str, message: &str) {
		let record = LogRecord {
			ts_ms: now_ms(),
			level,
			source: LogSource::Core,
			module: module.to_owned(),
			trace_id: None,
			profile_id: Some(self.profile_id.clone()),
			message: message.to_owned(),
			fields_json: None,
		};
		self.log_sink.on_log_batch(vec![record]);
	}
}

/// Start the iroh mesh on the Core-owned runtime. Any network failure is
/// recorded and moves the Core to `Degraded`; local features keep working.
fn start_mesh(
	core: &Arc<Core>,
	device_seed: Zeroizing<[u8; 32]>,
	opaque_material: Arc<OpaqueMaterial>,
) {
	let network = core.policy.read().network.clone();
	let bridge: Arc<dyn MeshCallbacks> = Arc::new(CoreMeshBridge::new(
		Arc::downgrade(core),
		core.canonical_account_uid.clone(),
		core.device_name.clone(),
	));
	let config = MeshStartConfig {
		endpoint_id_hex: core.endpoint_id.clone(),
		device_seed,
		opaque_material,
		network_policy: network.clone(),
		allow_http_relay: allow_http_relay(&network),
	};
	match MeshManager::start(
		config,
		Arc::clone(&core.state_db),
		Arc::clone(&core.blobs),
		Arc::clone(&core.hlc),
		core.tasks.clone(),
		bridge,
	) {
		Ok(mesh) => {
			*core.mesh.write() = Some(mesh);
			core.lifecycle.set_phase(CorePhase::Running);
			core.emit_phase_changed(CorePhase::Running, None);
			core.emit_log(
				LogLevel::Info,
				"core started",
				phase_fields(CorePhase::Running, core.instance_id),
			);
		}
		Err(error) => {
			core.lifecycle.set_phase(CorePhase::Degraded);
			core.emit_phase_changed(CorePhase::Degraded, Some("network".to_owned()));
			core.emit_log(
				LogLevel::Warn,
				&format!("network startup failed; continuing in Degraded: {error}"),
				phase_fields(CorePhase::Degraded, core.instance_id),
			);
		}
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
	path::validate_profile_id(&config.profile_id)
		.map_err(|reason| CoreError::InvalidArgument { reason })?;
	path::validate_abs_dir(&config.data_root)
		.map(|_| ())
		.map_err(|reason| CoreError::InvalidArgument { reason })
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
