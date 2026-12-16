//! Policy validation and KV codec integration tests (moved out of
//! `src/policy/validate.rs` to keep the source file within G16).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use cb_core::api::{CoreError, LogLevel};
use cb_core::policy::{
	apply_and_validate_patch, default_policy, patch_to_kvs, policy_from_kvs, policy_to_kvs,
	CapturePolicy, HistoryPolicy, NetworkPolicy, PolicyPatch, ProfilePolicy, RelayConfig,
	TransferPolicy,
};

const MIN_HARD_BYTES: u64 = 64 * 1024;
const MIN_CACHE_BYTES: u64 = 64 * 1024 * 1024;
const MIN_CANDIDATE_WINDOW: u32 = 500;
const MAX_HISTORY_ITEMS: u32 = 1_000_000;
const MIN_TASK_BYTES: u64 = 1024 * 1024;
const MAX_PARALLEL_FILES_GLOBAL: u32 = 2;

fn current() -> (tempfile::TempDir, PathBuf, ProfilePolicy) {
	let dir = tempfile::tempdir().expect("create temp dir");
	let data_root = dir.path().to_path_buf();
	let policy = default_policy(&data_root);
	(dir, data_root, policy)
}

fn transfer_patch(transfer: TransferPolicy) -> PolicyPatch {
	PolicyPatch {
		transfer: Some(transfer),
		..PolicyPatch::default()
	}
}

fn assert_rejected(policy: &ProfilePolicy, patch: PolicyPatch, data_root: &Path) {
	let error =
		apply_and_validate_patch(policy, &patch, data_root).expect_err("patch must be rejected");
	assert!(
		matches!(error, CoreError::InvalidArgument { .. }),
		"unexpected error: {error:?}"
	);
}

#[test]
fn default_policy_passes_validation() {
	let (_dir, data_root, policy) = current();
	let applied = apply_and_validate_patch(&policy, &PolicyPatch::default(), &data_root)
		.expect("validate default policy");
	assert_eq!(applied, policy);
}

#[test]
fn section_patch_replaces_only_provided_sections() {
	let (_dir, data_root, policy) = current();
	let patch = PolicyPatch {
		capture: Some(CapturePolicy {
			enabled: false,
			max_files_per_list: 32,
		}),
		history: Some(HistoryPolicy {
			max_items: 10,
			max_age_days: 7,
		}),
		..PolicyPatch::default()
	};
	let applied = apply_and_validate_patch(&policy, &patch, &data_root).expect("apply patch");
	assert_eq!(
		applied.capture,
		CapturePolicy {
			enabled: false,
			max_files_per_list: 32
		}
	);
	assert_eq!(
		applied.history,
		HistoryPolicy {
			max_items: 10,
			max_age_days: 7
		}
	);
	assert_eq!(applied.limits, policy.limits);
	assert_eq!(applied.transfer, policy.transfer);
	assert_eq!(applied.log_level, policy.log_level);
	assert!(policy.capture.enabled, "current policy must not be mutated");
}

#[test]
fn patch_to_kvs_only_emits_provided_sections() {
	let (_dir, data_root, policy) = current();
	let patch = PolicyPatch {
		capture: Some(CapturePolicy {
			enabled: false,
			max_files_per_list: 8,
		}),
		network: Some(NetworkPolicy {
			mdns_enabled: false,
			relay: RelayConfig::Custom {
				urls: vec!["https://relay.example".to_owned()],
			},
		}),
		..PolicyPatch::default()
	};
	let patch_kvs = patch_to_kvs(&patch).expect("serialize patch");
	assert_eq!(patch_kvs.len(), 5);
	let mut kvs: HashMap<String, String> = policy_to_kvs(&policy)
		.expect("serialize")
		.into_iter()
		.collect();
	for (key, value) in patch_kvs {
		kvs.insert(key, value);
	}
	let merged: Vec<(String, String)> = kvs.into_iter().collect();
	let loaded = policy_from_kvs(&merged, &data_root).expect("parse merged policy");
	assert!(!loaded.capture.enabled);
	assert_eq!(loaded.capture.max_files_per_list, 8);
	assert_eq!(loaded.limits, policy.limits);
	assert_eq!(loaded.transfer, policy.transfer);
	assert_eq!(loaded.log_level, policy.log_level);
	assert!(!loaded.network.mdns_enabled);
	assert_eq!(
		loaded.network.relay,
		RelayConfig::Custom {
			urls: vec!["https://relay.example".to_owned()]
		}
	);
}

#[test]
fn out_of_range_values_are_rejected() {
	let (_dir, data_root, policy) = current();
	let mut capture = policy.capture.clone();
	capture.max_files_per_list = 0;
	assert_rejected(
		&policy,
		PolicyPatch {
			capture: Some(capture),
			..PolicyPatch::default()
		},
		&data_root,
	);

	let mut limits = policy.limits.clone();
	limits.hard_text_bytes = MIN_HARD_BYTES - 1;
	assert_rejected(
		&policy,
		PolicyPatch {
			limits: Some(limits),
			..PolicyPatch::default()
		},
		&data_root,
	);

	let mut search = policy.search.clone();
	search.candidate_window = MIN_CANDIDATE_WINDOW - 1;
	assert_rejected(
		&policy,
		PolicyPatch {
			search: Some(search),
			..PolicyPatch::default()
		},
		&data_root,
	);

	let mut history = policy.history.clone();
	history.max_items = MAX_HISTORY_ITEMS + 1;
	assert_rejected(
		&policy,
		PolicyPatch {
			history: Some(history),
			..PolicyPatch::default()
		},
		&data_root,
	);

	let mut cache = policy.cache.clone();
	cache.max_bytes = MIN_CACHE_BYTES - 1;
	assert_rejected(
		&policy,
		PolicyPatch {
			cache: Some(cache),
			..PolicyPatch::default()
		},
		&data_root,
	);

	let mut transfer = policy.transfer.clone();
	transfer.parallel_files_global = MAX_PARALLEL_FILES_GLOBAL + 1;
	assert_rejected(&policy, transfer_patch(transfer), &data_root);

	let mut transfer = policy.transfer.clone();
	transfer.max_task_bytes = MIN_TASK_BYTES - 1;
	assert_rejected(&policy, transfer_patch(transfer), &data_root);
}

#[test]
fn soft_limit_above_hard_limit_is_rejected() {
	let (_dir, data_root, policy) = current();
	let mut limits = policy.limits.clone();
	limits.soft_text_bytes = limits.hard_text_bytes + 1;
	assert_rejected(
		&policy,
		PolicyPatch {
			limits: Some(limits),
			..PolicyPatch::default()
		},
		&data_root,
	);

	let mut limits = policy.limits.clone();
	limits.soft_image_bytes = 0;
	let patch = PolicyPatch {
		limits: Some(limits),
		..PolicyPatch::default()
	};
	assert!(apply_and_validate_patch(&policy, &patch, &data_root).is_ok());
}

#[test]
fn download_dir_inside_data_root_is_rejected() {
	let (_dir, data_root, policy) = current();
	let protected = [
		data_root.clone(),
		data_root.join("profiles"),
		data_root
			.join("profiles")
			.join("default")
			.join("exports")
			.join("incoming"),
		data_root.join("logs"),
		data_root.join("profiles.json"),
	];
	for root in protected {
		let mut transfer = policy.transfer.clone();
		transfer.download_dir = root.to_string_lossy().into_owned();
		assert_rejected(&policy, transfer_patch(transfer), &data_root);
	}

	let mut transfer = policy.transfer.clone();
	transfer.download_dir = "relative/downloads".to_owned();
	assert_rejected(&policy, transfer_patch(transfer), &data_root);

	let mut transfer = policy.transfer.clone();
	transfer.download_dir = format!("{}/downloads", data_root.display());
	assert_rejected(&policy, transfer_patch(transfer), &data_root);

	let mut transfer = policy.transfer.clone();
	transfer.download_dir = format!("{}/../escape", data_root.display());
	assert_rejected(&policy, transfer_patch(transfer), &data_root);

	let mut transfer = policy.transfer.clone();
	transfer.download_dir = data_root
		.parent()
		.unwrap()
		.join("ClipBridgeDownloads")
		.to_string_lossy()
		.into_owned();
	assert!(apply_and_validate_patch(&policy, &transfer_patch(transfer), &data_root).is_ok());
}

#[test]
fn custom_relay_urls_are_validated() {
	let (_dir, data_root, policy) = current();
	let valid = RelayConfig::Custom {
		urls: vec![
			"https://relay.example:443".to_owned(),
			"http://192.168.1.10:8080".to_owned(),
		],
	};
	let patch = PolicyPatch {
		network: Some(NetworkPolicy {
			mdns_enabled: true,
			relay: valid.clone(),
		}),
		..PolicyPatch::default()
	};
	let applied = apply_and_validate_patch(&policy, &patch, &data_root).expect("valid relay");
	assert_eq!(applied.network.relay, valid);

	let invalid = [
		RelayConfig::Custom { urls: Vec::new() },
		RelayConfig::Custom {
			urls: vec!["https://user:secret@relay.example".to_owned()],
		},
		RelayConfig::Custom {
			urls: vec!["ftp://relay.example".to_owned()],
		},
		RelayConfig::Custom {
			urls: vec!["https://".to_owned()],
		},
		RelayConfig::Custom {
			urls: vec!["https:///path".to_owned()],
		},
		RelayConfig::Custom {
			urls: (0..9)
				.map(|index| format!("https://relay{index}.example"))
				.collect(),
		},
	];
	for relay in invalid {
		let patch = PolicyPatch {
			network: Some(NetworkPolicy {
				mdns_enabled: true,
				relay,
			}),
			..PolicyPatch::default()
		};
		assert_rejected(&policy, patch, &data_root);
	}
}

#[test]
fn invalid_section_rejects_the_whole_patch() {
	let (_dir, data_root, policy) = current();
	let original = policy.clone();
	let patch = PolicyPatch {
		capture: Some(CapturePolicy {
			enabled: false,
			max_files_per_list: 8,
		}),
		network: Some(NetworkPolicy {
			mdns_enabled: true,
			relay: RelayConfig::Custom {
				urls: vec!["https://user@relay.example".to_owned()],
			},
		}),
		..PolicyPatch::default()
	};
	assert_rejected(&policy, patch, &data_root);
	assert_eq!(policy, original);
}

const BUSINESS_KEY_COUNT: usize = 30;

#[test]
fn default_policy_round_trips_through_kvs() {
	let dir = tempfile::tempdir().expect("create temp dir");
	let data_root = dir.path();
	let policy = default_policy(data_root);
	let kvs = policy_to_kvs(&policy).expect("serialize default policy");
	assert_eq!(kvs.len(), BUSINESS_KEY_COUNT);
	assert_eq!(
		policy_from_kvs(&kvs, data_root).expect("parse policy"),
		policy
	);
}

#[test]
fn missing_keys_fall_back_to_defaults() {
	let dir = tempfile::tempdir().expect("create temp dir");
	let data_root = dir.path();
	let defaults = default_policy(data_root);
	assert_eq!(
		policy_from_kvs(&[], data_root).expect("empty kvs"),
		defaults
	);

	let partial = vec![
		("capture.enabled".to_owned(), "false".to_owned()),
		("log_level".to_owned(), "\"Warn\"".to_owned()),
	];
	let loaded = policy_from_kvs(&partial, data_root).expect("partial kvs");
	assert!(!loaded.capture.enabled);
	assert_eq!(
		loaded.capture.max_files_per_list,
		defaults.capture.max_files_per_list
	);
	assert_eq!(loaded.log_level, LogLevel::Warn);
	assert_eq!(loaded.limits, defaults.limits);
	assert_eq!(loaded.transfer, defaults.transfer);
	assert_eq!(loaded.network, defaults.network);
}

#[test]
fn corrupt_values_are_rejected() {
	let dir = tempfile::tempdir().expect("create temp dir");
	let data_root = dir.path();
	let bad = vec![("log_level".to_owned(), "\"Verbose\"".to_owned())];
	let error = policy_from_kvs(&bad, data_root).expect_err("reject unknown log level");
	assert!(matches!(error, CoreError::CorruptData { .. }));
	let bad = vec![("capture.enabled".to_owned(), "\"yes\"".to_owned())];
	let error = policy_from_kvs(&bad, data_root).expect_err("reject non-bool");
	assert!(matches!(error, CoreError::CorruptData { .. }));
}
