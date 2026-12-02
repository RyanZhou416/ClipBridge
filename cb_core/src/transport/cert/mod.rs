use anyhow::{Context, Result};
use rcgen::{generate_simple_self_signed, CertifiedKey};
use ring::aead;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::convert::TryInto;
use std::fs;
use std::path::{Path, PathBuf};

const CERT_FILE: &str = "cert.der";
const KEY_FILE: &str = "key.encrypted";
/// 每安装随机生成的密钥加密密钥（KEK），与广播字段 device_id/account_uid 无关。
const KEK_FILE: &str = "kek";

/// 证书加载失败的**分类**：决定 `get_or_create_cert` 能不能清库重建身份。
///
/// 设备身份是用户可见的安全状态（配对/信任都绑在这张自签证书上）：只有“密文与
/// 密钥不配对”这种**预期会发生**的身份变化才允许静默重建；IO/权限/短读/KEK 损坏
/// 一律 fail-closed。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CertLoadFailure {
	/// KEK 与 `key.encrypted` 不配对（换账号 / 换安装 / 旧派生值失效）：
	/// 唯一可以自愈的失败。调用方必须记录原因后再轮换身份。
	IdentityMismatch,
	/// 其它一切失败（读取、权限、短读、KEK 文件损坏、迁移写盘失败）：
	/// fail-closed —— 向上抛，**绝不**静默轮换身份。
	Unrecoverable,
}

/// 带分类的证书加载错误：保留原始 anyhow 链（日志用），分类决定调用方能否自愈。
#[derive(Debug)]
pub(crate) struct CertLoadError {
	pub(crate) failure: CertLoadFailure,
	pub(crate) source: anyhow::Error,
}

impl CertLoadError {
	fn unrecoverable(source: anyhow::Error) -> Self {
		Self {
			failure: CertLoadFailure::Unrecoverable,
			source,
		}
	}

	/// 一次解密失败的分类：只有 AES-GCM tag 校验失败可能是“身份不匹配”。
	fn from_decrypt(source: anyhow::Error) -> Self {
		let failure = if source.downcast_ref::<KeyMismatch>().is_some() {
			CertLoadFailure::IdentityMismatch
		} else {
			CertLoadFailure::Unrecoverable
		};
		Self { failure, source }
	}
}

/// “密钥与密文不配对”的标记错误：由 [`decrypt_private_key`] 在 tag 校验失败时挂上。
///
/// 用标记类型而不是字符串匹配：分类判据必须是**类型**，否则改一句错误文案就会让
/// “清库重建身份”这条安全分支失效或误触发。
#[derive(Debug)]
struct KeyMismatch;

impl std::fmt::Display for KeyMismatch {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		write!(
			f,
			"private key does not match the current KEK (identity mismatch)"
		)
	}
}

impl std::error::Error for KeyMismatch {}

/// 同目录临时文件 + `rename` 的原子写（同一卷上 rename 是原子替换）。
///
/// 为什么不用 `fs::write` 覆盖：证书/私钥/KEK 是**身份**材料，半截文件会让下一次
/// 启动走“解不开”分支（轮换身份）。临时文件名带 pid，避免同目录多进程竞争。
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
	let mut tmp_name = path
		.file_name()
		.map(std::ffi::OsString::from)
		.unwrap_or_default();
	tmp_name.push(format!(".{}.tmp", std::process::id()));
	let tmp = path.with_file_name(tmp_name);
	fs::write(&tmp, bytes).with_context(|| format!("failed to write {}", tmp.display()))?;
	if let Err(error) = fs::rename(&tmp, path) {
		// rename 失败时尽力清理临时文件；原目标文件保持不变。
		let _ = fs::remove_file(&tmp);
		return Err(error)
			.with_context(|| format!("failed to rename {} -> {}", tmp.display(), path.display()));
	}
	Ok(())
}

/// 获取证书存储目录路径
fn get_tls_dir(data_dir: impl AsRef<Path>) -> PathBuf {
	data_dir.as_ref().join("tls")
}

/// legacy-once migration：旧版本用固定 salt 从 device_id+account_uid 派生加密密钥。
/// 由于这两个值会通过 mDNS 明文广播，该派生值不再用于新数据；
/// 仅用于首次加载旧 `key.encrypted` 时解密一次，随后立即迁移到随机 KEK。
fn derive_encryption_key_legacy(device_id: &str, account_uid: &str) -> Result<[u8; 32]> {
	use argon2::{Algorithm, Argon2, Params, Version};

	let salt = b"ClipBridge:cert_key:v1"; // 固定 salt（历史遗留，仅为迁移保留）
	let mut output = [0u8; 32];

	// 参数：m=65536 KiB (64 MiB), t=3, p=1
	let params = Params::new(65536, 3, 1, Some(32))
		.map_err(|e| anyhow::anyhow!("failed to create Argon2 params: {e:?}"))?;
	let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);

	// 输入：device_id + account_uid
	let password = format!("{device_id}{account_uid}");
	argon2
		.hash_password_into(password.as_bytes(), salt, &mut output)
		.map_err(|e| anyhow::anyhow!("failed to derive encryption key: {e:?}"))?;

	Ok(output)
}

/// 生成 32 字节随机 KEK（来自系统 CSPRNG，与 device_id/account_uid 无关）
fn generate_random_kek() -> Result<[u8; 32]> {
	use ring::rand::{SecureRandom, SystemRandom};

	let mut kek = [0u8; 32];
	SystemRandom::new()
		.fill(&mut kek)
		.map_err(|e| anyhow::anyhow!("failed to generate random KEK: {e:?}"))?;
	Ok(kek)
}

/// 持久化 KEK（原子写），并在 Unix 上收紧为 0600。
fn write_kek(kek_path: &Path, kek: &[u8; 32]) -> Result<()> {
	write_atomic(kek_path, kek).context("failed to write kek file")?;

	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt;
		fs::set_permissions(kek_path, fs::Permissions::from_mode(0o600))
			.context("failed to set kek file permissions")?;
	}
	// Windows：tls/kek 位于用户数据目录，依赖用户 profile 目录的 ACL 保护；
	// 这里不额外设置 ACL（Windows 没有与 0o600 等价的简单语义）。
	Ok(())
}

/// 读取或创建每安装的随机 KEK。
///
/// 迁移路径（legacy-once migration）：当 `tls/kek` 不存在但 `tls/key.encrypted`
/// 存在时，先用旧的“固定 salt + device_id+account_uid”派生值解密；成功后立刻
/// 生成新的随机 KEK 重新加密私钥并写入 `tls/kek`，之后不再依赖公开广播字段。
///
/// 错误带分类：只有“密文与密钥不配对”是 [`CertLoadFailure::IdentityMismatch`]，
/// 其余（IO/短读/KEK 损坏）都是 [`CertLoadFailure::Unrecoverable`]。
fn load_or_create_kek(
	tls_dir: &Path,
	device_id: &str,
	account_uid: &str,
) -> std::result::Result<[u8; 32], CertLoadError> {
	let kek_path = tls_dir.join(KEK_FILE);
	if kek_path.exists() {
		let raw = fs::read(&kek_path).map_err(|e| {
			CertLoadError::unrecoverable(anyhow::Error::new(e).context("failed to read kek file"))
		})?;
		let kek: [u8; 32] = raw.as_slice().try_into().map_err(|_| {
			// 短读/损坏的 KEK 不是身份不匹配：fail-closed，不静默换身份。
			CertLoadError::unrecoverable(anyhow::anyhow!(
				"invalid kek file: expected 32 bytes, got {}",
				raw.len()
			))
		})?;
		return Ok(kek);
	}

	fs::create_dir_all(tls_dir).map_err(|e| {
		CertLoadError::unrecoverable(
			anyhow::Error::new(e).context("failed to create tls directory"),
		)
	})?;

	let key_path = tls_dir.join(KEY_FILE);
	if key_path.exists() {
		// legacy-once migration：只在这里使用旧派生值
		let legacy_key = derive_encryption_key_legacy(device_id, account_uid).map_err(|e| {
			CertLoadError::unrecoverable(e.context("legacy migration: failed to derive legacy key"))
		})?;
		let encrypted_key = fs::read(&key_path).map_err(|e| {
			CertLoadError::unrecoverable(
				anyhow::Error::new(e).context("failed to read encrypted key file"),
			)
		})?;
		// 旧派生值随 device_id/account_uid 变化 → 解不开就是身份不匹配（可重建）。
		let key_der = decrypt_private_key(&legacy_key, &encrypted_key).map_err(|error| {
			CertLoadError::from_decrypt(
				error.context("legacy migration: failed to decrypt private key with legacy key"),
			)
		})?;

		let kek = generate_random_kek().map_err(CertLoadError::unrecoverable)?;
		let reencrypted = encrypt_private_key(&kek, &key_der).map_err(|e| {
			CertLoadError::unrecoverable(
				e.context("legacy migration: failed to re-encrypt private key"),
			)
		})?;
		// 先写新私钥，再写 KEK 标记迁移完成；即使中途崩溃也只是重新生成证书。
		write_atomic(&key_path, &reencrypted).map_err(|e| {
			CertLoadError::unrecoverable(
				e.context("legacy migration: failed to rewrite encrypted key file"),
			)
		})?;
		write_kek(&kek_path, &kek).map_err(CertLoadError::unrecoverable)?;
		eprintln!("[Transport] Migrated legacy cert key to a per-install random KEK");
		return Ok(kek);
	}

	let kek = generate_random_kek().map_err(CertLoadError::unrecoverable)?;
	write_kek(&kek_path, &kek).map_err(CertLoadError::unrecoverable)?;
	Ok(kek)
}

/// 使用 AES-256-GCM 加密私钥
fn encrypt_private_key(key: &[u8; 32], plaintext: &[u8]) -> Result<Vec<u8>> {
	use ring::rand::{SecureRandom, SystemRandom};

	let unbound_key = aead::UnboundKey::new(&aead::AES_256_GCM, key)
		.map_err(|e| anyhow::anyhow!("failed to create key: {e:?}"))?;
	let sealing_key = aead::LessSafeKey::new(unbound_key);

	// 生成随机 nonce（12 字节用于 GCM）
	let mut nonce_bytes = [0u8; 12];
	let rng = SystemRandom::new();
	rng.fill(&mut nonce_bytes)
		.map_err(|e| anyhow::anyhow!("failed to generate nonce: {e:?}"))?;
	let nonce = aead::Nonce::assume_unique_for_key(nonce_bytes);

	// 加密
	let mut in_out = plaintext.to_vec();
	let tag = sealing_key
		.seal_in_place_separate_tag(nonce, aead::Aad::empty(), &mut in_out)
		.map_err(|e| anyhow::anyhow!("encryption failed: {e:?}"))?;

	// 组合：nonce (12 bytes) + ciphertext + tag (16 bytes)
	let mut result = nonce_bytes.to_vec();
	result.extend_from_slice(&in_out);
	result.extend_from_slice(tag.as_ref());

	Ok(result)
}

/// 使用 AES-256-GCM 解密私钥
fn decrypt_private_key(key: &[u8; 32], encrypted: &[u8]) -> Result<Vec<u8>> {
	if encrypted.len() < 12 + 16 {
		anyhow::bail!("encrypted data too short");
	}

	let unbound_key = aead::UnboundKey::new(&aead::AES_256_GCM, key)
		.map_err(|e| anyhow::anyhow!("failed to create key: {e:?}"))?;
	let opening_key = aead::LessSafeKey::new(unbound_key);

	// 分离 nonce、ciphertext 和 tag
	let nonce_bytes: [u8; 12] = encrypted[0..12]
		.try_into()
		.map_err(|_| anyhow::anyhow!("invalid nonce length"))?;
	let nonce = aead::Nonce::assume_unique_for_key(nonce_bytes);

	let tag_start = encrypted.len() - 16;
	let ciphertext = &encrypted[12..tag_start];
	let tag_bytes = &encrypted[tag_start..];

	// 组合 ciphertext + tag
	let mut in_out = ciphertext.to_vec();
	in_out.extend_from_slice(tag_bytes);

	// 解密
	//
	// tag 校验失败 = 密钥与密文不配对（换账号/换安装/KEK 被替换）：挂上
	// [`KeyMismatch`] 标记，让上层按“可自愈的身份不匹配”处理；其它错误保持普通
	// anyhow（不可恢复）。
	let plaintext = opening_key
		.open_in_place(nonce, aead::Aad::empty(), &mut in_out)
		.map_err(|e| {
			anyhow::Error::new(KeyMismatch).context(format!("decryption failed: {e:?}"))
		})?;

	Ok(plaintext.to_vec())
}

/// 加载已保存的证书和私钥（带失败分类）。
///
/// # Errors
/// - [`CertLoadFailure::IdentityMismatch`]：KEK 与 `key.encrypted` 不配对，调用方
///   可以清库重建身份（必须记录原因）；
/// - [`CertLoadFailure::Unrecoverable`]：IO/权限/短读/KEK 损坏等，必须 fail-closed。
fn load_cert_and_key_classified(
	data_dir: impl AsRef<Path>,
	device_id: &str,
	account_uid: &str,
) -> std::result::Result<
	Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>,
	CertLoadError,
> {
	let tls_dir = get_tls_dir(data_dir);
	let cert_path = tls_dir.join(CERT_FILE);
	let key_path = tls_dir.join(KEY_FILE);

	// 如果证书或私钥文件不存在，返回 None
	if !cert_path.exists() || !key_path.exists() {
		return Ok(None);
	}

	// 读取证书
	let cert_der = fs::read(&cert_path).map_err(|e| {
		CertLoadError::unrecoverable(anyhow::Error::new(e).context("failed to read cert file"))
	})?;
	let cert = CertificateDer::from(cert_der);
	let cert_chain = vec![cert];

	// 先确保 KEK 已就绪（首次遇到旧格式时会在此时把 key.encrypted 迁移重写），
	// 再读取密文，避免用新 KEK 去解密迁移前的旧密文。
	let encryption_key = load_or_create_kek(&tls_dir, device_id, account_uid)?;

	let encrypted_key = fs::read(&key_path).map_err(|e| {
		CertLoadError::unrecoverable(
			anyhow::Error::new(e).context("failed to read encrypted key file"),
		)
	})?;

	let key_der = decrypt_private_key(&encryption_key, &encrypted_key).map_err(|error| {
		CertLoadError::from_decrypt(error.context("failed to decrypt private key"))
	})?;

	let key_pkcs8 = PrivatePkcs8KeyDer::from(key_der);
	let priv_key = PrivateKeyDer::from(key_pkcs8);

	Ok(Some((cert_chain, priv_key)))
}

/// 加载已保存的证书和私钥（不暴露分类：出错一律 `Err`）。
pub fn load_cert_and_key(
	data_dir: impl AsRef<Path>,
	device_id: &str,
	account_uid: &str,
) -> Result<Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>> {
	load_cert_and_key_classified(data_dir, device_id, account_uid)
		.map_err(|error| error.source.context("failed to load persisted cert/key"))
}

/// 保存证书和私钥到磁盘（私钥加密）
pub fn save_cert_and_key(
	data_dir: impl AsRef<Path>,
	device_id: &str,
	account_uid: &str,
	cert_chain: &[CertificateDer],
	priv_key: &PrivateKeyDer,
) -> Result<()> {
	let tls_dir = get_tls_dir(data_dir);

	// 确保目录存在
	fs::create_dir_all(&tls_dir).context("failed to create tls directory")?;

	// 保存证书（取第一个证书）：tmp + rename，避免半截文件
	if let Some(cert) = cert_chain.first() {
		let cert_path = tls_dir.join(CERT_FILE);
		write_atomic(&cert_path, cert.as_ref()).context("failed to write cert file")?;
	}

	// 提取私钥的 PKCS#8 DER 格式
	let key_der = match priv_key {
		PrivateKeyDer::Pkcs8(key_pkcs8) => key_pkcs8.secret_pkcs8_der().to_vec(),
		PrivateKeyDer::Sec1(_) => {
			anyhow::bail!("SEC1 key format not supported for persistence");
		}
		PrivateKeyDer::Pkcs1(_) => {
			anyhow::bail!("PKCS1 key format not supported for persistence");
		}
		_ => {
			anyhow::bail!("Unknown private key format");
		}
	};

	// 读取（或首次创建/迁移）每安装随机 KEK
	let encryption_key = load_or_create_kek(&tls_dir, device_id, account_uid).map_err(|error| {
		error
			.source
			.context("failed to load or create encryption key")
	})?;

	// 加密私钥
	let encrypted_key =
		encrypt_private_key(&encryption_key, &key_der).context("failed to encrypt private key")?;

	// 保存加密后的私钥（tmp + rename）
	let key_path = tls_dir.join(KEY_FILE);
	write_atomic(&key_path, &encrypted_key).context("failed to write encrypted key file")?;

	Ok(())
}

/// 生成新的自签名证书
pub fn generate_self_signed_cert(
	common_name: &str,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
	let subject_alt_names = vec![common_name.to_string()];

	let CertifiedKey { cert, signing_key } = generate_simple_self_signed(subject_alt_names)
		.context("rcgen::generate_simple_self_signed failed")?;

	let cert_chain = vec![CertificateDer::from(cert.der().to_vec())];
	let key_der = PrivatePkcs8KeyDer::from(signing_key.serialize_der());
	let priv_key = PrivateKeyDer::from(key_der);

	Ok((cert_chain, priv_key))
}

/// 获取或创建证书（优先加载已保存的，不存在则生成并保存）
///
/// # 身份轮换的**唯一**触发条件
/// 只有“密文与 KEK 不配对”（[`CertLoadFailure::IdentityMismatch`]：换账号/换安装/
/// 旧派生值失效）才清库重建身份，并记录原因（身份轮换是用户可见事件：既有配对/
/// 信任都会失效）。IO/权限/短读/KEK 损坏一律 fail-closed 上抛——静默换身份会把
/// “磁盘坏了”伪装成“设备换了”，而且重建后的身份同样可能写不进去。
pub fn get_or_create_cert(
	data_dir: impl AsRef<Path>,
	device_id: &str,
	account_uid: &str,
	common_name: &str,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
	// 尝试加载已保存的证书
	match load_cert_and_key_classified(&data_dir, device_id, account_uid) {
		Ok(Some((cert_chain, priv_key))) => {
			// 成功加载，直接返回
			return Ok((cert_chain, priv_key));
		}
		Ok(None) => {
			// 不存在，生成新证书
		}
		Err(error) if error.failure == CertLoadFailure::IdentityMismatch => {
			// 可恢复：旧身份材料已不可解密。先清库再重建，并记录**原因**。
			eprintln!(
				"[Transport] Persisted cert/key cannot be decrypted with the current KEK \
                 (identity mismatch: {:#}); rotating this installation's device identity \
                 (clearing {})",
				error.source,
				get_tls_dir(&data_dir).display()
			);
			clear_local_cert(&data_dir)
				.context("failed to clear unusable cert/key before identity rotation")?;
		}
		Err(error) => {
			// 不可恢复：fail-closed，绝不轮换身份。
			return Err(error
				.source
				.context("failed to load persisted cert/key (not an identity mismatch)"));
		}
	}

	// 生成新证书
	let (cert_chain, priv_key) =
		generate_self_signed_cert(common_name).context("generate_self_signed_cert failed")?;

	// 保存到磁盘：失败必须上抛（旧实现只 eprintln 后继续跑，下一次启动又要轮换身份）
	save_cert_and_key(&data_dir, device_id, account_uid, &cert_chain, &priv_key)
		.context("failed to persist generated cert/key")?;

	Ok((cert_chain, priv_key))
}

/// 清除本地证书（删除 tls 目录）
///
/// tls/ 目录同时包含 cert.der、key.encrypted 与 kek，整体删除即完成重置。
pub fn clear_local_cert(data_dir: impl AsRef<Path>) -> Result<()> {
	let tls_dir = get_tls_dir(data_dir);
	if tls_dir.exists() {
		fs::remove_dir_all(&tls_dir).context("failed to remove tls directory")?;
	}
	Ok(())
}

#[cfg(test)]
mod tests;
