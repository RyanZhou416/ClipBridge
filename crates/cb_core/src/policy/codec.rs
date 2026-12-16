use std::collections::HashMap;
use std::path::Path;

use serde::de::DeserializeOwned;

use crate::api::error::CoreError;
use crate::api::events::LogLevel;
use crate::policy::defaults::default_policy;
use crate::policy::types::{
	CachePolicy, CapturePolicy, HistoryPolicy, LimitsPolicy, NetworkPolicy, PeersPolicy,
	PolicyPatch, ProfilePolicy, RelayConfig, SearchPolicy, SyncPolicy, TransferPolicy, TrustPolicy,
};

const K_CAPTURE_ENABLED: &str = "capture.enabled";
const K_CAPTURE_MAX_FILES: &str = "capture.max_files_per_list";
const K_LIMITS_SOFT_TEXT: &str = "limits.soft_text_bytes";
const K_LIMITS_SOFT_IMAGE: &str = "limits.soft_image_bytes";
const K_LIMITS_SOFT_FILE_TOTAL: &str = "limits.soft_file_total_bytes";
const K_LIMITS_HARD_TEXT: &str = "limits.hard_text_bytes";
const K_LIMITS_HARD_IMAGE: &str = "limits.hard_image_bytes";
const K_LIMITS_HARD_FILE_TOTAL: &str = "limits.hard_file_total_bytes";
const K_HISTORY_MAX_ITEMS: &str = "history.max_items";
const K_HISTORY_MAX_AGE_DAYS: &str = "history.max_age_days";
const K_CACHE_MAX_BYTES: &str = "cache.max_bytes";
const K_SEARCH_CANDIDATE_WINDOW: &str = "search.candidate_window";
const K_XFER_ACCEPT: &str = "transfer.accept_policy";
const K_XFER_DIR: &str = "transfer.download_dir";
const K_XFER_MAX_FILES: &str = "transfer.max_task_files";
const K_XFER_FILE_BYTES: &str = "transfer.max_task_file_bytes";
const K_XFER_MAX_BYTES: &str = "transfer.max_task_bytes";
const K_XFER_PENDING: &str = "transfer.max_pending_incoming_bytes";
const K_XFER_PARALLEL: &str = "transfer.parallel_files_global";
const K_XFER_DAYS: &str = "transfer.completed_retention_days";
const K_XFER_MAX_RECORDS: &str = "transfer.completed_max_records";
const K_XFER_CONFLICT: &str = "transfer.name_conflict_policy";
const K_TRUST_POLICY: &str = "trust.policy";
const K_SYNC_ENABLED: &str = "sync.enabled";
const K_PEERS_SHARE_TO: &str = "peers.default_share_to";
const K_PEERS_ACCEPT_FROM: &str = "peers.default_accept_from";
const K_NET_MDNS: &str = "network.mdns_enabled";
const K_NET_RELAY_MODE: &str = "network.relay_mode";
const K_NET_RELAY_URLS: &str = "network.relay_custom_urls";
const K_LOG_LEVEL: &str = "log_level";

const BUSINESS_KEY_COUNT: usize = 30;

/// Serialize the complete policy into the 30 business `profile_policy` keys.
pub fn policy_to_kvs(policy: &ProfilePolicy) -> Result<Vec<(String, String)>, CoreError> {
	let mut out = Vec::with_capacity(BUSINESS_KEY_COUNT);
	capture_kvs(&policy.capture, &mut out);
	limits_kvs(&policy.limits, &mut out);
	history_kvs(&policy.history, &mut out);
	cache_kvs(&policy.cache, &mut out);
	search_kvs(&policy.search, &mut out);
	transfer_kvs(&policy.transfer, &mut out)?;
	trust_kvs(&policy.trust, &mut out)?;
	sync_kvs(&policy.sync, &mut out);
	peers_kvs(&policy.peers, &mut out);
	network_kvs(&policy.network, &mut out)?;
	push_json(&mut out, K_LOG_LEVEL, &log_level_name(policy.log_level))?;
	Ok(out)
}

/// Serialize only the sections present in `patch`.
pub fn patch_to_kvs(patch: &PolicyPatch) -> Result<Vec<(String, String)>, CoreError> {
	let mut out = Vec::new();
	if let Some(section) = &patch.capture {
		capture_kvs(section, &mut out);
	}
	if let Some(section) = &patch.limits {
		limits_kvs(section, &mut out);
	}
	if let Some(section) = &patch.history {
		history_kvs(section, &mut out);
	}
	if let Some(section) = &patch.cache {
		cache_kvs(section, &mut out);
	}
	if let Some(section) = &patch.search {
		search_kvs(section, &mut out);
	}
	if let Some(section) = &patch.transfer {
		transfer_kvs(section, &mut out)?;
	}
	if let Some(section) = &patch.trust {
		trust_kvs(section, &mut out)?;
	}
	if let Some(section) = &patch.sync {
		sync_kvs(section, &mut out);
	}
	if let Some(section) = &patch.peers {
		peers_kvs(section, &mut out);
	}
	if let Some(section) = &patch.network {
		network_kvs(section, &mut out)?;
	}
	if let Some(level) = patch.log_level {
		push_json(&mut out, K_LOG_LEVEL, &log_level_name(level))?;
	}
	Ok(out)
}

type KvMap<'a> = HashMap<&'a str, &'a str>;

/// Rebuild the policy from stored keys; missing keys fall back to defaults.
pub fn policy_from_kvs(
	kvs: &[(String, String)],
	data_root: &Path,
) -> Result<ProfilePolicy, CoreError> {
	let map: KvMap<'_> = kvs
		.iter()
		.map(|(key, value)| (key.as_str(), value.as_str()))
		.collect();
	let defaults = default_policy(data_root);
	let mut policy = defaults.clone();
	policy.capture = capture_from(&map, &defaults.capture)?;
	policy.limits = limits_from(&map, &defaults.limits)?;
	policy.history = history_from(&map, &defaults.history)?;
	policy.cache = cache_from(&map, &defaults.cache)?;
	policy.search = search_from(&map, &defaults.search)?;
	policy.transfer = transfer_from(&map, &defaults.transfer)?;
	policy.trust = trust_from(&map, &defaults.trust)?;
	policy.sync = sync_from(&map, &defaults.sync)?;
	policy.peers = peers_from(&map, &defaults.peers)?;
	policy.network = network_from(&map, &defaults.network)?;
	policy.log_level = log_level_from(&map, defaults.log_level)?;
	Ok(policy)
}

fn capture_from(map: &KvMap<'_>, d: &CapturePolicy) -> Result<CapturePolicy, CoreError> {
	Ok(CapturePolicy {
		enabled: get_json(map, K_CAPTURE_ENABLED, d.enabled)?,
		max_files_per_list: get_json(map, K_CAPTURE_MAX_FILES, d.max_files_per_list)?,
	})
}

fn limits_from(map: &KvMap<'_>, d: &LimitsPolicy) -> Result<LimitsPolicy, CoreError> {
	Ok(LimitsPolicy {
		soft_text_bytes: get_json(map, K_LIMITS_SOFT_TEXT, d.soft_text_bytes)?,
		soft_image_bytes: get_json(map, K_LIMITS_SOFT_IMAGE, d.soft_image_bytes)?,
		soft_file_total_bytes: get_json(map, K_LIMITS_SOFT_FILE_TOTAL, d.soft_file_total_bytes)?,
		hard_text_bytes: get_json(map, K_LIMITS_HARD_TEXT, d.hard_text_bytes)?,
		hard_image_bytes: get_json(map, K_LIMITS_HARD_IMAGE, d.hard_image_bytes)?,
		hard_file_total_bytes: get_json(map, K_LIMITS_HARD_FILE_TOTAL, d.hard_file_total_bytes)?,
	})
}

fn history_from(map: &KvMap<'_>, d: &HistoryPolicy) -> Result<HistoryPolicy, CoreError> {
	Ok(HistoryPolicy {
		max_items: get_json(map, K_HISTORY_MAX_ITEMS, d.max_items)?,
		max_age_days: get_json(map, K_HISTORY_MAX_AGE_DAYS, d.max_age_days)?,
	})
}

fn cache_from(map: &KvMap<'_>, d: &CachePolicy) -> Result<CachePolicy, CoreError> {
	Ok(CachePolicy {
		max_bytes: get_json(map, K_CACHE_MAX_BYTES, d.max_bytes)?,
	})
}

fn search_from(map: &KvMap<'_>, d: &SearchPolicy) -> Result<SearchPolicy, CoreError> {
	Ok(SearchPolicy {
		candidate_window: get_json(map, K_SEARCH_CANDIDATE_WINDOW, d.candidate_window)?,
	})
}

fn transfer_from(map: &KvMap<'_>, d: &TransferPolicy) -> Result<TransferPolicy, CoreError> {
	Ok(TransferPolicy {
		accept_policy: get_json(map, K_XFER_ACCEPT, d.accept_policy)?,
		download_dir: get_json(map, K_XFER_DIR, d.download_dir.clone())?,
		max_task_files: get_json(map, K_XFER_MAX_FILES, d.max_task_files)?,
		max_task_file_bytes: get_json(map, K_XFER_FILE_BYTES, d.max_task_file_bytes)?,
		max_task_bytes: get_json(map, K_XFER_MAX_BYTES, d.max_task_bytes)?,
		max_pending_incoming_bytes: get_json(map, K_XFER_PENDING, d.max_pending_incoming_bytes)?,
		parallel_files_global: get_json(map, K_XFER_PARALLEL, d.parallel_files_global)?,
		completed_retention_days: get_json(map, K_XFER_DAYS, d.completed_retention_days)?,
		completed_max_records: get_json(map, K_XFER_MAX_RECORDS, d.completed_max_records)?,
		name_conflict_policy: get_json(map, K_XFER_CONFLICT, d.name_conflict_policy)?,
	})
}

fn trust_from(map: &KvMap<'_>, d: &TrustPolicy) -> Result<TrustPolicy, CoreError> {
	Ok(TrustPolicy {
		policy: get_json(map, K_TRUST_POLICY, d.policy)?,
	})
}

fn sync_from(map: &KvMap<'_>, d: &SyncPolicy) -> Result<SyncPolicy, CoreError> {
	Ok(SyncPolicy {
		enabled: get_json(map, K_SYNC_ENABLED, d.enabled)?,
	})
}

fn peers_from(map: &KvMap<'_>, d: &PeersPolicy) -> Result<PeersPolicy, CoreError> {
	Ok(PeersPolicy {
		default_share_to: get_json(map, K_PEERS_SHARE_TO, d.default_share_to)?,
		default_accept_from: get_json(map, K_PEERS_ACCEPT_FROM, d.default_accept_from)?,
	})
}

fn network_from(map: &KvMap<'_>, d: &NetworkPolicy) -> Result<NetworkPolicy, CoreError> {
	let mode = get_json::<String>(map, K_NET_RELAY_MODE, relay_mode_name(&d.relay).to_owned())?;
	let urls = get_json::<Vec<String>>(map, K_NET_RELAY_URLS, Vec::new())?;
	let relay = match mode.as_str() {
		"Disabled" => RelayConfig::Disabled,
		"Default" => RelayConfig::Default,
		"Custom" => RelayConfig::Custom { urls },
		other => return Err(corrupt_policy_key(K_NET_RELAY_MODE, other)),
	};
	Ok(NetworkPolicy {
		mdns_enabled: get_json(map, K_NET_MDNS, d.mdns_enabled)?,
		relay,
	})
}

fn log_level_from(map: &KvMap<'_>, default: LogLevel) -> Result<LogLevel, CoreError> {
	let name = get_json::<String>(map, K_LOG_LEVEL, log_level_name(default).to_owned())?;
	parse_log_level(&name).ok_or_else(|| corrupt_policy_key(K_LOG_LEVEL, &name))
}

fn capture_kvs(section: &CapturePolicy, out: &mut Vec<(String, String)>) {
	push_scalar(out, K_CAPTURE_ENABLED, section.enabled);
	push_scalar(out, K_CAPTURE_MAX_FILES, section.max_files_per_list);
}

fn limits_kvs(section: &LimitsPolicy, out: &mut Vec<(String, String)>) {
	push_scalar(out, K_LIMITS_SOFT_TEXT, section.soft_text_bytes);
	push_scalar(out, K_LIMITS_SOFT_IMAGE, section.soft_image_bytes);
	push_scalar(out, K_LIMITS_SOFT_FILE_TOTAL, section.soft_file_total_bytes);
	push_scalar(out, K_LIMITS_HARD_TEXT, section.hard_text_bytes);
	push_scalar(out, K_LIMITS_HARD_IMAGE, section.hard_image_bytes);
	push_scalar(out, K_LIMITS_HARD_FILE_TOTAL, section.hard_file_total_bytes);
}

fn history_kvs(section: &HistoryPolicy, out: &mut Vec<(String, String)>) {
	push_scalar(out, K_HISTORY_MAX_ITEMS, section.max_items);
	push_scalar(out, K_HISTORY_MAX_AGE_DAYS, section.max_age_days);
}

fn cache_kvs(section: &CachePolicy, out: &mut Vec<(String, String)>) {
	push_scalar(out, K_CACHE_MAX_BYTES, section.max_bytes);
}

fn search_kvs(section: &SearchPolicy, out: &mut Vec<(String, String)>) {
	push_scalar(out, K_SEARCH_CANDIDATE_WINDOW, section.candidate_window);
}

fn transfer_kvs(
	section: &TransferPolicy,
	out: &mut Vec<(String, String)>,
) -> Result<(), CoreError> {
	push_json(out, K_XFER_ACCEPT, &section.accept_policy)?;
	push_json(out, K_XFER_DIR, &section.download_dir)?;
	push_scalar(out, K_XFER_MAX_FILES, section.max_task_files);
	push_scalar(out, K_XFER_FILE_BYTES, section.max_task_file_bytes);
	push_scalar(out, K_XFER_MAX_BYTES, section.max_task_bytes);
	push_scalar(out, K_XFER_PENDING, section.max_pending_incoming_bytes);
	push_scalar(out, K_XFER_PARALLEL, section.parallel_files_global);
	push_scalar(out, K_XFER_DAYS, section.completed_retention_days);
	push_scalar(out, K_XFER_MAX_RECORDS, section.completed_max_records);
	push_json(out, K_XFER_CONFLICT, &section.name_conflict_policy)?;
	Ok(())
}

fn trust_kvs(section: &TrustPolicy, out: &mut Vec<(String, String)>) -> Result<(), CoreError> {
	push_json(out, K_TRUST_POLICY, &section.policy)?;
	Ok(())
}

fn sync_kvs(section: &SyncPolicy, out: &mut Vec<(String, String)>) {
	push_scalar(out, K_SYNC_ENABLED, section.enabled);
}

fn peers_kvs(section: &PeersPolicy, out: &mut Vec<(String, String)>) {
	push_scalar(out, K_PEERS_SHARE_TO, section.default_share_to);
	push_scalar(out, K_PEERS_ACCEPT_FROM, section.default_accept_from);
}

fn network_kvs(section: &NetworkPolicy, out: &mut Vec<(String, String)>) -> Result<(), CoreError> {
	push_scalar(out, K_NET_MDNS, section.mdns_enabled);
	push_json(out, K_NET_RELAY_MODE, &relay_mode_name(&section.relay))?;
	push_json(out, K_NET_RELAY_URLS, &relay_urls(&section.relay))?;
	Ok(())
}

fn push_scalar<T: std::fmt::Display>(out: &mut Vec<(String, String)>, key: &str, value: T) {
	out.push((key.to_owned(), value.to_string()));
}

fn push_json<T: serde::Serialize>(
	out: &mut Vec<(String, String)>,
	key: &str,
	value: &T,
) -> Result<(), CoreError> {
	let encoded = serde_json::to_string(value).map_err(|error| CoreError::Internal {
		reason: format!("serialize policy key {key}: {error}"),
	})?;
	out.push((key.to_owned(), encoded));
	Ok(())
}

fn get_json<T: DeserializeOwned>(map: &KvMap<'_>, key: &str, default: T) -> Result<T, CoreError> {
	match map.get(key) {
		Some(raw) => serde_json::from_str::<T>(raw).map_err(|error| CoreError::CorruptData {
			reason: format!("profile_policy key {key} has an invalid JSON value: {error}"),
		}),
		None => Ok(default),
	}
}

fn log_level_name(level: LogLevel) -> &'static str {
	match level {
		LogLevel::Trace => "Trace",
		LogLevel::Debug => "Debug",
		LogLevel::Info => "Info",
		LogLevel::Warn => "Warn",
		LogLevel::Error => "Error",
	}
}

fn parse_log_level(name: &str) -> Option<LogLevel> {
	match name {
		"Trace" => Some(LogLevel::Trace),
		"Debug" => Some(LogLevel::Debug),
		"Info" => Some(LogLevel::Info),
		"Warn" => Some(LogLevel::Warn),
		"Error" => Some(LogLevel::Error),
		_ => None,
	}
}

fn relay_mode_name(relay: &RelayConfig) -> &'static str {
	match relay {
		RelayConfig::Disabled => "Disabled",
		RelayConfig::Custom { .. } => "Custom",
		RelayConfig::Default => "Default",
	}
}

fn relay_urls(relay: &RelayConfig) -> &[String] {
	match relay {
		RelayConfig::Custom { urls } => urls.as_slice(),
		RelayConfig::Disabled | RelayConfig::Default => &[],
	}
}

fn corrupt_policy_key(key: &str, value: &str) -> CoreError {
	CoreError::CorruptData {
		reason: format!("profile_policy key {key} has an unknown value: {value}"),
	}
}
