//! 预认证截止时间、ContentBegin 准入、提交前整文件校验闸门与删除归属的单元测试。

use super::super::*;

use crate::model::{FileMeta, ItemContent, ItemMeta, ItemPreview};

// ------------------------------------------------------------------
// F4.2：预认证截止时间
// ------------------------------------------------------------------

/// 认证前的 Ping 会刷新 `last_active_at`，但**不能**延长预认证截止时间。
/// `pre_auth_deadline_decision` 刻意接收活动时间却完全忽略它：结果只由
/// `auth_started_at` + timeout 决定。
#[test]
fn pre_auth_ping_does_not_extend_handshake_deadline() {
	let started = 1_000_000i64;
	let timeout_ms = 10_000i64;
	// 对端每 2s 发一个 Ping：最后一次活动时间是 9.9s，看起来“刚刚活跃”。
	let last_active_after_ping = started + 9_900;

	assert_eq!(
		pre_auth_deadline_decision(
			started + 9_900,
			started,
			last_active_after_ping,
			timeout_ms,
			false
		),
		PreAuthDeadline::Alive
	);
	// 即使 1ms 前刚收过 Ping，超过 10s 的预认证时钟仍然到点。
	assert_eq!(
		pre_auth_deadline_decision(
			started + 10_001,
			started,
			started + 10_000,
			timeout_ms,
			false
		),
		PreAuthDeadline::Expired,
		"Ping 刷新活动时间不得延长预认证截止时间"
	);
	// Online 之后交给普通空闲策略：预认证时钟不再适用。
	assert_eq!(
		pre_auth_deadline_decision(
			started + 20_000,
			started,
			started + 19_000,
			timeout_ms,
			true
		),
		PreAuthDeadline::Online
	);
}

/// `CB_HANDSHAKE_TIMEOUT_SECS`：未设置/空/非法/0 → 10s；合法值夹到 1..=300s。
#[test]
fn handshake_timeout_env_parsing_clamps_and_defaults() {
	assert_eq!(
		resolve_handshake_timeout(None, DEFAULT_HANDSHAKE_TIMEOUT),
		DEFAULT_HANDSHAKE_TIMEOUT
	);
	assert_eq!(
		resolve_handshake_timeout(Some(""), DEFAULT_HANDSHAKE_TIMEOUT),
		DEFAULT_HANDSHAKE_TIMEOUT
	);
	assert_eq!(
		resolve_handshake_timeout(Some("nope"), DEFAULT_HANDSHAKE_TIMEOUT),
		DEFAULT_HANDSHAKE_TIMEOUT
	);
	assert_eq!(
		resolve_handshake_timeout(Some("0"), DEFAULT_HANDSHAKE_TIMEOUT),
		DEFAULT_HANDSHAKE_TIMEOUT
	);
	assert_eq!(
		resolve_handshake_timeout(Some(" 30 "), DEFAULT_HANDSHAKE_TIMEOUT),
		Duration::from_secs(30)
	);
	assert_eq!(
		resolve_handshake_timeout(Some("999"), DEFAULT_HANDSHAKE_TIMEOUT),
		Duration::from_secs(300)
	);
	assert_eq!(DEFAULT_HANDSHAKE_TIMEOUT, Duration::from_secs(10));
}

// ------------------------------------------------------------------
// F5.1：ContentBegin 准入（fake item / sha 不匹配）
// ------------------------------------------------------------------

/// 纯函数层面：item 不存在、sha 不匹配、长度不匹配都必须拒绝；
/// 内容自证（sha+长度一致）才允许。
#[test]
fn content_begin_admission_rejects_unknown_item_and_mismatched_content() {
	let begin_sha = "b".repeat(64);
	assert_eq!(
		content_begin_admission(None, "peer-a", None, &begin_sha, 10)
			.unwrap_err()
			.0,
		"CONTENT_ITEM_UNKNOWN"
	);

	let real = ContentBeginFacts {
		item_sha256: "a".repeat(64),
		item_total_bytes: 10,
		owner_device_id: "peer-a".to_string(),
		file: None,
	};
	// item 存在但 sha 不匹配：拒绝（不能把合法 sha 当投递地址）。
	assert_eq!(
		content_begin_admission(Some(&real), "peer-a", None, &begin_sha, 10)
			.unwrap_err()
			.0,
		"CONTENT_SHA_MISMATCH"
	);
	// sha 匹配但长度不匹配：拒绝。
	assert_eq!(
		content_begin_admission(Some(&real), "peer-a", None, &real.item_sha256, 11)
			.unwrap_err()
			.0,
		"CONTENT_LENGTH_MISMATCH"
	);
	// 内容自证：允许（正常 pull 路径）。
	assert!(content_begin_admission(Some(&real), "peer-a", None, &real.item_sha256, 10).is_ok());

	// FileList 子文件：只允许 owner 推送，且文件 sha/长度必须与元数据一致。
	let file_facts = ContentBeginFacts {
		item_sha256: "a".repeat(64),
		item_total_bytes: 10,
		owner_device_id: "peer-a".to_string(),
		file: Some(ContentBeginFileFacts {
			sha256: "c".repeat(64),
			size_bytes: 20,
		}),
	};
	assert!(content_begin_admission(
		Some(&file_facts),
		"peer-a",
		Some("file-1"),
		&"c".repeat(64),
		20
	)
	.is_ok());
	// 非 owner 不能为别人的 FileList 写子文件。
	assert_eq!(
		content_begin_admission(
			Some(&file_facts),
			"peer-evil",
			Some("file-1"),
			&"c".repeat(64),
			20
		)
		.unwrap_err()
		.0,
		"CONTENT_OWNER_MISMATCH"
	);
	// 文件 sha 不匹配：拒绝。
	assert_eq!(
		content_begin_admission(
			Some(&file_facts),
			"peer-a",
			Some("file-1"),
			&"d".repeat(64),
			20
		)
		.unwrap_err()
		.0,
		"CONTENT_FILE_SHA_MISMATCH"
	);
}

/// Store 层：伪造 item_id 读不到事实（因此准入拒绝，不会创建 tmp/commit blob）；
/// 真实 item 的 sha 不匹配同样拒绝。
#[test]
fn content_begin_admission_uses_store_facts_and_rejects_fake_item() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	let file_sha = "c".repeat(64);
	let meta = ItemMeta {
		ty: "ItemMeta".to_string(),
		item_id: "item-real".to_string(),
		kind: ItemKind::FileList,
		created_ts_ms: 1,
		source_device_id: "peer-a".to_string(),
		source_device_name: None,
		size_bytes: 20,
		preview: ItemPreview::default(),
		content: ItemContent {
			mime: "application/x-clipbridge-filelist+json".to_string(),
			sha256: "a".repeat(64),
			total_bytes: 10,
		},
		files: vec![FileMeta {
			file_id: "file-1".to_string(),
			rel_name: "a.bin".to_string(),
			size_bytes: 20,
			sha256: Some(file_sha.clone()),
			local_path: None,
		}],
		expires_ts_ms: None,
	};
	store.insert_remote_item("acct", &meta, 1).unwrap();

	// 真实 item：文件事实与准入一致。
	let facts = load_content_begin_facts(&store, "item-real", Some("file-1"))
		.unwrap()
		.expect("real item must be found");
	assert!(content_begin_admission(Some(&facts), "peer-a", Some("file-1"), &file_sha, 20).is_ok());
	// sha 不匹配：拒绝。
	assert_eq!(
		content_begin_admission(Some(&facts), "peer-a", Some("file-1"), &"9".repeat(64), 20)
			.unwrap_err()
			.0,
		"CONTENT_FILE_SHA_MISMATCH"
	);

	// 伪造 item_id：读不到事实 → 拒绝；CAS 中不会出现该 sha 的 blob。
	assert!(load_content_begin_facts(&store, "item-fake", None)
		.unwrap()
		.is_none());
	let fake_sha = "e".repeat(64);
	assert_eq!(
		content_begin_admission(None, "peer-a", None, &fake_sha, 10)
			.unwrap_err()
			.0,
		"CONTENT_ITEM_UNKNOWN"
	);
	let cas = crate::cas::Cas::new(dir.path().join("cas")).unwrap();
	assert!(!cas.blob_exists(&fake_sha), "拒绝路径绝不能产生 blob");
}

// ------------------------------------------------------------------
// F6：部分传输拒绝 + 提交前整文件校验闸门
// ------------------------------------------------------------------

/// 非 0 起点的区间计划必须在落盘前被拒绝（resume 暂不支持）。
#[test]
fn range_plan_rejects_nonzero_base_offset() {
	let ranges = vec![TransferRange {
		offset: 1024,
		length: 1024,
	}];
	let (code, detail) = validate_range_plan(&ranges, 2048).unwrap_err();
	assert_eq!(code, "TRANSFER_RANGE_UNSUPPORTED_OFFSET");
	assert!(
		detail.contains("unsupported"),
		"detail 必须说明 resume 暂不支持: {detail}"
	);
}

/// 提交闸门：没有整文件校验（false / None）或 hash 不匹配都硬失败。
#[test]
fn commit_integrity_gate_requires_verified_whole_file_hash() {
	let expected = "a".repeat(64);
	assert!(commit_integrity_gate(true, Some(&expected), &expected).is_ok());

	assert_eq!(
		commit_integrity_gate(false, None, &expected).unwrap_err().0,
		"TRANSFER_HASH_UNVERIFIED"
	);
	assert_eq!(
		commit_integrity_gate(true, None, &expected).unwrap_err().0,
		"TRANSFER_HASH_UNVERIFIED"
	);
	assert_eq!(
		commit_integrity_gate(true, Some(&"b".repeat(64)), &expected)
			.unwrap_err()
			.0,
		"TRANSFER_CHECKSUM_MISMATCH"
	);
}

/// 完整传输但内容与声称的 sha 不符：在 commit 之前被闸门拒绝。
#[test]
fn wrong_content_with_claimed_sha_is_rejected_before_commit() {
	let dir = tempfile::tempdir().unwrap();
	let tmp = dir.path().join("received.tmp");
	std::fs::write(&tmp, b"0-prefix + garbage").unwrap();
	let claimed_sha = "c".repeat(64);
	let calculated = crate::util::hash::sha256_file(&tmp).unwrap().0;
	assert_ne!(
		calculated, claimed_sha,
		"测试前提：临时文件内容与声称 sha 不同"
	);
	let (code, _detail) = commit_integrity_gate(true, Some(&calculated), &claimed_sha).unwrap_err();
	assert_eq!(code, "TRANSFER_CHECKSUM_MISMATCH");
	// 闸门在 CAS 之前执行：拒绝时不会出现目标 blob。
	let cas = crate::cas::Cas::new(dir.path().join("cas")).unwrap();
	assert!(!cas.blob_exists(&claimed_sha));
}

// ------------------------------------------------------------------
// F8：删除归属
// ------------------------------------------------------------------

#[test]
fn item_delete_requires_matching_owner_device() {
	assert!(item_delete_owner_allowed(Some("peer-a"), "peer-a"));
	assert!(
		!item_delete_owner_allowed(Some("peer-a"), "peer-evil"),
		"伪造远端设备 ID 不能删除别人的 item"
	);
	assert!(!item_delete_owner_allowed(None, "peer-a"));
}
