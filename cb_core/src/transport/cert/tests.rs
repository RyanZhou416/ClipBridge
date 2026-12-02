use super::*;

#[test]
fn fresh_save_creates_random_kek() {
	let dir = tempfile::tempdir().unwrap();
	let (cert_chain, priv_key) = generate_self_signed_cert("clipbridge").unwrap();
	save_cert_and_key(dir.path(), "dev", "acct", &cert_chain, &priv_key).unwrap();

	let kek = fs::read(dir.path().join("tls").join(KEK_FILE)).unwrap();
	assert_eq!(kek.len(), 32, "KEK 必须是 32 字节随机值");

	// 再次加载不再依赖 device_id/account_uid
	let loaded = load_cert_and_key(dir.path(), "other-device", "other-acct")
		.unwrap()
		.expect("cert + key should load");
	assert_eq!(loaded.0[0].as_ref(), cert_chain[0].as_ref());
}

#[test]
fn legacy_key_is_migrated_once() {
	// 构造旧版本格式：cert.der + 固定 salt 派生的 key.encrypted，且没有 kek
	let dir = tempfile::tempdir().unwrap();
	let tls_dir = dir.path().join("tls");
	fs::create_dir_all(&tls_dir).unwrap();

	let CertifiedKey { cert, signing_key } =
		generate_simple_self_signed(vec!["clipbridge".to_string()]).unwrap();
	let cert_der = cert.der().to_vec();
	let key_der = signing_key.serialize_der();
	let legacy_key = derive_encryption_key_legacy("dev", "acct").unwrap();

	fs::write(tls_dir.join(CERT_FILE), &cert_der).unwrap();
	fs::write(
		tls_dir.join(KEY_FILE),
		encrypt_private_key(&legacy_key, &key_der).unwrap(),
	)
	.unwrap();
	assert!(!tls_dir.join(KEK_FILE).exists());

	// 首次加载触发迁移
	let loaded = load_cert_and_key(dir.path(), "dev", "acct")
		.unwrap()
		.expect("legacy cert + key should load");
	assert_eq!(loaded.0[0].as_ref(), cert_der.as_slice());

	let kek = fs::read(tls_dir.join(KEK_FILE)).unwrap();
	assert_eq!(kek.len(), 32, "迁移后必须落盘 32 字节随机 KEK");

	// 迁移完成后，即使 device_id/account_uid 变化也能解密（不再依赖公开广播值）
	let again = load_cert_and_key(dir.path(), "changed-device", "changed-acct")
		.unwrap()
		.expect("cert + key should load with new KEK");
	assert_eq!(again.0[0].as_ref(), cert_der.as_slice());
}

/// L1（可恢复分支）：KEK 与密文不配对 = 身份不匹配 → 清库重建身份，且新身份落盘。
#[test]
fn identity_mismatch_rotates_identity() {
	let dir = tempfile::tempdir().unwrap();
	let (chain, key) = generate_self_signed_cert("cbridge").unwrap();
	save_cert_and_key(dir.path(), "dev", "acct", &chain, &key).unwrap();
	// 换掉 KEK：等价于换账号/换安装后密文与密钥不再配对。
	fs::write(dir.path().join("tls").join(KEK_FILE), [7u8; 32]).unwrap();
	match load_cert_and_key_classified(dir.path(), "dev", "acct") {
		Err(error) => assert_eq!(error.failure, CertLoadFailure::IdentityMismatch),
		Ok(_) => panic!("KEK 与密文不配对时必须报 IdentityMismatch"),
	}
	let (rotated, _key) = get_or_create_cert(dir.path(), "dev", "acct", "cbridge").unwrap();
	assert_ne!(
		rotated[0].as_ref(),
		chain[0].as_ref(),
		"身份不匹配必须轮换证书"
	);
	let loaded = load_cert_and_key(dir.path(), "dev", "acct")
		.unwrap()
		.expect("轮换后的新身份必须可加载");
	assert_eq!(loaded.0[0].as_ref(), rotated[0].as_ref());
}

/// L1（不可恢复分支）：KEK 短读/损坏不是身份不匹配 → fail-closed，绝不删改已有身份。
#[test]
fn corrupt_kek_fails_closed_without_rotating_identity() {
	let dir = tempfile::tempdir().unwrap();
	let (chain, key) = generate_self_signed_cert("cbridge").unwrap();
	save_cert_and_key(dir.path(), "dev", "acct", &chain, &key).unwrap();
	let tls = dir.path().join("tls");
	fs::write(tls.join(KEK_FILE), [1u8; 5]).unwrap(); // 短读
	let before = fs::read(tls.join(CERT_FILE)).unwrap();
	let error = get_or_create_cert(dir.path(), "dev", "acct", "cbridge").unwrap_err();
	assert!(
		format!("{error:#}").contains("expected 32 bytes"),
		"{error:#}"
	);
	assert_eq!(
		fs::read(tls.join(CERT_FILE)).unwrap(),
		before,
		"不可恢复错误不得删除/替换已有证书"
	);
	assert!(tls.join(KEY_FILE).exists(), "不可恢复错误不得删除私钥");
}

/// L1：落盘失败必须返回 Err（只 eprintln 后带着内存证书继续跑会在下一次启动轮换身份）。
#[test]
fn save_failure_is_propagated() {
	let dir = tempfile::tempdir().unwrap();
	// `tls` 占位成普通文件：生成证书后落盘必然失败。
	fs::write(dir.path().join("tls"), b"not a directory").unwrap();
	assert!(get_or_create_cert(dir.path(), "dev", "acct", "cbridge").is_err());
}

/// L1：身份材料用 tmp + rename 原子写：可覆盖已存在文件，且不残留临时文件。
#[test]
fn atomic_identity_writes_replace_without_temp_residue() {
	let dir = tempfile::tempdir().unwrap();
	let (chain, key) = generate_self_signed_cert("cbridge").unwrap();
	save_cert_and_key(dir.path(), "dev", "acct", &chain, &key).unwrap();
	let (chain2, key2) = generate_self_signed_cert("cbridge").unwrap();
	save_cert_and_key(dir.path(), "dev", "acct", &chain2, &key2).unwrap();
	let tls = dir.path().join("tls");
	assert_eq!(fs::read(tls.join(CERT_FILE)).unwrap(), chain2[0].as_ref());
	let mut names: Vec<String> = fs::read_dir(&tls)
		.unwrap()
		.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
		.collect();
	names.sort();
	assert_eq!(
		names.join(","),
		format!("{CERT_FILE},{KEK_FILE},{KEY_FILE}"),
		"tmp + rename 之后不得残留临时文件"
	);
}
