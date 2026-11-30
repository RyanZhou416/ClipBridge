//! content 内**唯一**路径安全入口（§4.11.2 #6）。
//!
//! 三类校验不再分散在 blob/sweep 里：
//! 1. hash 校验 —— 一律走 [`parse_sha256`]（构造 `Sha256Hex` 即校验）；
//! 2. 越界检查 —— 一律走 [`ensure_within_cache`]（父目录 canonicalize + 前缀判定）；
//! 3. `file_name` 白名单 —— 一律走 [`validate_file_name`] / [`tmp_path`]。
//!
//! 本文件只做委托，不含策略：策略仍在 `util::path`（L0 唯一实现）与 `model::Sha256Hex`。

use std::path::{Path, PathBuf};

use crate::model::Sha256Hex;
use crate::util::path::{ensure_within_root, safe_join, validate_component};

/// 解析并校验小写 64 hex（`Sha256Hex` 构造即校验）：content 内唯一 hash 校验入口。
pub(super) fn parse_sha256(raw: &str) -> anyhow::Result<Sha256Hex> {
	Ok(Sha256Hex::try_from(raw)?)
}

/// 文件名/传输 ID 白名单（单一安全分量）：content 内唯一 `file_name` 白名单入口。
pub(super) fn validate_file_name(name: &str) -> anyhow::Result<()> {
	validate_component(name)
}

/// `<tmp_dir>/<transfer_id>`：白名单 + 安全 join，content 内唯一临时路径入口。
pub(super) fn tmp_path(tmp_dir: &Path, transfer_id: &str) -> anyhow::Result<PathBuf> {
	safe_join(tmp_dir, transfer_id)
}

/// `target` 的父目录 canonicalize 后必须位于缓存根内：content 内唯一越界检查入口。
pub(super) fn ensure_within_cache(cache_dir: &Path, target: &Path) -> anyhow::Result<()> {
	ensure_within_root(cache_dir, target)
}

/// sweep 判定：文件名是否为 CAS 自己生成的 64 hex。
pub(super) fn is_blob_file_name(name: &str) -> bool {
	Sha256Hex::try_from(name).is_ok()
}

#[cfg(test)]
mod tests {

	use crate::content::*;

	fn valid_hash() -> String {
		"0123456789abcdef".repeat(4)
	}

	/// F14：网络派生分量（tmp transfer id / materialize filename）在 Windows 上
	/// 必须走同一套校验；普通与 Unicode 名字仍可 materialize。
	#[cfg(windows)]
	#[test]
	fn materialize_file_and_tmp_reject_windows_unsafe_names() {
		let dir = tempfile::tempdir().unwrap();
		let cas = Cas::new(dir.path()).unwrap();
		let sha = cas.put_blob(b"hello").unwrap();

		for bad in ["CON", "NUL", "COM1", "a:b", "report.pdf.", "trailing "] {
			assert!(
				cas.materialize_file(&sha, "tid", bad).is_err(),
				"materialize filename must reject: {bad:?}"
			);
			assert!(
				cas.materialize_file(&sha, bad, "a.txt").is_err(),
				"materialize transfer id must reject: {bad:?}"
			);
			assert!(
				cas.get_tmp_path(bad).is_err(),
				"get_tmp_path must reject: {bad:?}"
			);
		}

		assert!(cas.materialize_file(&sha, "tid-1", "报告.txt").is_ok());
		assert!(cas.get_tmp_path("transfer-1").is_ok());
	}

	#[test]
	fn blob_path_is_validated() {
		let dir = tempfile::tempdir().unwrap();
		let cas = Cas::new(dir.path()).unwrap();
		let p = cas.blob_path(&valid_hash()).unwrap();
		assert!(p.starts_with(&cas.blobs_dir));
		assert_eq!(p.file_name().unwrap().to_str().unwrap(), valid_hash());
		// 穿越/空值必须在进入文件系统前失败
		assert!(cas.blob_path("../x").is_err());
		assert!(cas.blob_path("").is_err());
		assert!(!cas.blob_exists("../x"));
	}

	#[test]
	fn materialize_file_rejects_unsafe_names() {
		let dir = tempfile::tempdir().unwrap();
		let cas = Cas::new(dir.path()).unwrap();
		let sha = cas.put_blob(b"hello").unwrap();

		for bad in ["../a", "/etc/passwd", "a/b", "..", ""] {
			assert!(
				cas.materialize_file(&sha, "tid", bad).is_err(),
				"expected filename rejection: {bad:?}"
			);
			assert!(
				cas.materialize_file(&sha, bad, "a.txt").is_err(),
				"expected transfer_id rejection: {bad:?}"
			);
		}

		let target = cas.materialize_file(&sha, "tid-1", "a.txt").unwrap();
		let cache_root = cas.cache_dir().canonicalize().unwrap();
		assert!(target.canonicalize().unwrap().starts_with(&cache_root));
	}
}
