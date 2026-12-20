use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};

use crate::api::error::CoreError;
use crate::api::types::{BlobLeaseInfo, BlobOpenKind, BlobReceipt};
use crate::runtime::budget::{
	CB_DATA_MAX_INGEST_BYTES, INGEST_LEASE_TTL_MS, MAX_INGEST_LEASES, MAX_READ_LEASES,
	READ_LEASE_TTL_MS,
};
use crate::runtime::health::HealthCounters;
use crate::store::{
	is_blob_file_name, is_staging_temp_file_name, mtime_ms, scan_cached_bytes, TempFileGuard,
};
use crate::util::hash::{Blake3Hash, Blake3Hasher};
use crate::util::id::new_uuid_v7;
use crate::util::time::now_ms;

const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const STAGING_SUBDIR: &str = "staging";

#[derive(Clone, Copy, PartialEq, Eq)]
enum LeaseKind {
	Ingest,
	Read,
}

struct LeaseRecord {
	kind: LeaseKind,
	path: PathBuf,
	size_bytes: u64,
	blake3_hex: String,
	expires_ms: i64,
}

pub struct BlobStore {
	blobs_dir: PathBuf,
	previews_dir: PathBuf,
	staging_dir: PathBuf,
	health: Arc<HealthCounters>,
	leases: RwLock<HashMap<u64, LeaseRecord>>,
	next_lease_id: AtomicU64,
	ingest_write_lock: Mutex<()>,
}

impl BlobStore {
	pub fn new(profile_dir: &Path, health: Arc<HealthCounters>) -> Result<Self, CoreError> {
		let blobs_dir = profile_dir.join("blobs");
		let previews_dir = profile_dir.join("previews");
		let staging_dir = profile_dir.join(STAGING_SUBDIR);
		for dir in [&blobs_dir, &previews_dir, &staging_dir] {
			fs::create_dir_all(dir).map_err(|error| {
				CoreError::io(format!("create blob directory {}", dir.display()), error)
			})?;
		}
		let cached_bytes = scan_cached_bytes(&blobs_dir)?;
		health.set_blob_cache_bytes(cached_bytes);
		Ok(Self {
			blobs_dir,
			previews_dir,
			staging_dir,
			health,
			leases: RwLock::new(HashMap::new()),
			next_lease_id: AtomicU64::new(0),
			ingest_write_lock: Mutex::new(()),
		})
	}

	pub fn ingest_bytes(&self, data: &[u8]) -> Result<BlobReceipt, CoreError> {
		let size_bytes = data.len() as u64;
		if size_bytes > CB_DATA_MAX_INGEST_BYTES {
			return Err(CoreError::TooLarge {
				limit_bytes: CB_DATA_MAX_INGEST_BYTES,
				actual_bytes: size_bytes,
			});
		}
		let hash = crate::util::hash::blake3_hash(data);
		let hex = hash.to_hex();
		let target = self.blob_path(&hex);
		let _write_guard = self.ingest_write_lock.lock();
		let created = self.persist_bytes(&target, &hex, data)?;
		if created {
			self.health.add_blob_cache_bytes(size_bytes);
			self.health.record_blob_ingest();
		} else {
			self.health.record_blob_dedup_hit(size_bytes);
		}
		self.record_ingest_lease(target, hash, size_bytes)
	}

	pub fn ingest_file(&self, path: &Path) -> Result<BlobReceipt, CoreError> {
		let metadata = fs::metadata(path).map_err(|error| {
			CoreError::io(format!("stat ingestion source {}", path.display()), error)
		})?;
		if !metadata.is_file() {
			return Err(CoreError::InvalidArgument {
				reason: "ingestion source is not a regular file".to_owned(),
			});
		}
		if metadata.len() > CB_DATA_MAX_INGEST_BYTES {
			return Err(CoreError::TooLarge {
				limit_bytes: CB_DATA_MAX_INGEST_BYTES,
				actual_bytes: metadata.len(),
			});
		}

		let mut source = File::open(path).map_err(|error| {
			CoreError::io(format!("open ingestion source {}", path.display()), error)
		})?;
		let temp_path = self
			.staging_dir
			.join(format!("ingest-{}.tmp", new_uuid_v7()));
		let mut guard = TempFileGuard::new(temp_path.clone());
		let mut output = OpenOptions::new()
			.write(true)
			.create_new(true)
			.open(&temp_path)
			.map_err(|error| {
				CoreError::io(format!("create staged blob {}", temp_path.display()), error)
			})?;

		let mut hasher = Blake3Hasher::new();
		let mut buffer = vec![0u8; STREAM_CHUNK_BYTES];
		let mut size_bytes: u64 = 0;
		loop {
			let read = source.read(&mut buffer).map_err(|error| {
				CoreError::io(format!("read ingestion source {}", path.display()), error)
			})?;
			if read == 0 {
				break;
			}
			size_bytes = size_bytes.saturating_add(read as u64);
			if size_bytes > CB_DATA_MAX_INGEST_BYTES {
				return Err(CoreError::TooLarge {
					limit_bytes: CB_DATA_MAX_INGEST_BYTES,
					actual_bytes: size_bytes,
				});
			}
			hasher.update(&buffer[..read]);
			output.write_all(&buffer[..read]).map_err(|error| {
				CoreError::io(format!("write staged blob {}", temp_path.display()), error)
			})?;
		}
		output.sync_all().map_err(|error| {
			CoreError::io(format!("sync staged blob {}", temp_path.display()), error)
		})?;
		drop(output);

		let hash = hasher.finalize();
		let hex = hash.to_hex();
		let target = self.blob_path(&hex);
		let _write_guard = self.ingest_write_lock.lock();
		let created = if target.is_file() {
			fs::remove_file(&temp_path).map_err(|error| {
				CoreError::io(
					format!("remove staged duplicate {}", temp_path.display()),
					error,
				)
			})?;
			guard.disarm();
			false
		} else {
			let parent = target.parent().ok_or_else(|| CoreError::Internal {
				reason: "blob target has no parent directory".to_owned(),
			})?;
			fs::create_dir_all(parent).map_err(|error| {
				CoreError::io(format!("create blob shard {}", parent.display()), error)
			})?;
			fs::rename(&temp_path, &target).map_err(|error| {
				CoreError::io(format!("publish blob {}", target.display()), error)
			})?;
			guard.disarm();
			true
		};
		if created {
			self.health.add_blob_cache_bytes(size_bytes);
			self.health.record_blob_ingest();
		} else {
			self.health.record_blob_dedup_hit(size_bytes);
		}
		self.record_ingest_lease(target, hash, size_bytes)
	}

	pub fn open_blob_path(
		&self,
		blake3: [u8; 32],
		kind: BlobOpenKind,
	) -> Result<BlobLeaseInfo, CoreError> {
		let hex = Blake3Hash::from_bytes(blake3).to_hex();
		let path = match kind {
			BlobOpenKind::Default => self.blob_path(&hex),
			BlobOpenKind::Preview => self.preview_path(&hex),
		};
		let metadata = match fs::metadata(&path) {
			Ok(metadata) => metadata,
			Err(error) if error.kind() == io::ErrorKind::NotFound => {
				return Err(CoreError::NotFound {
					reason: format!("blob not found: {hex}"),
				});
			}
			Err(error) => {
				return Err(CoreError::io(
					format!("stat blob {}", path.display()),
					error,
				));
			}
		};
		if !metadata.is_file() {
			return Err(CoreError::NotFound {
				reason: format!("blob is not a regular file: {hex}"),
			});
		}
		let size_bytes = metadata.len();

		let now = now_ms();
		let mut leases = self.leases.write();
		self.purge_expired(&mut leases, now);
		let active_read = leases
			.values()
			.filter(|lease| lease.kind == LeaseKind::Read)
			.count();
		if active_read >= MAX_READ_LEASES as usize {
			return Err(CoreError::Busy {
				reason: format!("read lease limit reached ({MAX_READ_LEASES})"),
			});
		}
		let lease_id = self.next_lease_id.fetch_add(1, Ordering::Relaxed) + 1;
		leases.insert(
			lease_id,
			LeaseRecord {
				kind: LeaseKind::Read,
				path: path.clone(),
				size_bytes,
				blake3_hex: hex,
				expires_ms: now.saturating_add(READ_LEASE_TTL_MS),
			},
		);
		self.health.inc_active_read_leases();
		self.health.record_blob_read(size_bytes);
		drop(leases);
		Ok(BlobLeaseInfo {
			lease_id,
			path,
			size_bytes,
		})
	}

	pub fn read_lease_path(&self, lease_id: u64) -> Result<(PathBuf, u64), CoreError> {
		let now = now_ms();
		let mut leases = self.leases.write();
		self.purge_expired(&mut leases, now);
		match leases.get(&lease_id) {
			Some(lease) if lease.kind == LeaseKind::Read => {
				Ok((lease.path.clone(), lease.size_bytes))
			}
			_ => Err(CoreError::NotFound {
				reason: format!("read lease not found: {lease_id}"),
			}),
		}
	}

	pub fn release_lease(&self, lease_id: u64) -> bool {
		let now = now_ms();
		let mut leases = self.leases.write();
		self.purge_expired(&mut leases, now);
		match leases.remove(&lease_id) {
			Some(lease) => {
				self.decrement_lease_counter(lease.kind);
				true
			}
			None => false,
		}
	}

	pub fn release_all(&self) -> u32 {
		let mut leases = self.leases.write();
		let mut released = 0u32;
		for (_, lease) in leases.drain() {
			self.decrement_lease_counter(lease.kind);
			released = released.saturating_add(1);
		}
		released
	}

	pub fn verify_ingest_lease(
		&self,
		lease_id: u64,
		expected_blake3_hex: &str,
		expected_size: u64,
	) -> Result<(), CoreError> {
		let now = now_ms();
		let mut leases = self.leases.write();
		self.purge_expired(&mut leases, now);
		let reason = match leases.get(&lease_id) {
			None => "lease not found or expired",
			Some(lease) if lease.kind != LeaseKind::Ingest => "lease is not an ingest lease",
			Some(lease) if lease.blake3_hex != expected_blake3_hex => "lease blake3 hex mismatch",
			Some(lease) if lease.size_bytes != expected_size => "lease size mismatch",
			Some(lease) if !lease.path.is_file() => "leased blob file is missing",
			Some(_) => return Ok(()),
		};
		Err(CoreError::IngestLeaseInvalid {
			lease_id,
			reason: reason.to_owned(),
		})
	}

	pub fn consume_ingest_leases(&self, lease_ids: &[u64]) {
		let now = now_ms();
		let mut leases = self.leases.write();
		self.purge_expired(&mut leases, now);
		for &lease_id in lease_ids {
			let is_ingest = leases
				.get(&lease_id)
				.is_some_and(|lease| lease.kind == LeaseKind::Ingest);
			if is_ingest && leases.remove(&lease_id).is_some() {
				self.health.dec_active_ingest_leases();
			}
		}
	}

	pub fn is_blob_leased(&self, blake3_hex: &str) -> bool {
		let now = now_ms();
		let mut leases = self.leases.write();
		self.purge_expired(&mut leases, now);
		leases.values().any(|lease| lease.blake3_hex == blake3_hex)
	}

	pub fn blob_file_if_exists(&self, blake3_hex: &str) -> Option<PathBuf> {
		let valid = is_blob_file_name(blake3_hex);
		let path = valid.then(|| self.blob_path(blake3_hex))?;
		path.is_file().then_some(path)
	}

	/// Allocate a unique temporary file path inside `staging/` for verified downloads.
	pub fn staging_temp_path(&self, prefix: &str) -> PathBuf {
		self.staging_dir
			.join(format!("{prefix}-{}.tmp", new_uuid_v7()))
	}

	/// Atomically publish a pre-verified temporary file into `blobs/<hash>` without
	/// creating an ingest lease (used by verified `cb/blob/1` Lazy Fetch).
	pub fn commit_verified_temp_file(
		&self,
		temp_path: &Path,
		hash: Blake3Hash,
		size_bytes: u64,
	) -> Result<(), CoreError> {
		let hex = hash.to_hex();
		let target = self.blob_path(&hex);
		let _write_guard = self.ingest_write_lock.lock();
		if target.is_file() {
			let _ = fs::remove_file(temp_path);
			return Ok(());
		}
		let parent = target.parent().ok_or_else(|| CoreError::Internal {
			reason: "blob target has no parent directory".to_owned(),
		})?;
		fs::create_dir_all(parent).map_err(|error| {
			CoreError::io(format!("create blob shard {}", parent.display()), error)
		})?;
		fs::rename(temp_path, &target)
			.map_err(|error| CoreError::io(format!("publish blob {}", target.display()), error))?;
		self.health.add_blob_cache_bytes(size_bytes);
		Ok(())
	}

	pub fn delete_blob_file(&self, blake3_hex: &str) -> Result<u64, CoreError> {
		if !is_blob_file_name(blake3_hex) || self.is_blob_leased(blake3_hex) {
			return Ok(0);
		}
		let path = self.blob_path(blake3_hex);
		let size = match fs::metadata(&path) {
			Ok(metadata) if metadata.is_file() => metadata.len(),
			Ok(_) => return Ok(0),
			Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
			Err(error) => {
				return Err(CoreError::io(
					format!("stat blob {}", path.display()),
					error,
				));
			}
		};
		fs::remove_file(&path)
			.map_err(|error| CoreError::io(format!("delete blob {}", path.display()), error))?;
		let _ = fs::remove_file(self.outboard_path(blake3_hex));
		self.health.sub_blob_cache_bytes(size);
		Ok(size)
	}

	pub fn purge_expired_staging_temp_files(&self) -> Result<(u32, u64), CoreError> {
		let now = now_ms();
		let leased: HashSet<PathBuf> = {
			let leases = self.leases.read();
			leases
				.values()
				.filter(|lease| lease.expires_ms > now)
				.map(|lease| lease.path.clone())
				.collect()
		};
		let entries = match fs::read_dir(&self.staging_dir) {
			Ok(entries) => entries,
			Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((0, 0)),
			Err(error) => {
				return Err(CoreError::io(
					format!("scan staging directory {}", self.staging_dir.display()),
					error,
				));
			}
		};
		let mut removed = 0u32;
		let mut bytes_freed = 0u64;
		for entry in entries.flatten() {
			let Ok(file_type) = entry.file_type() else {
				continue;
			};
			if !file_type.is_file() {
				continue;
			}
			let path = entry.path();
			let name = entry.file_name();
			let Some(name) = name.to_str() else {
				continue;
			};
			if !is_staging_temp_file_name(name) || leased.contains(&path) {
				continue;
			}
			let Ok(metadata) = entry.metadata() else {
				continue;
			};
			let Some(modified_ms) = mtime_ms(&metadata) else {
				continue;
			};
			if now.saturating_sub(modified_ms) < INGEST_LEASE_TTL_MS {
				continue;
			}
			if fs::remove_file(&path).is_ok() {
				removed = removed.saturating_add(1);
				bytes_freed = bytes_freed.saturating_add(metadata.len());
			}
		}
		Ok((removed, bytes_freed))
	}

	fn blob_path(&self, hex: &str) -> PathBuf {
		self.blobs_dir.join(&hex[..2]).join(hex)
	}

	fn preview_path(&self, hex: &str) -> PathBuf {
		self.previews_dir
			.join(&hex[..2])
			.join(format!("{hex}.webp"))
	}

	fn outboard_path(&self, hex: &str) -> PathBuf {
		let root = self.blobs_dir.parent().unwrap_or(self.blobs_dir.as_path());
		root.join("outboard")
			.join(&hex[..2])
			.join(format!("{hex}.obao"))
	}

	fn persist_bytes(&self, target: &Path, hex: &str, data: &[u8]) -> Result<bool, CoreError> {
		if target.is_file() {
			return Ok(false);
		}
		let parent = target.parent().ok_or_else(|| CoreError::Internal {
			reason: "blob target has no parent directory".to_owned(),
		})?;
		fs::create_dir_all(parent).map_err(|error| {
			CoreError::io(format!("create blob shard {}", parent.display()), error)
		})?;
		let temp_path = parent.join(format!("{hex}.tmp.{}", new_uuid_v7()));
		let mut guard = TempFileGuard::new(temp_path.clone());

		let mut file = OpenOptions::new()
			.write(true)
			.create_new(true)
			.open(&temp_path)
			.map_err(|error| {
				CoreError::io(
					format!("create temporary blob {}", temp_path.display()),
					error,
				)
			})?;
		file.write_all(data).map_err(|error| {
			CoreError::io(
				format!("write temporary blob {}", temp_path.display()),
				error,
			)
		})?;
		file.sync_all().map_err(|error| {
			CoreError::io(
				format!("sync temporary blob {}", temp_path.display()),
				error,
			)
		})?;
		drop(file);

		match fs::rename(&temp_path, target) {
			Ok(()) => {
				guard.disarm();
				Ok(true)
			}
			Err(error) => {
				drop(guard);
				if target.is_file() {
					Ok(false)
				} else {
					Err(CoreError::io(
						format!("publish blob {}", target.display()),
						error,
					))
				}
			}
		}
	}

	fn record_ingest_lease(
		&self,
		path: PathBuf,
		hash: Blake3Hash,
		size_bytes: u64,
	) -> Result<BlobReceipt, CoreError> {
		let now = now_ms();
		let mut leases = self.leases.write();
		self.purge_expired(&mut leases, now);
		let active_ingest = leases
			.values()
			.filter(|lease| lease.kind == LeaseKind::Ingest)
			.count();
		if active_ingest >= MAX_INGEST_LEASES as usize {
			return Err(CoreError::Busy {
				reason: format!("ingest lease limit reached ({MAX_INGEST_LEASES})"),
			});
		}
		let lease_id = self.next_lease_id.fetch_add(1, Ordering::Relaxed) + 1;
		leases.insert(
			lease_id,
			LeaseRecord {
				kind: LeaseKind::Ingest,
				path,
				size_bytes,
				blake3_hex: hash.to_hex(),
				expires_ms: now.saturating_add(INGEST_LEASE_TTL_MS),
			},
		);
		self.health.inc_active_ingest_leases();
		Ok(BlobReceipt {
			lease_id,
			blake3: *hash.as_bytes(),
			size_bytes,
			durable: true,
		})
	}

	fn purge_expired(&self, leases: &mut HashMap<u64, LeaseRecord>, now: i64) {
		let mut expired_ingest = 0u32;
		let mut expired_read = 0u32;
		leases.retain(|_, lease| {
			if lease.expires_ms > now {
				return true;
			}
			match lease.kind {
				LeaseKind::Ingest => expired_ingest += 1,
				LeaseKind::Read => expired_read += 1,
			}
			false
		});
		for _ in 0..expired_ingest {
			self.health.dec_active_ingest_leases();
		}
		for _ in 0..expired_read {
			self.health.dec_active_read_leases();
		}
	}

	fn decrement_lease_counter(&self, kind: LeaseKind) {
		match kind {
			LeaseKind::Ingest => self.health.dec_active_ingest_leases(),
			LeaseKind::Read => self.health.dec_active_read_leases(),
		}
	}
}
