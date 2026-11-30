//! F1/F2 回归：远端路径注入与“未完成认证就接受 AuthOk”的防线。
//!
//! 这些用例全部 socket-free：只覆盖 actor 中可独立测试的纯函数/状态机
//! （`PeerIdentity`、`ensure_*`、`finish_client_auth_ok`、出站路径解析）。
//!
//! t52 阶段 2（纯移动，零语义变更）：原 `sender_auth_hardening_tests` 模块内容。

use super::super::*;

use crate::cas::Cas;
use crate::model::{FileMeta, ItemContent, ItemMeta, ItemPreview};
use std::sync::atomic::AtomicBool;

fn file_meta(file_id: &str, sha: &str, local_path: Option<&std::path::Path>) -> FileMeta {
	FileMeta {
		file_id: file_id.to_string(),
		rel_name: "payload.bin".to_string(),
		size_bytes: 10,
		sha256: Some(sha.to_string()),
		local_path: local_path.map(|p| p.to_string_lossy().to_string()),
	}
}

fn file_list_meta(item_id: &str, owner_device_id: &str, file: FileMeta) -> ItemMeta {
	ItemMeta {
		ty: "ItemMeta".to_string(),
		item_id: item_id.to_string(),
		kind: ItemKind::FileList,
		created_ts_ms: 1,
		source_device_id: owner_device_id.to_string(),
		source_device_name: None,
		size_bytes: 10,
		preview: ItemPreview::default(),
		content: ItemContent {
			mime: "application/x-clipbridge-files".to_string(),
			sha256: "a".repeat(64),
			total_bytes: 10,
		},
		files: vec![file],
		expires_ts_ms: None,
	}
}

// --- F2: 握手身份状态机 ---

/// Hello/HelloAck 的 ID 只进入 pending；认证完成前 `committed` 必须为空。
#[test]
fn peer_id_is_pending_until_auth_then_committed() {
	let mut peer = PeerIdentity::with_expected(Some("srv-expected".to_string()));
	peer.note_pending("srv-expected".to_string()).unwrap();

	assert!(peer.committed().is_none(), "认证前不得提交对端身份");
	assert_eq!(peer.pending(), Some("srv-expected"));
	// pending 只用于内部日志/TOFU，不会进入 SessionHandle::peer_id。
	assert_eq!(peer.display(), Some("srv-expected"));

	let committed = peer.commit().expect("commit after auth");
	assert_eq!(committed, "srv-expected");
	assert_eq!(peer.committed(), Some("srv-expected"));
	assert!(peer.pending().is_none(), "commit 后 pending 必须被清空");
}

/// HelloAck.server_device_id 与拨号目标不一致时必须在写 pending 之前失败。
#[test]
fn hello_ack_with_wrong_device_id_fails_before_pending() {
	assert!(validate_hello_ack_device(Some("srv-a"), "srv-a").is_ok());
	// 服务端主动连接时（expected=None）只能接受通告值。
	assert!(validate_hello_ack_device(None, "anything").is_ok());

	let mut peer = PeerIdentity::with_expected(Some("srv-a".to_string()));
	let err = peer
		.note_pending("srv-evil".to_string())
		.expect_err("ID mismatch must fail the session before TOFU");
	assert!(
		err.to_string().contains("mismatch"),
		"unexpected error: {err}"
	);
	assert!(peer.pending().is_none(), "mismatch 不能写入 pending");
	assert!(peer.committed().is_none());

	let mut unknown_target = PeerIdentity::with_expected(None);
	unknown_target.note_pending("srv-x".to_string()).unwrap();
	assert!(unknown_target.committed().is_none());
}

/// 认证前到达的 AuthOk：不得进入 Online，不得调用 TOFU，不得写 trusted_peers。
#[tokio::test]
async fn auth_ok_before_opaque_completion_rejected_without_pinning() {
	let dir = tempfile::tempdir().unwrap();
	// t19：写连接交给 `cb-store` 执行体（宿主必须活到测试结束）。
	let store = Store::open(dir.path()).unwrap();
	let reader = Arc::new(crate::store::StoreReader::with_size(dir.path(), 1));
	let (store, _store_host) = crate::planes::store::StoreHost::spawn(store, reader);
	let mut peer = PeerIdentity::with_expected(Some("srv-a".to_string()));
	peer.note_pending("srv-a".to_string()).unwrap();

	// 客户端只发过 Hello，尚未完成 OPAQUE（例如恶意服务端在 HelloAck 后
	// 立刻插一个 AuthOk）。
	let early_state = SessionState::Handshaking(HandshakeStep::WaitingForHelloAck);
	assert!(
		ensure_auth_ok_after_opaque(&early_state).is_err(),
		"AuthOk must be rejected before OPAQUE completes"
	);

	let tofu_called = Arc::new(AtomicBool::new(false));
	let called = tofu_called.clone();
	let store_for_pin = store.clone();
	let result = finish_client_auth_ok(&early_state, &mut peer, move |device_id| {
		called.store(true, Ordering::SeqCst);
		let store = store_for_pin.clone();
		let device_id = device_id.to_string();
		async move { tofu_check_and_pin(&store, "uid".to_string(), device_id, "fp".into()).await }
	})
	.await;

	assert!(result.is_err());
	assert!(
		!tofu_called.load(Ordering::SeqCst),
		"TOFU must not run before OPAQUE completes"
	);
	assert!(
		peer.committed().is_none(),
		"unauthenticated ID must not be committed"
	);
	let store = Store::open(dir.path()).unwrap();
	assert!(
		store
			.get_peer_fingerprint("uid", "srv-a")
			.unwrap()
			.is_none(),
		"early AuthOk must not write trusted_peers"
	);
}

/// OPAQUE 完成（WaitingAuthOk）后 AuthOk 才被接受：TOFU 成功后才提交身份。
#[tokio::test]
async fn auth_ok_after_opaque_pins_then_commits() {
	let dir = tempfile::tempdir().unwrap();
	// t19：写连接交给 `cb-store` 执行体（宿主必须活到测试结束）。
	let store = Store::open(dir.path()).unwrap();
	let reader = Arc::new(crate::store::StoreReader::with_size(dir.path(), 1));
	let (store, _store_host) = crate::planes::store::StoreHost::spawn(store, reader);
	let mut peer = PeerIdentity::with_expected(Some("srv-ok".to_string()));
	peer.note_pending("srv-ok".to_string()).unwrap();

	let state = SessionState::Handshaking(HandshakeStep::WaitingAuthOk);
	assert!(ensure_auth_ok_after_opaque(&state).is_ok());
	let store_for_pin = store.clone();
	let committed = finish_client_auth_ok(&state, &mut peer, move |device_id| {
		let store = store_for_pin.clone();
		let device_id = device_id.to_string();
		async move { tofu_check_and_pin(&store, "uid".to_string(), device_id, "fp".into()).await }
	})
	.await
	.expect("AuthOk after OPAQUE should succeed");

	assert_eq!(committed, "srv-ok");
	assert_eq!(peer.committed(), Some("srv-ok"));
	let store = Store::open(dir.path()).unwrap();
	assert_eq!(
		store
			.get_peer_fingerprint("uid", "srv-ok")
			.unwrap()
			.as_deref(),
		Some("fp"),
		"TOFU must pin only after the AuthOk gate passes"
	);
}

/// 服务端 OPAQUE 阶段必须按顺序推进：重复 OpaqueStart / 乱序 OpaqueFinish 拒绝。
#[test]
fn opaque_stages_reject_out_of_order_frames() {
	let waiting_start = SessionState::Handshaking(HandshakeStep::OpaqueStart);
	assert!(
		ensure_handshake_step(&waiting_start, &HandshakeStep::OpaqueStart, "OpaqueStart").is_ok()
	);
	assert!(
		ensure_handshake_step(&waiting_start, &HandshakeStep::OpaqueFinish, "OpaqueFinish")
			.is_err(),
		"OpaqueFinish before OpaqueStart must be rejected"
	);
	assert!(
		ensure_handshake_step(&waiting_start, &HandshakeStep::OpaqueStart, "OpaqueStart").is_ok()
	);

	let waiting_finish = SessionState::Handshaking(HandshakeStep::OpaqueFinish);
	assert!(
		ensure_handshake_step(&waiting_finish, &HandshakeStep::OpaqueStart, "OpaqueStart").is_err(),
		"duplicate OpaqueStart must not reset the server state"
	);
	assert!(ensure_handshake_step(
		&waiting_finish,
		&HandshakeStep::OpaqueFinish,
		"OpaqueFinish"
	)
	.is_ok());
}

// --- F1: 出站内容路径解析 ---

/// 远端 item 的 local_path 不可用：没有 CAS 时必须解析失败；有 CAS 时只走 CAS。
#[test]
fn remote_owned_local_path_is_ignored_and_cas_is_used() {
	let dir = tempfile::tempdir().unwrap();
	let cas = Cas::new(dir.path().join("cas")).unwrap();
	let secret = dir.path().join("victim-secret.docx");
	std::fs::write(&secret, b"top-secret").unwrap();
	let secret_str = secret.to_string_lossy().to_string();
	let sha = "c".repeat(64);

	// 远端 owner + 真实存在的 local_path + 无 CAS => 拒绝（None）。
	assert!(
		resolve_outbound_content_path(
			Some("peer-evil"),
			"local-dev",
			&sha,
			Some(&secret_str),
			&cas,
		)
		.unwrap()
		.is_none(),
		"remote-owned local_path must never be served"
	);

	// 远端 owner + CAS 命中 => 只返回 CAS blob，不返回 local_path。
	cas.put_if_absent(&sha, b"cas-bytes", "tmp-resolve")
		.unwrap();
	let (path, resolved_sha) = resolve_outbound_content_path(
		Some("peer-evil"),
		"local-dev",
		&sha,
		Some(&secret_str),
		&cas,
	)
	.unwrap()
	.expect("CAS fallback must resolve");
	assert_eq!(resolved_sha, sha);
	assert_eq!(path, cas.blob_path(&sha).unwrap());
	assert_eq!(std::fs::read(&path).unwrap(), b"cas-bytes");

	// owner 未知（item 不存在/旧数据）同样不能使用 local_path。
	assert!(
		resolve_outbound_content_path(None, "local-dev", "", Some(&secret_str), &cas)
			.unwrap()
			.is_none()
	);
}

/// 端到端回归：经 `insert_remote_item` 落库的远端 metadata 不再带有 local_path，
/// 即使磁盘上的目标文件真实存在也无法被 ContentGet 使用。
#[test]
fn insert_remote_item_is_not_usable_for_content_get() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	let secret = dir.path().join("victim-secret.docx");
	std::fs::write(&secret, b"top-secret").unwrap();
	let sha = "d".repeat(64);
	let meta = file_list_meta(
		"item-evil",
		"peer-evil",
		file_meta("file-evil", &sha, Some(&secret)),
	);
	store.insert_remote_item("uid", &meta, 1).unwrap();

	let owner = store.get_item_owner("item-evil").unwrap().unwrap();
	let fmeta = store
		.get_file_meta("item-evil", "file-evil")
		.unwrap()
		.unwrap();
	assert!(fmeta.local_path.is_none(), "入库时必须剥离 local_path");

	let cas = Cas::new(dir.path().join("cas")).unwrap();
	assert!(
		resolve_outbound_content_path(
			Some(&owner),
			"local-dev",
			fmeta.sha256.as_deref().unwrap(),
			fmeta.local_path.as_deref(),
			&cas,
		)
		.unwrap()
		.is_none(),
		"remote item must not resolve to the local file"
	);
}

/// 本地 owner 的合法行为保持不变：未归档的原始文件仍可直接读取。
#[test]
fn local_owned_item_keeps_using_local_path() {
	let dir = tempfile::tempdir().unwrap();
	let mut store = Store::open(dir.path()).unwrap();
	let secret = dir.path().join("local-original.docx");
	std::fs::write(&secret, b"local-content").unwrap();
	let sha = "e".repeat(64);
	let meta = file_list_meta(
		"item-local",
		"local-dev",
		file_meta("file-local", &sha, Some(&secret)),
	);
	store.insert_meta_and_history("uid", &meta, 1).unwrap();

	let owner = store.get_item_owner("item-local").unwrap().unwrap();
	assert_eq!(owner, "local-dev");
	let fmeta = store
		.get_file_meta("item-local", "file-local")
		.unwrap()
		.unwrap();
	assert_eq!(
		fmeta.local_path.as_deref(),
		Some(secret.to_string_lossy().as_ref()),
		"本地 ingest 必须保留 local_path"
	);

	let cas = Cas::new(dir.path().join("cas")).unwrap();
	let (path, _) = resolve_outbound_content_path(
		Some(&owner),
		"local-dev",
		fmeta.sha256.as_deref().unwrap(),
		fmeta.local_path.as_deref(),
		&cas,
	)
	.unwrap()
	.expect("local-owned item may use local_path");
	assert_eq!(path, secret);
}
