// cb_core/src/util/path.rs
//! 路径安全能力（L0）：join / 穿越检查 / 文件名白名单的**唯一入口**（§4.11.2 #6）。
//!
//! 背景（§4.11.1）：路径安全此前在 `cas.rs`（`validate_hash` + `file_name` 白名单 +
//! `canonicalize`）、`api.rs`（备份路径）、`store/` 三处各写一半，没有统一入口。
//! 本模块把它们收敛成一组纯函数：
//! - [`validate_component`]：单个文件名/目录名（网络可控值进文件系统的唯一闸门）；
//! - [`validate_rel_name`]：`rel_name` 这类“相对路径”（按 `/`、`\` 分段逐段校验）；
//! - [`safe_join`] / [`safe_join_rel`]：校验通过后再 join，避免“校验一份、落盘另一份”；
//! - [`ensure_within_root`]：`canonicalize` 后的落点必须位于给定根目录之内。
//!
//! 本模块不做 I/O 策略：只有 [`ensure_within_root`] 会触碰文件系统（`canonicalize`），
//! 其余全是纯字符串/`Path` 判定，可并行、可单测。

use std::path::{Path, PathBuf};

/// Windows 的 DOS 设备名（大小写不敏感；带任意扩展名同样被系统视为设备）。
///
/// 只列审计要求覆盖的集合：`CON`/`PRN`/`AUX`/`NUL` 与 `COM1`-`COM9`、
/// `LPT1`-`LPT9`。`COM0`/`LPT0` 不是这里的目标（审计范围明确为 1-9）。
const WINDOWS_RESERVED_BASE_NAMES: [&str; 22] = [
	"CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
	"COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Windows 文件/目录名规则（F14）。
///
/// 这个函数在**所有平台**都编译，便于单元测试直接覆盖规则；是否由
/// [`validate_component`] 强制执行取决于目标平台（见其 `#[cfg(windows)]` 分支）：
/// Unix 仍允许 `:`、`CON`、结尾点等本身合法的文件名，只额外拒绝控制字符。
///
/// 拒绝：
/// - `:`（NTFS 备用数据流/盘符分隔符，`a:b` 会被解释成 ADS）；
/// - 结尾的 `.` 或空格（Win32 会静默裁剪，导致“校验的名字”和“实际落盘的名字”
///   不一致，多个对端可控名字还能因此碰撞）；
/// - DOS 设备名（大小写不敏感，带任意扩展名，如 `CON`、`con.txt`、`LPT1.foo.bar`）。
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn validate_windows_component_rules(name: &str) -> anyhow::Result<()> {
	if name.contains(':') {
		anyhow::bail!("windows path component must not contain ':' (ADS/drive): {name:?}");
	}
	if name.ends_with('.') || name.ends_with(' ') {
		anyhow::bail!("windows path component must not end with '.' or space: {name:?}");
	}
	// Windows 把“第一个点之前的部分”当作设备名，扩展名不影响判定。
	let base = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
	if WINDOWS_RESERVED_BASE_NAMES.contains(&base.as_str()) {
		anyhow::bail!("windows reserved DOS device name: {name:?}");
	}
	Ok(())
}

/// 校验单个路径分量（文件名或目录名）。
///
/// 拒绝：空串、`.`、`..`、绝对路径、任何路径分隔符、控制字符（所有平台）。
/// 在 Windows 上额外拒绝：`:`（ADS）、DOS 设备名、结尾的 `.`/空格（F14）。
pub fn validate_component(name: &str) -> anyhow::Result<()> {
	if name.is_empty() || name == "." || name == ".." {
		anyhow::bail!("invalid path component: {name:?}");
	}
	let path = Path::new(name);
	if path.is_absolute() || path.components().count() != 1 {
		anyhow::bail!("invalid path component: {name:?}");
	}
	// 白名单校验：解析回来的 file_name 必须与原始字符串完全一致
	if path.file_name().and_then(|n| n.to_str()) != Some(name) {
		anyhow::bail!("invalid path component: {name:?}");
	}
	// F14：控制字符（含 NUL）在任何平台都不允许进入文件系统路径。
	if name.bytes().any(|b| b < 0x20) {
		anyhow::bail!("path component contains control characters: {name:?}");
	}
	#[cfg(windows)]
	validate_windows_component_rules(name)?;
	Ok(())
}

/// 校验 `rel_name` 这类**相对路径**白名单：按 `/` 与 `\` 分段，逐段走
/// [`validate_component`]。
///
/// 为什么两种分隔符都分段：`rel_name` 来自对端元数据（不可信输入），而 Windows
/// 把 `\` 当分隔符、Unix 不当；只按平台自身规则解析会让“对端写的分隔符”绕过校验。
/// 因此这里对两种分隔符**都**按分隔符处理，保证任何平台上“分段结果”都一致。
///
/// 拒绝：空串、绝对路径、盘符、`..`、`.`、空段（`a//b`、结尾分隔符）、控制字符，
/// 以及各平台的额外规则（Windows：`CON`/`a:b`/结尾点或空格）。
pub fn validate_rel_name(rel_name: &str) -> anyhow::Result<()> {
	if rel_name.is_empty() {
		anyhow::bail!("invalid relative path: {rel_name:?}");
	}
	if Path::new(rel_name).is_absolute() {
		anyhow::bail!("relative path must not be absolute: {rel_name:?}");
	}
	for segment in rel_name.split(['/', '\\']) {
		validate_component(segment)?;
	}
	Ok(())
}

/// 安全 join：先校验 `component`（单一文件名/目录名），再挂到 `root` 下。
///
/// 校验与 join 放在同一个函数里，避免“校验了一份、落盘用了另一份”的经典漏洞。
pub fn safe_join(root: &Path, component: &str) -> anyhow::Result<PathBuf> {
	validate_component(component)?;
	Ok(root.join(component))
}

/// 安全 join 相对路径：先走 [`validate_rel_name`]，再逐段 `push`。
pub fn safe_join_rel(root: &Path, rel_name: &str) -> anyhow::Result<PathBuf> {
	validate_rel_name(rel_name)?;
	let mut out = root.to_path_buf();
	for segment in rel_name.split(['/', '\\']) {
		out.push(segment);
	}
	Ok(out)
}

/// 防御性校验：`target` 的**父目录** canonicalize 后必须位于 `root` 之内。
///
/// 用于“路径已经通过文件名白名单、但落盘前仍要防符号链接/大小写归一化”的场景
/// （原 `Cas::ensure_within_cache`）。目标文件本身可以不存在（父目录必须存在）。
pub fn ensure_within_root(root: &Path, target: &Path) -> anyhow::Result<()> {
	let root = root.canonicalize()?;
	let parent = target
		.parent()
		.ok_or_else(|| anyhow::anyhow!("target path has no parent: {}", target.display()))?;
	let parent = parent.canonicalize()?;
	if !parent.starts_with(&root) {
		anyhow::bail!(
			"refusing to write outside allowed root: {}",
			target.display()
		);
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::{
		ensure_within_root, safe_join, safe_join_rel, validate_component, validate_rel_name,
		validate_windows_component_rules,
	};
	use std::path::Path;

	#[test]
	fn accept_plain_component() {
		assert!(validate_component("report.pdf").is_ok());
		assert!(validate_component("a.txt").is_ok());
	}

	#[test]
	fn reject_unsafe_component() {
		for bad in ["../a", "/etc/passwd", "a/b", "..", "", "."] {
			assert!(
				validate_component(bad).is_err(),
				"expected component rejection: {bad:?}"
			);
		}
	}

	/// F14：Windows 保留设备名 / ADS / 结尾点或空格。
	///
	/// 规则函数在所有平台都编译，因此这里直接测试它本身；`validate_component`
	/// 的强制执行只在 Windows 上断言（Unix 对这些名字保持宽松，见函数文档）。
	#[test]
	fn windows_component_rules_reject_reserved_ads_and_trailing_chars() {
		let bad = [
			"CON",
			"con",
			"PrN",
			"AUX",
			"NUL",
			"COM1",
			"com9",
			"LPT1",
			"lpt9",
			"CON.txt",
			"nul.tar.gz",
			"aux.",
			"a:b",
			"report.pdf.",
			"trailing ",
			"report.txt ",
		];
		for name in bad {
			assert!(
				validate_windows_component_rules(name).is_err(),
				"expected windows rule rejection: {name:?}"
			);
			#[cfg(windows)]
			assert!(
				validate_component(name).is_err(),
				"Windows validate_component must reject: {name:?}"
			);
		}

		// 非保留名/普通扩展名/Unicode 必须接受（Windows 上走完整校验）。
		let good = [
			"console",
			"con_",
			"com10",
			"lpt10",
			"a.txt",
			"a.b.c",
			"a-b_c",
			"报告.pdf",
			"café.txt",
		];
		for name in good {
			assert!(
				validate_windows_component_rules(name).is_ok(),
				"unexpected windows rule rejection: {name:?}"
			);
			assert!(
				validate_component(name).is_ok(),
				"normal/Unicode component must be accepted: {name:?}"
			);
		}
	}

	/// F14：控制字符（含 NUL）在所有平台都必须拒绝，不能进入文件系统路径。
	#[test]
	fn control_characters_are_rejected_on_all_platforms() {
		for bad in ["a\u{0}b", "a\u{1}b", "a\u{1f}b", "a\tb"] {
			assert!(
				validate_component(bad).is_err(),
				"control characters must be rejected: {bad:?}"
			);
		}
	}

	#[test]
	fn rel_name_whitelist_accepts_nested_relative_paths() {
		for good in [
			"a.txt",
			"dir/a.txt",
			"dir\\a.txt",
			"a/b/c.bin",
			"报告/文件.pdf",
		] {
			assert!(
				validate_rel_name(good).is_ok(),
				"expected rel_name acceptance: {good:?}"
			);
		}
	}

	#[test]
	fn rel_name_whitelist_rejects_traversal_and_absolute_paths() {
		let bad = [
			"",
			"..",
			"../a",
			"a/../b",
			"/etc/passwd",
			"a//b",
			"a/",
			"\\a",
			"a/./b",
			"a\u{0}b",
		];
		for case in bad {
			assert!(
				validate_rel_name(case).is_err(),
				"expected rel_name rejection: {case:?}"
			);
		}

		// 盘符在 Unix 上只是一个普通文件名分量（`C:` 合法），只在 Windows 上被拒；
		// 这里按平台断言，避免跨平台 CI 误报。
		#[cfg(windows)]
		assert!(
			validate_rel_name("C:\\x").is_err(),
			"Windows 上 rel_name 不得接受盘符"
		);
	}

	#[test]
	fn safe_join_validates_before_joining() {
		let root = Path::new("/cache"); // 只做路径判定，不落盘
		assert_eq!(
			safe_join(root, "a.txt").unwrap(),
			root.join("a.txt"),
			"正常分量必须 join 到 root 之下"
		);
		for bad in ["../x", "/etc/passwd", "a/b", ""] {
			assert!(
				safe_join(root, bad).is_err(),
				"expected join rejection: {bad:?}"
			);
		}
	}

	#[test]
	fn safe_join_rel_builds_nested_paths_below_root() {
		let root = Path::new("/cache");
		assert_eq!(
			safe_join_rel(root, "dir/a.txt").unwrap(),
			root.join("dir").join("a.txt")
		);
		assert_eq!(
			safe_join_rel(root, "dir\\a.txt").unwrap(),
			root.join("dir").join("a.txt"),
			"反斜杠与斜杠必须被视为同一分段"
		);
		assert!(safe_join_rel(root, "../escape.txt").is_err());
	}

	#[test]
	fn ensure_within_root_accepts_children_and_rejects_escapes() {
		let root = tempfile::tempdir().unwrap();
		let child_dir = root.path().join("blobs").join("ab");
		std::fs::create_dir_all(&child_dir).unwrap();

		assert!(ensure_within_root(root.path(), &child_dir.join("deadbeef")).is_ok());

		let outside = tempfile::tempdir().unwrap();
		assert!(
			ensure_within_root(root.path(), &outside.path().join("evil")).is_err(),
			"root 之外的落点必须拒绝"
		);
	}
}
