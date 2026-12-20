//! Clipboard domain methods on [`Core`]: ingest, history, search, lazy fetch
//! handles, pin/delete/evict, exports and the real four-scope GC pass.
//!
//! Every state change is committed by a single store transaction first; events
//! are emitted only after that commit succeeds (§4.7.4 / §4.7.5).

use std::sync::Arc;

use crate::api::clipboard_types::{
	ClipboardMeta, DeleteOutcome, EvictOutcome, ExportLease, FetchFailureReason, FetchHandle,
	FetchRequest, HistoryPage, HistoryQuery, IngestOutcome, ItemKind, ItemPinOutcome,
	RepresentationState, SearchPage, SearchQuery,
};
use crate::api::core::Core;
use crate::api::error::CoreError;
use crate::api::events::CoreEvent;
use crate::api::types::{GcReport, GcScope, GcScopeReport};
use crate::domain::clipboard::validate_clipboard_meta;
use crate::domain::gc::{tx_gc_cache_and_orphans, tx_gc_history, tx_gc_tombstones};
use crate::identity::space::DEFAULT_SPACE_ID;
use crate::policy::ProfilePolicy;
use crate::runtime::tasks;
use crate::store::clipboard_read::{
	tx_get_item, tx_get_representation, tx_list_history, tx_search_history,
};
use crate::store::clipboard_write::{
	tx_delete_item, tx_evict_item_local_cache, tx_ingest_local_item, tx_set_item_pinned,
};
use crate::sync::tombstone_purge_cutoff_ms;
use crate::util::id::new_uuid_v7;
use crate::util::time::now_ms;

impl Core {
	/// Assemble one local clipboard item from data-plane-ingested lease
	/// representations. Any failure leaves every ingest lease unconsumed.
	pub async fn ingest_clipboard_meta(
		&self,
		meta: ClipboardMeta,
	) -> Result<IngestOutcome, CoreError> {
		self.ensure_running()?;
		let policy = self.policy.read().clone();
		let validated = validate_clipboard_meta(meta, &policy)?;
		for representation in &validated.representations {
			self.blobs.verify_ingest_lease(
				representation.ingest_lease_id,
				&representation.blake3_hex,
				representation.size_bytes,
			)?;
		}
		let lease_ids: Vec<u64> = validated
			.representations
			.iter()
			.map(|representation| representation.ingest_lease_id)
			.collect();
		let total_bytes = validated.total_bytes;
		let representation_count =
			u32::try_from(validated.representations.len()).unwrap_or(u32::MAX);
		let over_soft_limit = validated.over_soft_limit;
		let item_id = new_uuid_v7();
		let hlc = self.hlc.send();
		let now = now_ms();
		let space_key = self.default_space_key()?;
		let state_db = Arc::clone(&self.state_db);
		let origin = self.endpoint_id.clone();
		let write_item_id = item_id.clone();
		let item = tasks::run_blocking(move || {
			state_db.run_write_tx(move |tx| {
				tx_ingest_local_item(
					tx,
					DEFAULT_SPACE_ID,
					&space_key,
					&origin,
					hlc,
					now,
					&write_item_id,
					&validated,
				)
			})
		})
		.await?;
		// The item is durable now: consuming the leases can no longer lose data.
		self.blobs.consume_ingest_leases(&lease_ids);
		self.notify_local_oplog_changed();
		self.health.record_clipboard_ingest(total_bytes);
		self.emit_event(CoreEvent::ItemAdded { item });
		Ok(IngestOutcome {
			item_id,
			total_bytes,
			representation_count,
			over_soft_limit,
		})
	}

	/// One keyset page of live history, newest first.
	pub async fn list_history(&self, query: HistoryQuery) -> Result<HistoryPage, CoreError> {
		self.ensure_running()?;
		let state_db = Arc::clone(&self.state_db);
		tasks::run_blocking(move || state_db.run_read_tx(|tx| tx_list_history(tx, &query))).await
	}

	/// FTS5 trigram search driven by the policy's candidate window.
	pub async fn search_history(&self, query: SearchQuery) -> Result<SearchPage, CoreError> {
		self.ensure_running()?;
		let default_window = self.policy.read().search.candidate_window;
		let state_db = Arc::clone(&self.state_db);
		tasks::run_blocking(move || {
			state_db.run_read_tx(|tx| tx_search_history(tx, &query, default_window))
		})
		.await
	}

	/// Ensure one representation is locally readable, or accept a lazy fetch.
	///
	/// Already-ready blobs return immediately with `already_ready = true` and
	/// emit no terminal event. Otherwise the returned `fetch_id` receives
	/// exactly one `RepresentationReady`/`FetchFailed` event strictly after
	/// this call returns; the real `cb/blob/1` transfer runs on the Core runtime.
	pub async fn ensure_representation_ready(
		self: &Arc<Self>,
		req: FetchRequest,
	) -> Result<FetchHandle, CoreError> {
		self.ensure_running()?;
		let state_db = Arc::clone(&self.state_db);
		let lookup_item_id = req.item_id.clone();
		let rep_index = req.rep_index;
		let representation = tasks::run_blocking(move || {
			state_db.run_read_tx(|tx| tx_get_representation(tx, &lookup_item_id, rep_index))
		})
		.await?;
		let fetch_id = new_uuid_v7();
		let already_ready = representation.state == RepresentationState::Ready
			&& self
				.blobs
				.blob_file_if_exists(&representation.blake3_hex)
				.is_some();
		let handle = FetchHandle {
			fetch_id: fetch_id.clone(),
			item_id: req.item_id.clone(),
			rep_index: req.rep_index,
			blake3_hex: representation.blake3_hex.clone(),
			size_bytes: representation.size_bytes,
			already_ready,
		};
		if !already_ready {
			self.active_fetches.lock().insert(fetch_id.clone());
			let core = Arc::clone(self);
			let task_fetch_id = fetch_id.clone();
			let task_item_id = req.item_id.clone();
			let task_blake3_hex = representation.blake3_hex.clone();
			let task_size_bytes = representation.size_bytes;
			let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
			drop(self.tasks.spawn(async move {
				// Barrier: the terminal event may only be dispatched after the
				// `ensure_representation_ready` call returned its `FetchHandle`.
				if release_rx.await.is_err() {
					return;
				}
				tokio::task::yield_now().await;
				run_lazy_fetch(
					core,
					task_fetch_id,
					task_item_id,
					rep_index,
					task_blake3_hex,
					task_size_bytes,
				)
				.await;
			}));
			let _ = release_tx.send(());
		}
		Ok(handle)
	}

	/// Cancel one in-flight fetch waiter. Idempotent.
	pub fn cancel_fetch(&self, fetch_id: String) -> Result<bool, CoreError> {
		self.ensure_running()?;
		Ok(self.active_fetches.lock().remove(&fetch_id))
	}

	/// Pin or unpin a live item, emitting `ItemUpdated` only on a real change.
	pub async fn set_item_pinned(
		&self,
		item_id: String,
		pinned: bool,
	) -> Result<ItemPinOutcome, CoreError> {
		self.ensure_running()?;
		let space_key = self.default_space_key()?;
		let hlc = self.hlc.send();
		let now = now_ms();
		let state_db = Arc::clone(&self.state_db);
		let origin = self.endpoint_id.clone();
		let (outcome, item) = tasks::run_blocking(move || {
			state_db.run_write_tx(move |tx| {
				tx_set_item_pinned(
					tx,
					DEFAULT_SPACE_ID,
					&space_key,
					&origin,
					hlc,
					now,
					&item_id,
					pinned,
				)
			})
		})
		.await?;
		if !outcome.changed {
			return Ok(outcome);
		}
		self.notify_local_oplog_changed();
		if let Some(item) = item {
			self.emit_event(CoreEvent::ItemUpdated { item });
		}
		Ok(outcome)
	}

	/// Soft-delete a live item as a syncable tombstone and emit `ItemDeleted`.
	pub async fn delete_item(&self, item_id: String) -> Result<DeleteOutcome, CoreError> {
		self.ensure_running()?;
		let space_key = self.default_space_key()?;
		let hlc = self.hlc.send();
		let now = now_ms();
		let state_db = Arc::clone(&self.state_db);
		let origin = self.endpoint_id.clone();
		let outcome = tasks::run_blocking(move || {
			state_db.run_write_tx(move |tx| {
				tx_delete_item(
					tx,
					DEFAULT_SPACE_ID,
					&space_key,
					&origin,
					hlc,
					now,
					&item_id,
				)
			})
		})
		.await?;
		if !outcome.already_deleted {
			self.notify_local_oplog_changed();
			self.emit_event(CoreEvent::ItemDeleted {
				item_id: outcome.item_id.clone(),
				tombstone_hlc_ts_ms: outcome.tombstone_hlc_ts_ms,
				tombstone_hlc_counter: outcome.tombstone_hlc_counter,
			});
		}
		Ok(outcome)
	}

	/// Clear one item's unshared remote-cache blobs, delete their files outside
	/// the transaction, then emit `ItemUpdated` when anything was evicted.
	pub async fn evict_item_local_cache(&self, item_id: String) -> Result<EvictOutcome, CoreError> {
		self.ensure_running()?;
		let state_db = Arc::clone(&self.state_db);
		let blobs = Arc::clone(&self.blobs);
		let target_item = item_id.clone();
		let (mut outcome, files) = tasks::run_blocking(move || {
			state_db.run_write_tx(move |tx| {
				tx_evict_item_local_cache(tx, &target_item, |hash| blobs.is_blob_leased(hash))
			})
		})
		.await?;
		let mut freed_bytes = 0u64;
		for hash in &files {
			freed_bytes = freed_bytes.saturating_add(self.blobs.delete_blob_file(hash)?);
		}
		outcome.freed_bytes = freed_bytes;
		if outcome.evicted_blobs > 0 {
			let state_db = Arc::clone(&self.state_db);
			let updated_item = item_id.clone();
			let item = tasks::run_blocking(move || {
				state_db.run_read_tx(|tx| tx_get_item(tx, &updated_item))
			})
			.await?;
			if let Some(item) = item {
				self.emit_event(CoreEvent::ItemUpdated { item });
			}
		}
		Ok(outcome)
	}

	/// Materialize a `file_list` item's ready representations under a fresh
	/// `exports/<export_id>/` directory.
	pub async fn materialize_item_export(&self, item_id: String) -> Result<ExportLease, CoreError> {
		self.ensure_running()?;
		let state_db = Arc::clone(&self.state_db);
		let lookup_id = item_id.clone();
		let item =
			tasks::run_blocking(move || state_db.run_read_tx(|tx| tx_get_item(tx, &lookup_id)))
				.await?
				.ok_or(CoreError::ItemNotFound { item_id })?;
		if item.kind != ItemKind::FileList {
			return Err(CoreError::InvalidArgument {
				reason: "only file_list items can be materialized as exports".to_owned(),
			});
		}
		let mut files = Vec::with_capacity(item.representations.len());
		for representation in &item.representations {
			if representation.state != RepresentationState::Ready {
				return Err(CoreError::BlobIncomplete {
					blake3_hex: representation.blake3_hex.clone(),
				});
			}
			let Some(rel_name) = representation.rel_name.clone() else {
				return Err(CoreError::InvalidArgument {
					reason: format!(
						"file_list representation {} has no rel_name",
						representation.rep_index
					),
				});
			};
			let Some(source) = self.blobs.blob_file_if_exists(&representation.blake3_hex) else {
				return Err(CoreError::BlobIncomplete {
					blake3_hex: representation.blake3_hex.clone(),
				});
			};
			files.push((
				representation.rep_index,
				rel_name,
				source,
				representation.size_bytes,
			));
		}
		let exports = Arc::clone(&self.exports);
		let export_item_id = item.item_id;
		tasks::run_blocking(move || exports.materialize_export(&export_item_id, &files)).await
	}

	/// Remove one export directory. Idempotent, including after shutdown.
	pub fn release_export(&self, export_id: String) -> Result<(), CoreError> {
		self.exports.release_export(&export_id)
	}

	/// Real four-scope maintenance pass. `GcScope::All` runs cache, history,
	/// tombstones and staging in that order.
	pub async fn trigger_gc(&self, scope: GcScope) -> Result<GcReport, CoreError> {
		self.ensure_running()?;
		tokio::task::yield_now().await;
		self.ensure_running()?;

		let policy = self.policy.read().clone();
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
			match scope {
				GcScope::History => {
					report.items_tombstoned = self.gc_history(&policy).await?;
				}
				GcScope::Tombstones => {
					report.tombstones_purged = self.gc_tombstones().await?;
				}
				GcScope::Cache => {
					let (evicted, deleted, bytes_freed) = self.gc_cache(&policy).await?;
					report.blobs_evicted = evicted;
					report.blobs_deleted = deleted;
					report.bytes_freed = bytes_freed;
				}
				GcScope::Staging => {
					let (files_removed, bytes_freed) =
						self.blobs.purge_expired_staging_temp_files()?;
					report.staging_files_removed = files_removed;
					report.bytes_freed = bytes_freed;
				}
				GcScope::All => {}
			}
			let elapsed_ms = i64::saturating_sub(now_ms(), scope_started);
			report.elapsed_ms = u64::try_from(elapsed_ms).unwrap_or(0);
			total_bytes_freed = total_bytes_freed.saturating_add(report.bytes_freed);
			reports.push(report);
		}

		let elapsed_ms = i64::saturating_sub(now_ms(), started);
		self.health.record_gc_run(total_bytes_freed);
		Ok(GcReport {
			scopes: reports,
			elapsed_ms: u64::try_from(elapsed_ms).unwrap_or(0),
			total_bytes_freed,
		})
	}

	fn take_active_fetch(&self, fetch_id: &str) -> bool {
		self.active_fetches.lock().remove(fetch_id)
	}

	async fn gc_history(&self, policy: &ProfilePolicy) -> Result<u32, CoreError> {
		let space_key = self.default_space_key()?;
		let state_db = Arc::clone(&self.state_db);
		let origin = self.endpoint_id.clone();
		let hlc = Arc::clone(&self.hlc);
		let now = now_ms();
		let max_items = policy.history.max_items;
		let max_age_days = policy.history.max_age_days;
		tasks::run_blocking(move || {
			state_db.run_write_tx(move |tx| {
				tx_gc_history(
					tx,
					DEFAULT_SPACE_ID,
					&space_key,
					&origin,
					&hlc,
					now,
					max_items,
					max_age_days,
				)
			})
		})
		.await
	}

	async fn gc_tombstones(&self) -> Result<u32, CoreError> {
		let state_db = Arc::clone(&self.state_db);
		let now = now_ms();
		tasks::run_blocking(move || {
			state_db.run_write_tx(move |tx| tx_gc_tombstones(tx, tombstone_purge_cutoff_ms(now)))
		})
		.await
	}

	async fn gc_cache(&self, policy: &ProfilePolicy) -> Result<(u32, u32, u64), CoreError> {
		let state_db = Arc::clone(&self.state_db);
		let blobs = Arc::clone(&self.blobs);
		let cache_max_bytes = policy.cache.max_bytes;
		let (evicted, deleted, files) = tasks::run_blocking(move || {
			state_db.run_write_tx(move |tx| {
				tx_gc_cache_and_orphans(tx, cache_max_bytes, |hash| blobs.is_blob_leased(hash))
			})
		})
		.await?;
		let mut bytes_freed = 0u64;
		for hash in &files {
			bytes_freed = bytes_freed.saturating_add(self.blobs.delete_blob_file(hash)?);
		}
		Ok((evicted, deleted, bytes_freed))
	}
}

/// Run the real `cb/blob/1` Lazy Fetch for one `fetch_id` and deliver exactly
/// one terminal event (`RepresentationReady` or `FetchFailed`) after it returns.
async fn run_lazy_fetch(
	core: Arc<Core>,
	fetch_id: String,
	item_id: String,
	rep_index: u32,
	blake3_hex: String,
	size_bytes: u64,
) {
	let cancel_core = Arc::clone(&core);
	let cancel_fetch_id = fetch_id.clone();
	let cancel_check: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
		cancel_core.is_shutting_down()
			|| !cancel_core.active_fetches.lock().contains(&cancel_fetch_id)
	});
	let mesh = core.mesh.read().clone();
	let result = match mesh {
		Some(mesh) => {
			mesh.fetch_clipboard_blob(
				item_id.clone(),
				blake3_hex.clone(),
				size_bytes,
				cancel_check,
			)
			.await
		}
		None => Err((
			FetchFailureReason::Offline,
			"network unavailable".to_owned(),
		)),
	};
	let still_active = core.take_active_fetch(&fetch_id);
	if core.is_shutting_down() {
		return;
	}
	match result {
		Ok(()) if still_active => core.emit_event(CoreEvent::RepresentationReady {
			fetch_id,
			item_id,
			rep_index,
			blake3_hex,
			size_bytes,
			durable: true,
		}),
		Ok(()) => core.emit_event(CoreEvent::FetchFailed {
			fetch_id,
			item_id,
			rep_index,
			reason: FetchFailureReason::Canceled,
			message: Some("fetch superseded or canceled".to_owned()),
		}),
		Err((reason, message)) => core.emit_event(CoreEvent::FetchFailed {
			fetch_id,
			item_id,
			rep_index,
			reason,
			message: Some(message),
		}),
	}
}
