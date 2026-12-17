//! M1-D 定向文件传输协议 `0x20–0x23` + `domain::transfers` 持久化状态机与落点提交集成测试。

use std::fs;
use std::path::Path;

use ciborium::Value;
use rusqlite::{Connection, TransactionBehavior};

use cb_core::api::error::CoreError;
use cb_core::api::transfers::types::{
	TaskErrorCode, TransferControlAction, TransferDirection, TransferSource, TransferTaskQuery,
	TransferTaskState,
};
use cb_core::domain::transfers::{
	commit_staged_file, hash_file_streaming, prepare_outgoing_sources, resolve_commit_destination,
	tx_apply_system_sleep, tx_apply_system_wake, tx_apply_task_reply, tx_control_task,
	tx_create_outgoing_task, tx_fail_task, tx_get_authorized_outgoing_file, tx_get_task,
	tx_get_task_files, tx_list_active_tasks_for_peer, tx_list_tasks_page, tx_mark_file_committed,
	tx_receive_task_offer, tx_reconcile_on_startup, tx_record_file_hashed, tx_update_task_state,
	IncomingOfferDecision, PreparedOutgoingFile,
};
use cb_core::net::protocol::error_code;
use cb_core::net::protocol::wire::{
	decode_envelope, encode_canonical_cbor, encode_envelope, CtrlMessage, TaskControlCode,
	TaskFileOffer, WireDecodeError, WireEnvelope,
};
use cb_core::net::protocol::wire_task::{
	decode_task_control, decode_task_file_done, decode_task_offer, decode_task_reply,
	encode_task_control, encode_task_file_done, encode_task_offer, encode_task_reply,
};
use cb_core::policy::types::{NameConflictPolicy, TransferAcceptPolicy, TransferPolicy};
use cb_core::store::schema::open_writer_connection;
use cb_core::util::hash::blake3_hash;
use cb_core::util::id::new_uuid_v7;

fn peer_a() -> String {
	"a".repeat(64)
}

fn peer_b() -> String {
	"b".repeat(64)
}

fn hash_hex(data: &[u8]) -> String {
	blake3_hash(data).to_hex()
}

fn open_temp_db() -> (tempfile::TempDir, Connection) {
	let dir = tempfile::tempdir().expect("create temp dir");
	let conn = open_writer_connection(&dir.path().join("state.db")).expect("open writer db");
	(dir, conn)
}

fn test_policy(download_dir: &Path, accept_policy: TransferAcceptPolicy) -> TransferPolicy {
	TransferPolicy {
		accept_policy,
		download_dir: download_dir.to_string_lossy().into_owned(),
		max_task_files: 8,
		max_task_file_bytes: 1024,
		max_task_bytes: 2048,
		max_pending_incoming_bytes: 3000,
		parallel_files_global: 2,
		completed_retention_days: 30,
		completed_max_records: 200,
		name_conflict_policy: NameConflictPolicy::AutoSuffix,
	}
}

fn sample_offer_files() -> Vec<TaskFileOffer> {
	vec![
		TaskFileOffer {
			index: 0,
			rel_name: "alpha.txt".to_owned(),
			size_bytes: 400,
			blake3_hex: hash_hex(b"alpha"),
		},
		TaskFileOffer {
			index: 1,
			rel_name: "beta.bin".to_owned(),
			size_bytes: 600,
			blake3_hex: hash_hex(b"beta"),
		},
	]
}

// ===========================================================================
// 1. Wire protocol 0x20–0x23
// ===========================================================================

#[test]
fn wire_task_messages_round_trip_envelopes_and_helpers() {
	let task_id = new_uuid_v7();
	let files = sample_offer_files();
	let hash = files[0].blake3_hex.clone();

	let cases = vec![
		WireEnvelope {
			id: 1,
			re: None,
			msg: CtrlMessage::TaskOffer {
				task_id: task_id.clone(),
				files: files.clone(),
				total_bytes: 1000,
				created_ts_ms: 1_760_000_000_000,
			},
		},
		WireEnvelope {
			id: 2,
			re: Some(1),
			msg: CtrlMessage::TaskReply {
				task_id: task_id.clone(),
				accepted: true,
				code: None,
				message: None,
			},
		},
		WireEnvelope {
			id: 3,
			re: Some(1),
			msg: CtrlMessage::TaskReply {
				task_id: task_id.clone(),
				accepted: false,
				code: Some(error_code::TASK_DENIED),
				message: Some("user\x07 declined".to_owned()),
			},
		},
		WireEnvelope {
			id: 4,
			re: None,
			msg: CtrlMessage::TaskFileDone {
				task_id: task_id.clone(),
				file_index: 0,
				blake3_hex: hash.clone(),
			},
		},
		WireEnvelope {
			id: 5,
			re: None,
			msg: CtrlMessage::TaskControl {
				task_id: task_id.clone(),
				action: TaskControlCode::Pause,
				reason: Some("user paused".to_owned()),
			},
		},
		WireEnvelope {
			id: 6,
			re: None,
			msg: CtrlMessage::TaskControl {
				task_id: task_id.clone(),
				action: TaskControlCode::Resume,
				reason: None,
			},
		},
		WireEnvelope {
			id: 7,
			re: None,
			msg: CtrlMessage::TaskControl {
				task_id: task_id.clone(),
				action: TaskControlCode::Cancel,
				reason: Some("cancelled".to_owned()),
			},
		},
	];

	for envelope in cases {
		let encoded = encode_envelope(&envelope).expect("encode task envelope");
		let decoded = decode_envelope(&encoded).expect("decode task envelope");
		assert_eq!(decoded.id, envelope.id);
		assert_eq!(decoded.re, envelope.re);
		match (&envelope.msg, &decoded.msg) {
			(
				CtrlMessage::TaskReply {
					accepted: false, ..
				},
				CtrlMessage::TaskReply { message, .. },
			) => {
				assert_eq!(message.as_deref(), Some("user declined"));
			}
			_ => assert_eq!(decoded.msg, envelope.msg),
		}
	}

	let offer_val = encode_task_offer(&task_id, &files, 1000, 1234);
	assert!(matches!(
		decode_task_offer(&offer_val).expect("decode_task_offer"),
		CtrlMessage::TaskOffer {
			total_bytes: 1000,
			..
		}
	));
	let reply_val = encode_task_reply(
		&task_id,
		false,
		Some(error_code::TASK_NO_SPACE),
		Some("full"),
	);
	assert!(matches!(
		decode_task_reply(&reply_val).expect("decode_task_reply"),
		CtrlMessage::TaskReply { accepted: false, code: Some(c), .. } if c == error_code::TASK_NO_SPACE
	));
	let done_val = encode_task_file_done(&task_id, 1, &hash);
	assert!(matches!(
		decode_task_file_done(&done_val).expect("decode_task_file_done"),
		CtrlMessage::TaskFileDone { file_index: 1, .. }
	));
	let ctrl_val = encode_task_control(&task_id, TaskControlCode::Cancel, Some("stop"));
	assert!(matches!(
		decode_task_control(&ctrl_val).expect("decode_task_control"),
		CtrlMessage::TaskControl {
			action: TaskControlCode::Cancel,
			..
		}
	));
}

#[test]
fn wire_task_rejects_bad_rel_name_total_mismatch_and_invalid_action() {
	let task_id = new_uuid_v7();
	let valid_hash = hash_hex(b"payload");

	for bad_name in [
		"../escape.txt",
		"sub/a.txt",
		"sub\\a.txt",
		"CON.txt",
		"trail.",
		"",
	] {
		let env = WireEnvelope {
			id: 1,
			re: None,
			msg: CtrlMessage::TaskOffer {
				task_id: task_id.clone(),
				files: vec![TaskFileOffer {
					index: 0,
					rel_name: bad_name.to_owned(),
					size_bytes: 10,
					blake3_hex: valid_hash.clone(),
				}],
				total_bytes: 10,
				created_ts_ms: 100,
			},
		};
		assert!(
			matches!(
				encode_envelope(&env),
				Err(CoreError::InvalidArgument { .. })
			),
			"bad rel_name {bad_name:?} must fail encode"
		);

		let raw_body = encode_task_offer(
			&task_id,
			&[TaskFileOffer {
				index: 0,
				rel_name: bad_name.to_owned(),
				size_bytes: 10,
				blake3_hex: valid_hash.clone(),
			}],
			10,
			100,
		);
		assert!(
			matches!(
				decode_task_offer(&raw_body),
				Err(WireDecodeError::BadMessage(_))
			),
			"bad rel_name {bad_name:?} must fail decode"
		);
	}

	let mismatch_env = WireEnvelope {
		id: 2,
		re: None,
		msg: CtrlMessage::TaskOffer {
			task_id: task_id.clone(),
			files: sample_offer_files(),
			total_bytes: 999,
			created_ts_ms: 100,
		},
	};
	assert!(matches!(
		encode_envelope(&mismatch_env),
		Err(CoreError::InvalidArgument { .. })
	));
	let raw_mismatch = encode_task_offer(&task_id, &sample_offer_files(), 999, 100);
	assert!(matches!(
		decode_task_offer(&raw_mismatch),
		Err(WireDecodeError::BadMessage(_))
	));

	let bad_reply = WireEnvelope {
		id: 3,
		re: Some(1),
		msg: CtrlMessage::TaskReply {
			task_id: task_id.clone(),
			accepted: false,
			code: None,
			message: None,
		},
	};
	assert!(matches!(
		encode_envelope(&bad_reply),
		Err(CoreError::InvalidArgument { .. })
	));

	// Craft raw TaskControl envelope with invalid action = 9
	let bad_ctrl_body = Value::Map(vec![
		(Value::from(1u64), Value::from(task_id.as_str())),
		(Value::from(2u64), Value::from(9u8)),
	]);
	let raw_env = Value::Map(vec![
		(Value::from(1u64), Value::from(0x23u32)),
		(Value::from(2u64), Value::from(10u64)),
		(Value::from(4u64), bad_ctrl_body),
	]);
	let bytes = encode_canonical_cbor(&raw_env).expect("encode raw bad control");
	assert!(matches!(
		decode_envelope(&bytes),
		Err(WireDecodeError::BadMessage(_))
	));
}

// ===========================================================================
// 2. Persistent state machine lifecycle & pagination
// ===========================================================================

#[test]
fn outgoing_lifecycle_hashing_reply_authorization_and_completion() {
	let (_dir, mut conn) = open_temp_db();
	let task_id = new_uuid_v7();
	let files = vec![
		PreparedOutgoingFile {
			file_index: 0,
			rel_name: "one.txt".to_owned(),
			size_bytes: 120,
			local_path: "/tmp/one.txt".to_owned(),
			source_mtime_ms: 1000,
		},
		PreparedOutgoingFile {
			file_index: 1,
			rel_name: "two.txt".to_owned(),
			size_bytes: 280,
			local_path: "/tmp/two.txt".to_owned(),
			source_mtime_ms: 2000,
		},
	];
	let h0 = hash_hex(b"one");
	let h1 = hash_hex(b"two");

	let tx = conn
		.transaction_with_behavior(TransactionBehavior::Immediate)
		.expect("begin tx");
	let created =
		tx_create_outgoing_task(&tx, &task_id, &peer_a(), &files, 100).expect("create outgoing");
	assert_eq!(created.direction, TransferDirection::Outgoing);
	assert_eq!(created.state, TransferTaskState::Queued);
	assert_eq!(created.reason.as_deref(), Some("hashing"));
	assert_eq!(created.files_total, 2);
	assert_eq!(created.bytes_total, 400);
	assert!(tx_list_active_tasks_for_peer(&tx, &peer_a())
		.expect("active list")
		.is_empty());

	// Hash file 0 -> still hashing overall
	let after_0 = tx_record_file_hashed(&tx, &task_id, 0, &h0, 110)
		.expect("hash 0")
		.expect("task present");
	assert_eq!(after_0.reason.as_deref(), Some("hashing"));

	// Hash file 1 -> advances to offering
	let after_1 = tx_record_file_hashed(&tx, &task_id, 1, &h1, 120)
		.expect("hash 1")
		.expect("task present");
	assert_eq!(after_1.state, TransferTaskState::Queued);
	assert_eq!(after_1.reason.as_deref(), Some("offering"));
	assert_eq!(
		tx_list_active_tasks_for_peer(&tx, &peer_a())
			.expect("active list")
			.len(),
		1
	);

	// Authorized outgoing file checks (§3.5.2)
	assert!(
		tx_get_authorized_outgoing_file(&tx, &peer_a(), &task_id, 0, &h0)
			.expect("auth ok")
			.is_some()
	);
	assert!(
		tx_get_authorized_outgoing_file(&tx, &peer_b(), &task_id, 0, &h0)
			.expect("wrong peer")
			.is_none()
	);
	assert!(
		tx_get_authorized_outgoing_file(&tx, &peer_a(), &task_id, 0, &h1)
			.expect("wrong hash")
			.is_none()
	);

	// Peer accepts -> Running(transferring)
	let running = tx_apply_task_reply(&tx, &task_id, true, None, None, 130)
		.expect("apply reply")
		.expect("task");
	assert_eq!(running.state, TransferTaskState::Running);
	assert_eq!(running.reason.as_deref(), Some("transferring"));

	// Commit file 0 -> partial progress
	let p1 = tx_mark_file_committed(&tx, &task_id, 0, None, 140)
		.expect("commit 0")
		.expect("task");
	assert_eq!(p1.state, TransferTaskState::Running);
	assert_eq!(p1.files_done, 1);
	assert_eq!(p1.bytes_done, 120);

	// Commit file 1 -> auto Completed + reason cleared
	let done = tx_mark_file_committed(&tx, &task_id, 1, None, 150)
		.expect("commit 1")
		.expect("task");
	assert_eq!(done.state, TransferTaskState::Completed);
	assert_eq!(done.reason, None);
	assert_eq!(done.files_done, 2);
	assert_eq!(done.bytes_done, 400);

	// Completed task is no longer authorized for reads
	assert!(
		tx_get_authorized_outgoing_file(&tx, &peer_a(), &task_id, 0, &h0)
			.expect("terminal auth")
			.is_none()
	);
	tx.commit().expect("commit");
}

#[test]
fn incoming_offer_policies_idempotency_conflicts_limits_and_controls() {
	let (dir, mut conn) = open_temp_db();
	let manual_policy = test_policy(dir.path(), TransferAcceptPolicy::ManualApprove);
	let auto_policy = test_policy(dir.path(), TransferAcceptPolicy::AutoAcceptTrusted);
	let offer_files = sample_offer_files();
	let task_manual = new_uuid_v7();
	let task_auto = new_uuid_v7();

	let tx = conn
		.transaction_with_behavior(TransactionBehavior::Immediate)
		.expect("begin tx");

	// ManualApprove -> awaiting_accept
	let dec = tx_receive_task_offer(
		&tx,
		&peer_a(),
		&task_manual,
		&offer_files,
		1000,
		100,
		&manual_policy,
		100,
	)
	.expect("receive manual");
	match dec {
		IncomingOfferDecision::Accepted {
			task,
			auto_accepted,
		} => {
			assert!(!auto_accepted);
			assert_eq!(task.state, TransferTaskState::Queued);
			assert_eq!(task.reason.as_deref(), Some("awaiting_accept"));
			assert_eq!(
				task.destination_root.as_deref(),
				Some(manual_policy.download_dir.as_str())
			);
		}
		other => panic!("unexpected decision: {other:?}"),
	}

	// Duplicate active with identical manifest -> DuplicateActive
	let dup = tx_receive_task_offer(
		&tx,
		&peer_a(),
		&task_manual,
		&offer_files,
		1000,
		100,
		&manual_policy,
		105,
	)
	.expect("duplicate offer");
	assert!(matches!(dup, IncomingOfferDecision::DuplicateActive { .. }));

	// Same task_id with different manifest -> TASK_CONFLICT
	let mut mutated = offer_files.clone();
	mutated[0].size_bytes = 401;
	let conflict = tx_receive_task_offer(
		&tx,
		&peer_a(),
		&task_manual,
		&mutated,
		1001,
		100,
		&manual_policy,
		106,
	)
	.expect("conflict offer");
	assert!(matches!(
		conflict,
		IncomingOfferDecision::Rejected { code, .. } if code == error_code::TASK_CONFLICT
	));

	// AutoAcceptTrusted -> accepted
	let auto_dec = tx_receive_task_offer(
		&tx,
		&peer_a(),
		&task_auto,
		&offer_files,
		1000,
		200,
		&auto_policy,
		200,
	)
	.expect("receive auto");
	assert!(matches!(
		auto_dec,
		IncomingOfferDecision::Accepted { auto_accepted: true, ref task }
			if task.reason.as_deref() == Some("accepted")
	));

	// Policy hard limits: too many files, too large, invalid rel_name, pending quota
	let too_many: Vec<TaskFileOffer> = (0..9)
		.map(|i| TaskFileOffer {
			index: i,
			rel_name: format!("f{i}.txt"),
			size_bytes: 10,
			blake3_hex: hash_hex(&[i as u8]),
		})
		.collect();
	assert!(matches!(
		tx_receive_task_offer(&tx, &peer_a(), &new_uuid_v7(), &too_many, 90, 210, &auto_policy, 210)
			.expect("too many"),
		IncomingOfferDecision::Rejected { code, .. } if code == error_code::TASK_LIMIT_EXCEEDED
	));

	let too_big_file = vec![TaskFileOffer {
		index: 0,
		rel_name: "big.bin".to_owned(),
		size_bytes: 1025,
		blake3_hex: hash_hex(b"big"),
	}];
	assert!(matches!(
		tx_receive_task_offer(&tx, &peer_a(), &new_uuid_v7(), &too_big_file, 1025, 220, &auto_policy, 220)
			.expect("too large"),
		IncomingOfferDecision::Rejected { code, .. } if code == error_code::TASK_TOO_LARGE
	));

	let bad_rel = vec![TaskFileOffer {
		index: 0,
		rel_name: "../evil.txt".to_owned(),
		size_bytes: 10,
		blake3_hex: hash_hex(b"evil"),
	}];
	assert!(matches!(
		tx_receive_task_offer(&tx, &peer_a(), &new_uuid_v7(), &bad_rel, 10, 225, &auto_policy, 225)
			.expect("bad rel"),
		IncomingOfferDecision::Rejected { code, .. } if code == error_code::INVALID_REL_NAME
	));

	// Pending bytes currently 2000; another 1001 exceeds 3000 -> TASK_NO_SPACE
	let quota_files = vec![
		TaskFileOffer {
			index: 0,
			rel_name: "q1.bin".to_owned(),
			size_bytes: 600,
			blake3_hex: hash_hex(b"q1"),
		},
		TaskFileOffer {
			index: 1,
			rel_name: "q2.bin".to_owned(),
			size_bytes: 401,
			blake3_hex: hash_hex(b"q2"),
		},
	];
	assert!(matches!(
		tx_receive_task_offer(&tx, &peer_a(), &new_uuid_v7(), &quota_files, 1001, 230, &auto_policy, 230)
			.expect("quota"),
		IncomingOfferDecision::Rejected { code, .. } if code == error_code::TASK_NO_SPACE
	));

	// Control state machine: Accept -> Pause -> Resume -> Fail -> Retry -> Cancel + conflicts
	let accepted = tx_control_task(&tx, &task_manual, TransferControlAction::Accept, None, 300)
		.expect("accept");
	assert_eq!(accepted.reason.as_deref(), Some("accepted"));
	assert!(matches!(
		tx_control_task(&tx, &task_manual, TransferControlAction::Accept, None, 301),
		Err(CoreError::TaskStateConflict { .. })
	));

	let paused =
		tx_control_task(&tx, &task_manual, TransferControlAction::Pause, None, 310).expect("pause");
	assert_eq!(paused.state, TransferTaskState::Paused);
	assert_eq!(paused.reason.as_deref(), Some("user"));
	assert_eq!(
		tx_control_task(&tx, &task_manual, TransferControlAction::Pause, None, 311)
			.expect("idempotent pause")
			.state,
		TransferTaskState::Paused
	);

	let resumed = tx_control_task(&tx, &task_manual, TransferControlAction::Resume, None, 320)
		.expect("resume");
	assert_eq!(resumed.state, TransferTaskState::Queued);
	assert_eq!(resumed.reason.as_deref(), Some("resumed"));

	let failed = tx_fail_task(
		&tx,
		&task_manual,
		TaskErrorCode::TaskVerifyFailed,
		"bad hash",
		330,
	)
	.expect("fail")
	.expect("task");
	assert_eq!(failed.state, TransferTaskState::Failed);
	assert_eq!(
		failed.last_error_code,
		Some(TaskErrorCode::TaskVerifyFailed)
	);
	assert_eq!(failed.files_failed, 2);

	let retried =
		tx_control_task(&tx, &task_manual, TransferControlAction::Retry, None, 340).expect("retry");
	assert_eq!(retried.state, TransferTaskState::Queued);
	assert_eq!(retried.reason.as_deref(), Some("retry"));
	assert_eq!(retried.retry_count, 1);
	assert_eq!(retried.last_error_code, None);
	assert_eq!(retried.files_failed, 0);
	assert!(tx_get_task_files(&tx, &task_manual)
		.expect("files")
		.iter()
		.all(|f| f.state == "queued"));

	assert!(matches!(
		tx_control_task(&tx, &task_manual, TransferControlAction::Retry, None, 341),
		Err(CoreError::TaskStateConflict { .. })
	));

	let cancelled = tx_control_task(&tx, &task_manual, TransferControlAction::Cancel, None, 350)
		.expect("cancel");
	assert_eq!(cancelled.state, TransferTaskState::Cancelled);
	assert!(tx_get_task_files(&tx, &task_manual)
		.expect("files")
		.iter()
		.all(|f| f.state == "cancelled"));
	assert!(matches!(
		tx_control_task(&tx, &task_manual, TransferControlAction::Pause, None, 351),
		Err(CoreError::TaskStateConflict { .. })
	));

	// Reject awaiting_accept task -> Cancelled(rejected)
	let task_reject = new_uuid_v7();
	tx_receive_task_offer(
		&tx,
		&peer_a(),
		&task_reject,
		&offer_files,
		1000,
		250,
		&manual_policy,
		250,
	)
	.expect("receive for reject");
	let rejected = tx_control_task(&tx, &task_reject, TransferControlAction::Reject, None, 255)
		.expect("reject");
	assert_eq!(rejected.state, TransferTaskState::Cancelled);
	assert_eq!(rejected.reason.as_deref(), Some("rejected"));
	assert!(tx_get_task_files(&tx, &task_reject)
		.expect("rejected files")
		.iter()
		.all(|f| f.state == "cancelled"));
	assert!(matches!(
		tx_control_task(&tx, &task_reject, TransferControlAction::Reject, None, 256),
		Err(CoreError::TaskStateConflict { .. })
	));

	// Keyset pagination check
	let page1 = tx_list_tasks_page(
		&tx,
		&TransferTaskQuery {
			limit: Some(1),
			..Default::default()
		},
	)
	.expect("page 1");
	assert_eq!(page1.tasks.len(), 1);
	assert_eq!(page1.tasks[0].task_id, task_reject);
	assert!(page1.next_cursor.is_some());

	let page2 = tx_list_tasks_page(
		&tx,
		&TransferTaskQuery {
			limit: Some(1),
			after_cursor: page1.next_cursor,
			..Default::default()
		},
	)
	.expect("page 2");
	assert_eq!(page2.tasks.len(), 1);
	assert_eq!(page2.tasks[0].task_id, task_auto);
	assert!(page2.next_cursor.is_some());

	let page3 = tx_list_tasks_page(
		&tx,
		&TransferTaskQuery {
			limit: Some(1),
			after_cursor: page2.next_cursor,
			..Default::default()
		},
	)
	.expect("page 3");
	assert_eq!(page3.tasks.len(), 1);
	assert_eq!(page3.tasks[0].task_id, task_manual);
	assert!(page3.next_cursor.is_none());

	tx.commit().expect("commit");
}

// ===========================================================================
// 3. Source preparation, streaming hash, conflict policies & path safety
// ===========================================================================

#[test]
fn prepare_hash_resolve_and_commit_policies_and_path_safety() {
	let dir = tempfile::tempdir().expect("tempdir");
	let src_dir = dir.path().join("src");
	let stage_dir = dir.path().join("staging");
	let dest_dir = dir.path().join("downloads");
	fs::create_dir_all(&src_dir).expect("mkdir src");
	fs::create_dir_all(&stage_dir).expect("mkdir staging");
	fs::create_dir_all(&dest_dir).expect("mkdir dest");

	let src_file = src_dir.join("report.txt");
	fs::write(&src_file, b"hello transfer payload").expect("write src");
	let policy = test_policy(&dest_dir, TransferAcceptPolicy::ManualApprove);

	let prepared = prepare_outgoing_sources(
		&[TransferSource {
			path: src_file.to_string_lossy().into_owned(),
			rel_name: None,
		}],
		&policy,
	)
	.expect("prepare outgoing");
	assert_eq!(prepared.len(), 1);
	assert_eq!(prepared[0].rel_name, "report.txt");
	assert_eq!(prepared[0].size_bytes, 22);

	let (hash, len) = hash_file_streaming(&src_file).expect("stream hash");
	assert_eq!(len, 22);
	assert_eq!(hash, blake3_hash(b"hello transfer payload"));

	// First commit succeeds to exact destination
	let stage1 = stage_dir.join("0.part");
	fs::write(&stage1, b"first version").expect("write stage1");
	let committed1 = commit_staged_file(
		&stage1,
		&dest_dir,
		"report.txt",
		NameConflictPolicy::AutoSuffix,
	)
	.expect("commit 1");
	assert_eq!(
		committed1.file_name().and_then(|n| n.to_str()),
		Some("report.txt")
	);
	assert_eq!(fs::read(&committed1).expect("read 1"), b"first version");
	assert!(!stage1.exists());

	// AutoSuffix on collision -> "report (1).txt", then "report (2).txt"
	let stage2 = stage_dir.join("1.part");
	fs::write(&stage2, b"second version").expect("write stage2");
	let committed2 = commit_staged_file(
		&stage2,
		&dest_dir,
		"report.txt",
		NameConflictPolicy::AutoSuffix,
	)
	.expect("commit 2");
	assert_eq!(
		committed2.file_name().and_then(|n| n.to_str()),
		Some("report (1).txt")
	);
	assert_eq!(fs::read(&committed2).expect("read 2"), b"second version");
	assert_eq!(
		fs::read(&committed1).expect("original intact"),
		b"first version"
	);

	let resolved3 =
		resolve_commit_destination(&dest_dir, "report.txt", NameConflictPolicy::AutoSuffix)
			.expect("resolve 3")
			.expect("some path");
	assert_eq!(
		resolved3.file_name().and_then(|n| n.to_str()),
		Some("report (2).txt")
	);

	// Reject policy returns Ok(None) on resolve and TaskConflict on commit
	assert_eq!(
		resolve_commit_destination(&dest_dir, "report.txt", NameConflictPolicy::Reject)
			.expect("resolve reject"),
		None
	);
	let stage3 = stage_dir.join("2.part");
	fs::write(&stage3, b"third version").expect("write stage3");
	assert!(matches!(
		commit_staged_file(&stage3, &dest_dir, "report.txt", NameConflictPolicy::Reject),
		Err(CoreError::TaskConflict { .. })
	));
	assert!(stage3.exists());
	assert_eq!(
		fs::read(&committed1).expect("original still intact"),
		b"first version"
	);

	// Path safety rejections
	for bad in ["../escape.txt", "CON.txt", "a:b.txt", "trailing."] {
		assert!(
			matches!(
				resolve_commit_destination(&dest_dir, bad, NameConflictPolicy::AutoSuffix),
				Err(CoreError::InvalidArgument { .. })
			),
			"path {bad:?} must be rejected"
		);
	}
	assert!(matches!(
		resolve_commit_destination(
			Path::new("relative/dir"),
			"ok.txt",
			NameConflictPolicy::AutoSuffix
		),
		Err(CoreError::InvalidArgument { .. })
	));
}

// ===========================================================================
// 4. Startup crash recovery & SystemSleep / SystemWake
// ===========================================================================

#[test]
fn startup_reconcile_and_sleep_wake_preserve_user_pause() {
	let (dir, mut conn) = open_temp_db();
	let policy = test_policy(dir.path(), TransferAcceptPolicy::AutoAcceptTrusted);
	let files = sample_offer_files();
	let running_id = new_uuid_v7();
	let user_paused_id = new_uuid_v7();

	let tx = conn
		.transaction_with_behavior(TransactionBehavior::Immediate)
		.expect("begin tx");
	tx_receive_task_offer(&tx, &peer_a(), &running_id, &files, 1000, 100, &policy, 100)
		.expect("insert running");
	tx_receive_task_offer(
		&tx,
		&peer_a(),
		&user_paused_id,
		&files,
		1000,
		101,
		&policy,
		101,
	)
	.expect("insert user paused");

	tx_update_task_state(
		&tx,
		&running_id,
		TransferTaskState::Running,
		Some("transferring"),
		Some("xfer-1"),
		110,
	)
	.expect("set running");
	tx.execute(
		"UPDATE transfer_task_files SET state='transferring' WHERE task_id=?1 AND file_index=0",
		rusqlite::params![&running_id],
	)
	.expect("set file transferring");
	tx_control_task(
		&tx,
		&user_paused_id,
		TransferControlAction::Pause,
		None,
		115,
	)
	.expect("user pause");

	// Startup reconcile: Running -> Queued(app_restart), Paused(user) untouched
	let reconciled = tx_reconcile_on_startup(&tx, 200).expect("reconcile");
	assert_eq!(reconciled, 1);
	let r_task = tx_get_task(&tx, &running_id).expect("get").expect("some");
	assert_eq!(r_task.state, TransferTaskState::Queued);
	assert_eq!(r_task.reason.as_deref(), Some("app_restart"));
	assert_eq!(r_task.current_transfer_id, None);
	assert_eq!(
		tx_get_task_files(&tx, &running_id).expect("files")[0].state,
		"queued"
	);
	let u_task = tx_get_task(&tx, &user_paused_id)
		.expect("get")
		.expect("some");
	assert_eq!(u_task.state, TransferTaskState::Paused);
	assert_eq!(u_task.reason.as_deref(), Some("user"));

	// Move back to Running, then SystemSleep -> Paused(system_suspend), SystemWake -> Queued(system_wake)
	tx_update_task_state(
		&tx,
		&running_id,
		TransferTaskState::Running,
		Some("transferring"),
		Some("xfer-2"),
		210,
	)
	.expect("set running again");

	let slept = tx_apply_system_sleep(&tx, 300).expect("sleep");
	assert_eq!(slept.len(), 1);
	assert_eq!(slept[0].task_id, running_id);
	assert_eq!(slept[0].state, TransferTaskState::Paused);
	assert_eq!(slept[0].reason.as_deref(), Some("system_suspend"));

	let woken = tx_apply_system_wake(&tx, 400).expect("wake");
	assert_eq!(woken.len(), 1);
	assert_eq!(woken[0].task_id, running_id);
	assert_eq!(woken[0].state, TransferTaskState::Queued);
	assert_eq!(woken[0].reason.as_deref(), Some("system_wake"));

	// User-paused task MUST remain Paused(user) across sleep & wake
	let u_after = tx_get_task(&tx, &user_paused_id)
		.expect("get")
		.expect("some");
	assert_eq!(u_after.state, TransferTaskState::Paused);
	assert_eq!(u_after.reason.as_deref(), Some("user"));

	tx.commit().expect("commit");
}
