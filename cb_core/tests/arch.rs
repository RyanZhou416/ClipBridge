// cb_core/tests/arch.rs
//
// §4.11.4 机械门禁：把「分层方向、能力唯一出处、文件预算、三平台 ABI 一致」
// 从“评审时靠自觉”变成 **`cargo test -p cb_core --test arch` 会红** 的断言。
//
// # 为什么是源码扫描而不是 clippy/宏
//
// G1–G7 的能力唯一性由 `clippy.toml` + `-D clippy::disallowed_methods` 承担（编译期，
// 见 `scripts/ci/arch-gates.ps1`）。剩下的 G8（分层/依赖方向）、G9（文件预算）、
// G10（唯一出处：事件类型串 / 手拼 JSON / hex 编码 / 错误码 wire 名）无法用 lint
// 表达 —— 它们的判据是“某个符号出现在哪个文件里”，属于**仓库级**约束，只能在集成
// 测试里扫源码。
//
// # 豁免规则（§4.11.4）
//
// 存量违规**不清零就不许放宽规则**：每条豁免都必须带
// - 审计当时的实测值（行数/条目数/出现次数）—— 只能变好，不能变坏；
// - `expires`（`YYYY-MM-DD`）—— 到期后本测试直接红，逼着要么修掉要么重审；
// - `owner`（负责清理的 owner）。
//
// `g9_file_line_budget` 是**纯硬预算**：没有豁免清单，任何文件超 600 行直接红。
//
// # 本文件为什么可以读时钟
//
// 判定“豁免是否到期”必须知道当天日期，所以要调 `SystemTime::now()`——而它正是
// G5 要禁的调用。这里是**唯一**允许的例外，理由写在下面这个 allow 上；除此之外
// 全仓仍然只有 `util/time.rs` 能取时间。
#![allow(
	clippy::disallowed_methods,
	reason = "门禁本身要判断豁免是否到期，必须读当前日期（§4.11.4 存量违规定期清零）；业务代码仍只能走 util/time.rs"
)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

// ============================================================================
// 预算与豁免清单
// ============================================================================

/// 单文件行数上限（§4.3.4）。
const FILE_LINE_BUDGET: usize = 600;

/// 单目录条目上限（§4.3.4）。
const DIR_ENTRY_BUDGET: usize = 8;

/// 三份头文件必须导出的符号数（§4.8.7：4 生命周期 + 10 命令 + 7 查询 + 9 日志
/// + 4 维护[导出 / **恢复** / 清库×2]）。
const HEADER_SYMBOL_COUNT: usize = 34;

/// 一条存量豁免。
struct Exemption {
	/// 相对仓库根的 POSIX 路径（文件或目录）。
	path: &'static str,
	/// 审计实测值：行数 / 目录条目数 / 字面量出现次数。
	audited: usize,
	/// 到期日（`YYYY-MM-DD`）。到期后本测试失败。
	expires: &'static str,
	/// 负责清理的 owner（门禁发现的问题不归门禁作者修）。
	owner: &'static str,
}

// G9：文件行数**纯硬预算**（§4.3.4）。
//
// 这里**故意没有** `FILE_BUDGET_EXEMPTIONS` 之类的豁免清单：任何
// `cb_core/src/**/*.rs` 超过 `FILE_LINE_BUDGET` 即失败（600 这个常量不得放宽）。

/// G9：超过 `DIR_ENTRY_BUDGET` 个 `.rs` 条目的目录（§4.3.4）。
static DIR_BUDGET_EXEMPTIONS: &[Exemption] = &[
	Exemption {
		path: "cb_core/src/session",
		audited: 12,
		expires: "2027-06-30",
		owner: "session-owner",
	},
	Exemption {
		path: "cb_core/src/api/tests",
		audited: 12,
		expires: "2027-03-31",
		owner: "verifier",
	},
	Exemption {
		path: "cb_core/src/store",
		audited: 9,
		expires: "2027-03-31",
		owner: "store-owner",
	},
	Exemption {
		path: "cb_core/src/planes/net",
		audited: 9,
		expires: "2027-03-31",
		owner: "runtime-owner",
	},
	Exemption {
		path: "cb_core/tests",
		// 14 个 `.rs` 覆盖三块互不重叠的证据：①进程内、无 socket 的「A 复制 → B 出现」
		// 数据通路（`two_peer_sync.rs`）；②传输状态机收口模型（`transfer_state_model.rs`）；
		// ③关闭阶段超时（`shutdown_timeout.rs` 依赖进程级静态钩子
		// `Core::__test_block_shutdown_phase`，与 `shutdown_phases` 同进程会互相干扰，
		// 必须单独一个二进制才能并行稳定）。三者主题不同，合进一个二进制会让失败信息
		// 与并行粒度都变差，因此各自独立成文件。`DIR_ENTRY_BUDGET` 本身不放宽（仍是 8），
		// 这里锁定的是该目录的存量基线。
		audited: 14,
		expires: "2027-03-31",
		owner: "verifier",
	},
	// `src/` 顶层现在有 9 个 `.rs`（`net.rs` / `cas.rs` 两个路径出口，加 7 个模块
	// 文件）——把条目压到 8 以内需要先合并路径出口；属于 owner 的重构项，不是门禁
	// 可以代劳的。
	Exemption {
		path: "cb_core/src",
		audited: 9,
		expires: "2027-03-31",
		owner: "cap-owner",
	},
];

/// §4.3.2 禁止项 3：`use rusqlite` 只允许出现在 `store/` 与 `logs/`。
///
/// 现存豁免只有测试代码：集成/单元测试为了断言落库结果直接开连接读库。生产代码
/// 已经没有第二处 rusqlite（备份的 `VACUUM INTO` 走 `Core::export_backup`）。
static RUSQLITE_EXEMPTIONS: &[Exemption] = &[
	Exemption {
		path: "cb_core/src/api/tests/export_backup.rs",
		audited: 1,
		expires: "2027-03-31",
		owner: "verifier",
	},
	// `testsupport` 是测试专用支撑模块（lib.rs 里 `pub mod testsupport`，只在测试里用）：
	// 它为了给集成测试造/查数据行，直接持有一个 rusqlite 连接。生产代码没有第二处。
	Exemption {
		path: "cb_core/src/testsupport/store.rs",
		audited: 1,
		expires: "2027-03-31",
		owner: "verifier",
	},
];

/// G10：`"type": "..."` 事件类型字面量只允许出现在 `api/events.rs`。
///
/// 现存豁免是仍手拼事件 JSON 的 2 个调用点（`api/commands.rs` 的 `peer_changed` /
/// `ITEM_DELETED`、`api/sink.rs` 的信封合成）、握手测试夹具（`proto/mod.rs`）、
/// 事件名匹配（`planes/event/registry.rs`）与测试事件收集器（`testsupport/events.rs`）；
/// 数量只能减不能增。
static EVENT_TYPE_LITERAL_EXEMPTIONS: &[Exemption] = &[
	Exemption {
		path: "cb_core/src/api/commands.rs",
		audited: 4,
		expires: "2027-03-31",
		owner: "runtime-owner",
	},
	Exemption {
		path: "cb_core/src/api/sink.rs",
		audited: 4,
		expires: "2027-03-31",
		owner: "event-owner",
	},
	// 协议握手测试夹具里的旧版 JSON（`{"type":"HELLO",...}`）——只用于验证
	// 「旧 payload 仍可解码」，不参与事件构造。
	Exemption {
		path: "cb_core/src/proto/mod.rs",
		audited: 2,
		expires: "2027-03-31",
		owner: "ffi-owner",
	},
	Exemption {
		path: "cb_core/src/planes/event/registry.rs",
		audited: 1,
		expires: "2027-03-31",
		owner: "event-owner",
	},
	Exemption {
		path: "cb_core/src/testsupport/events.rs",
		audited: 1,
		expires: "2027-03-31",
		owner: "verifier",
	},
];

// ============================================================================
// 文件系统辅助
// ============================================================================

fn manifest_dir() -> PathBuf {
	PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn repo_root() -> PathBuf {
	manifest_dir()
		.parent()
		.expect("cb_core must live under the workspace root")
		.to_path_buf()
}

fn src_root() -> PathBuf {
	manifest_dir().join("src")
}

fn posix_rel(root: &Path, path: &Path) -> String {
	let rel = path.strip_prefix(root).unwrap_or(path);
	rel.components()
		.map(|c| c.as_os_str().to_string_lossy().into_owned())
		.collect::<Vec<_>>()
		.join("/")
}

fn walk_rust(dir: &Path, out: &mut Vec<PathBuf>) {
	let Ok(entries) = fs::read_dir(dir) else {
		return;
	};
	let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
	paths.sort();
	for path in paths {
		if path.is_dir() {
			walk_rust(&path, out);
		} else if path.extension().is_some_and(|ext| ext == "rs") {
			out.push(path);
		}
	}
}

fn all_rust_files(root: &Path) -> Vec<PathBuf> {
	let mut files = Vec::new();
	walk_rust(root, &mut files);
	files
}

fn read(path: &Path) -> String {
	fs::read_to_string(path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

/// 去掉行注释后的代码（保留行号：注释部分用空格覆盖）。
///
/// 门禁只应命中**代码**：`// 这里曾经用 block_on` 之类的说明不该让门禁红。
/// 行内注释同样裁掉（`foo(); // block_on` 只保留 `foo();`）。
fn strip_comments(source: &str) -> String {
	let mut out = String::with_capacity(source.len());
	for line in source.lines() {
		let code = match line.find("//") {
			Some(idx) => &line[..idx],
			None => line,
		};
		out.push_str(code);
		out.push('\n');
	}
	out
}

/// 去掉字符串字面量**内容**（保留换行与行号结构）。
///
/// I5 门禁只应命中真正的调用：注释里的说明、以及扫描器自身的匹配串
/// `"tokio::spawn("`（就在本文件里）都不该让门禁变红。规则与 §4.11.4 的
/// “源码扫描要剔除注释/字符串”一致；反斜杠转义按“跳过一个字符”处理，
/// 不处理 `r#"..."#` 里的内嵌引号（本仓没有这种写法，遇到再补）。
fn strip_strings(source: &str) -> String {
	let mut out = String::with_capacity(source.len());
	let mut in_string = false;
	let mut escaped = false;
	for ch in source.chars() {
		if in_string {
			if ch == '\n' {
				out.push('\n');
			}
			if escaped {
				escaped = false;
			} else if ch == '\\' {
				escaped = true;
			} else if ch == '"' {
				in_string = false;
				out.push('"');
			}
			continue;
		}
		out.push(ch);
		if ch == '"' {
			in_string = true;
		}
	}
	out
}
fn line_of(source: &str, needle: &str) -> Vec<usize> {
	source
		.lines()
		.enumerate()
		.filter(|(_, line)| line.contains(needle))
		.map(|(idx, _)| idx + 1)
		.collect()
}

fn line_count(path: &Path) -> usize {
	read(path).lines().count()
}

// ============================================================================
// 日期（只为了判断豁免是否到期）
// ============================================================================

/// 公历 `YYYY-MM-DD` → 1970-01-01 起的天数（Howard Hinnant 的 days_from_civil）。
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
	let y = if month <= 2 { year - 1 } else { year };
	let era = (if y >= 0 { y } else { y - 399 }) / 400;
	let yoe = y - era * 400; // [0, 399]
	let m = i64::from(month);
	let d = i64::from(day);
	let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1; // [0, 365]
	let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
	era * 146_097 + doe - 719_468
}

fn parse_day(text: &str) -> Option<i64> {
	let mut parts = text.split('-');
	let year: i64 = parts.next()?.parse().ok()?;
	let month: u32 = parts.next()?.parse().ok()?;
	let day: u32 = parts.next()?.parse().ok()?;
	if parts.next().is_some() || month == 0 || month > 12 || day == 0 || day > 31 {
		return None;
	}
	Some(days_from_civil(year, month, day))
}

fn today() -> i64 {
	let secs = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.expect("system clock must be after the epoch")
		.as_secs();
	i64::try_from(secs).expect("current unix time fits in i64") / 86_400
}

/// 断言一条豁免：必填 `expires`/`owner`、未到期、实测值没有恶化。
fn check_exemption(entry: &Exemption, actual: usize, budget: usize, kind: &str) {
	let expires = parse_day(entry.expires).unwrap_or_else(|| {
		panic!(
			"{kind} 豁免 {} 的 expires 非法（要求 YYYY-MM-DD，实际 {:?}）",
			entry.path, entry.expires
		)
	});
	assert!(
		!entry.owner.is_empty(),
		"{kind} 豁免 {} 缺少 owner（存量债必须有人负责清理）",
		entry.path
	);
	assert!(
		today() <= expires,
		"{kind} 豁免已到期：{}（到期日 {}，owner {}）。要么在本轮修掉（目标 ≤ {budget}），\
		 要么由 owner 重新评估后更新到期日——不允许直接放宽预算。",
		entry.path,
		entry.expires,
		entry.owner
	);
	assert!(
		actual <= entry.audited,
		"{kind} 存量债恶化：{} 现在是 {actual}，审计基线是 {}（只能减不能增）",
		entry.path,
		entry.audited
	);
}

fn find_exemption<'a>(list: &'a [Exemption], path: &str) -> Option<&'a Exemption> {
	list.iter().find(|e| e.path == path)
}

// ============================================================================
// G8：分层与依赖方向（§4.3.2）
// ============================================================================

/// L0 只允许依赖 L0（叶子层：零内部依赖）。
const L0_MODULES: &[&str] = &["util", "model", "proto"];

fn is_under(rel: &str, module: &str) -> bool {
	rel == module || rel.starts_with(&format!("{module}/"))
}

/// 抽出 `use crate::<模块>` 的目标模块名。
fn crate_use_targets(source: &str) -> Vec<(usize, String)> {
	let mut targets = Vec::new();
	for (idx, line) in source.lines().enumerate() {
		let code = match line.find("//") {
			Some(pos) => &line[..pos],
			None => line,
		};
		let Some(start) = code.find("use crate::") else {
			continue;
		};
		let rest = &code[start + "use crate::".len()..];
		let module: String = rest
			.chars()
			.take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
			.collect();
		if !module.is_empty() {
			targets.push((idx + 1, module));
		}
	}
	targets
}

#[test]
fn g8_l0_modules_do_not_depend_on_higher_layers() {
	let root = src_root();
	let mut violations = Vec::new();
	for path in all_rust_files(&root) {
		let rel = posix_rel(&root, &path);
		let Some(l0) = L0_MODULES.iter().find(|m| is_under(&rel, m)) else {
			continue;
		};
		for (line, target) in crate_use_targets(&read(&path)) {
			if !L0_MODULES.contains(&target.as_str()) {
				violations.push(format!(
					"src/{rel}:{line} 属于 L0 的 {l0}，却依赖 L1+ 的 crate::{target}"
				));
			}
		}
	}
	assert!(
		violations.is_empty(),
		"§4.3.2 违反：L0（util/model/proto）必须零内部依赖\n{}",
		violations.join("\n")
	);
}

#[test]
fn g8_forbidden_layer_dependencies() {
	let root = src_root();
	let mut violations = Vec::new();
	for path in all_rust_files(&root) {
		let rel = posix_rel(&root, &path);
		let source = strip_comments(&read(&path));

		// 禁止项 2：transport/、proto/、discovery 不得依赖 policy/session。
		let is_transport_like =
			is_under(&rel, "transport") || is_under(&rel, "proto") || rel == "discovery.rs";
		if is_transport_like {
			for forbidden in ["crate::policy", "crate::session"] {
				for line in line_of(&source, forbidden) {
					violations.push(format!(
						"src/{rel}:{line} 是传输/发现/协议层，却依赖 {forbidden}（§4.3.2 禁止项 2）"
					));
				}
			}
		}

		// 禁止项 4：content/ 不得依赖 session/。
		if is_under(&rel, "content") {
			for line in line_of(&source, "crate::session") {
				violations.push(format!(
					"src/{rel}:{line}：CAS 是能力不是执行体，content 不得依赖 session（§4.3.2 禁止项 4）"
				));
			}
		}
	}
	assert!(
		violations.is_empty(),
		"§4.3.2 分层方向违反\n{}",
		violations.join("\n")
	);
}

/// G8 的 crate 级方向：`platforms/*/core-ffi → crates/cb_core_ffi → cb_core`。
#[test]
fn g8_crate_dependency_direction() {
	let workspace = repo_root();
	let ffi_manifest = read(&workspace.join("crates/cb_core_ffi/Cargo.toml"));
	assert!(
		ffi_manifest.contains("cb_core"),
		"crates/cb_core_ffi 必须依赖 cb_core"
	);
	assert!(
		!ffi_manifest.contains("platforms/"),
		"crates/cb_core_ffi 不得依赖任何平台 core-ffi（依赖方向只能单向下行）"
	);

	for platform in ["windows", "android", "macos"] {
		let manifest = workspace.join(format!("platforms/{platform}/core-ffi/Cargo.toml"));
		let text = read(&manifest);
		assert!(
			text.contains("cb-core-ffi") || text.contains("cb_core_ffi"),
			"platforms/{platform}/core-ffi 必须依赖共享实现 cb-core-ffi（§4.3.2 crate 方向）"
		);
		assert!(
			!text.contains("cb_core = {") && !text.contains("cb-core = {"),
			"platforms/{platform}/core-ffi 不得直接依赖 cb_core（业务逻辑只在 core + 共享 FFI）"
		);
	}
}

// ============================================================================
// §4.3.2 禁止项 3 / 5、§4.4.2：能力唯一性
// ============================================================================

#[test]
fn g3_rusqlite_is_only_used_by_store_and_logs() {
	let root = src_root();
	let mut violations = Vec::new();
	for path in all_rust_files(&root) {
		let rel = posix_rel(&root, &path);
		if is_under(&rel, "store")
			|| is_under(&rel, "logs")
			|| rel == "store.rs"
			|| rel == "logs.rs"
		{
			continue;
		}
		let hits = line_of(&strip_comments(&read(&path)), "use rusqlite");
		if hits.is_empty() {
			continue;
		}
		if let Some(exemption) = find_exemption(RUSQLITE_EXEMPTIONS, &format!("cb_core/src/{rel}"))
		{
			check_exemption(exemption, hits.len(), 0, "rusqlite");
			continue;
		}
		for line in hits {
			violations.push(format!(
				"src/{rel}:{line} 使用了 rusqlite：连接所有权唯一，只允许 store/ 与 logs/（§4.3.2 禁止项 3）"
			));
		}
	}
	assert!(
		violations.is_empty(),
		"§4.3.2 禁止项 3 违反\n{}",
		violations.join("\n")
	);
}

#[test]
fn g5_api_never_blocks_the_caller() {
	let root = src_root();
	let mut violations = Vec::new();
	for path in all_rust_files(&root) {
		let rel = posix_rel(&root, &path);
		if !(is_under(&rel, "api") || rel == "api.rs") {
			continue;
		}
		let source = strip_comments(&read(&path));
		for needle in ["block_on", "blocking_send"] {
			for line in line_of(&source, needle) {
				violations.push(format!(
					"src/{rel}:{line}：api/ 不得出现 {needle}（§4.3.2 禁止项 5 / §4.5.1）"
				));
			}
		}
	}
	assert!(
		violations.is_empty(),
		"§4.5.1 三类入口违反：查询/命令不得在调用线程上阻塞\n{}",
		violations.join("\n")
	);
}

#[test]
fn g4_no_shared_store_mutex() {
	let root = src_root();
	let mut violations = Vec::new();
	for path in all_rust_files(&root) {
		let rel = posix_rel(&root, &path);
		let source = strip_comments(&read(&path));
		// 只看「共享所有权」形态（`Arc<Mutex<Store>>`）：
		// 共享 `Arc<Mutex<Store>>` 就是三方共同持有写连接（§4.4.2 单写者被破坏）；
		// 裸 `Mutex<Store>` 会误伤 SQL 字符串里的说明文字（schema.rs 的 DDL 注释），
		// 那种误报会让门禁失去可信度。
		for needle in ["Arc<Mutex<Store>>", "Arc<Mutex<crate::store::Store>>"] {
			for line in line_of(&source, needle) {
				violations.push(format!(
					"src/{rel}:{line}：core.db 只有一个写者（cb-store 线程），不得共享 Mutex<Store>（§4.4.2）"
				));
			}
		}
	}
	assert!(
		violations.is_empty(),
		"§4.4.2 单写者违反\n{}",
		violations.join("\n")
	);
}

// ============================================================================
// G9：文件规模预算（§4.3.4）—— 纯硬预算，无 file-line 豁免
// ============================================================================

/// G9：`cb_core/src/**/*.rs` 单文件 ≤ `FILE_LINE_BUDGET`，**无豁免**。
#[test]
fn g9_file_line_budget() {
	let root = repo_root();
	let mut violations = Vec::new();

	for path in all_rust_files(&src_root()) {
		let rel = posix_rel(&root, &path);
		let lines = line_count(&path);
		if lines > FILE_LINE_BUDGET {
			violations.push(format!(
				"{rel} 有 {lines} 行（>{FILE_LINE_BUDGET}）：按 §4.3.4 拆分——G9 是纯硬预算，没有登记豁免的通道"
			));
		}
	}

	assert!(
		violations.is_empty(),
		"§4.3.4 文件预算超出\n{}",
		violations.join("\n")
	);
}

#[test]
fn g9_directory_entry_budget() {
	let root = repo_root();
	let mut violations = Vec::new();

	for base in [src_root(), manifest_dir().join("tests")] {
		let mut dirs = Vec::new();
		collect_dirs(&base, &mut dirs);
		for dir in dirs {
			let rel = posix_rel(&root, &dir);
			let entries = fs::read_dir(&dir)
				.map(|entries| {
					entries
						.filter_map(|e| e.ok())
						.filter(|e| e.path().extension().is_some_and(|ext| ext == "rs"))
						.count()
				})
				.unwrap_or(0);
			if let Some(exemption) = find_exemption(DIR_BUDGET_EXEMPTIONS, &rel) {
				check_exemption(exemption, entries, DIR_ENTRY_BUDGET, "目录条目数");
			} else if entries > DIR_ENTRY_BUDGET {
				violations.push(format!(
					"{rel} 有 {entries} 个 .rs（>{DIR_ENTRY_BUDGET}）：按 §4.3.4 建子目录，或登记带到期日的豁免"
				));
			}
		}
	}

	assert!(
		violations.is_empty(),
		"§4.3.4 目录条目预算超出（无豁免）\n{}",
		violations.join("\n")
	);
}

fn collect_dirs(dir: &Path, out: &mut Vec<PathBuf>) {
	if dir.is_dir() {
		out.push(dir.to_path_buf());
	}
	let Ok(entries) = fs::read_dir(dir) else {
		return;
	};
	for entry in entries.filter_map(|e| e.ok()) {
		let path = entry.path();
		if path.is_dir() {
			out.push(path.clone());
			collect_dirs(&path, out);
		}
	}
}

// ============================================================================
// G10：字面量残留（事件类型串只有一个出处）
// ============================================================================

#[test]
fn g10_event_type_literals_only_in_api_events() {
	let root = src_root();
	let mut violations = Vec::new();

	for path in all_rust_files(&root) {
		let rel = posix_rel(&root, &path);
		if rel == "api/events.rs" {
			continue; // 唯一合法出处
		}
		let source = read(&path);
		let count = source
			.lines()
			.filter(|line| {
				let trimmed = line.trim_start();
				if trimmed.starts_with("//") || trimmed.starts_with("///") {
					return false;
				}
				// 只认 JSON 对象键：`"type"` 之后（跳过空白）必须是冒号。
				// `payload["type"]` 这类索引访问不算字面量残留。
				let Some(pos) = line.find("\"type\"") else {
					return false;
				};
				let rest = &line[pos + "\"type\"".len()..];
				rest.trim_start().starts_with(':')
			})
			.count();
		if count == 0 {
			continue;
		}
		let key = format!("cb_core/src/{rel}");
		if let Some(exemption) = find_exemption(EVENT_TYPE_LITERAL_EXEMPTIONS, &key) {
			check_exemption(exemption, count, 0, "事件类型字面量");
			continue;
		}
		violations.push(format!(
			"src/{rel} 有 {count} 处手写 \"type\" 字面量：事件类型只能由 api/events.rs 的 CoreEvent 构造（§4.5.6 / §4.11.2 #13）"
		));
	}

	assert!(violations.is_empty(), "G10 违反\n{}", violations.join("\n"));
}

// ============================================================================
// M1 / L3 / I5 / I9：阻塞入口 / 测试钩子面 / 任务归属 / 常量唯一出处
// ============================================================================

/// M1（§4.4.2）：`block_on` **只**允许出现在驱动入口。
///
/// 驱动入口在自己的专用线程上驱动整个 async 主循环，不是在 async worker 里
/// 阻塞——§4.4.1 I2 禁的是后者。这跟 `g5_api_never_blocks_the_caller` 互补：
/// 那条只看 `api/`，这条看全 `src/`，白名单只有这两处。
const BLOCK_ON_DRIVER_WHITELIST: &[&str] = &[
	// `cb-net-manager` 线程把 NetManager 的 async 主循环驱动起来。
	"cb_core/src/planes/net/host.rs",
	// `block_on_worker` / `block_on_runtime`：专用线程内驱动异步主循环的既有模式。
	"cb_core/src/runtime/mod.rs",
];

#[test]
fn m1_block_on_only_at_driver_entries() {
	let root = repo_root();
	let mut violations = Vec::new();
	for path in all_rust_files(&src_root()) {
		let rel = posix_rel(&root, &path);
		let code = strip_comments(&read(&path));
		for (idx, line) in code.lines().enumerate() {
			if !line.contains("block_on") {
				continue;
			}
			if BLOCK_ON_DRIVER_WHITELIST.contains(&rel.as_str()) {
				continue;
			}
			violations.push(format!(
				"{rel}:{} 出现 `block_on`；只允许驱动入口使用（{}），async worker 内阻塞会饿死 runtime（§4.4.1 I2 / §4.4.2）",
				idx + 1,
				BLOCK_ON_DRIVER_WHITELIST.join(" / ")
			));
		}
	}
	assert!(violations.is_empty(), "M1 违反\n{}", violations.join("\n"));
}

/// L3（§4.11.4）：测试钩子（`#[doc(hidden)]` 的 `probe_*` / 关闭阶段阻塞开关）留在
/// 公开面上，计数只能减不能增；新增钩子必须写清用途与删除条件。
///
/// `Core::__test_transfer_finish` 的用途：无网络环境（`disable_network=true`）下无法
/// 构造“传输进行中”（`cancel_transfer` 是 no-op、`session::transfer` 私有），该钩子让
/// `tests/transfer_cancel.rs` 的回归（6 条结束路径只生效一次 + 未完成内容不得 present）
/// 可以跑。钩子面不扩大状态机可见性：`session::transfer` 仍是私有 mod，只 re-export 了
/// `TransferRegistry` / `TransferOutcome` / `SessionTransferEffects` 给 crate 内。
///
/// 收敛方向：钩子挪到 `#[cfg(test)]` 或 `feature = "test-hooks"` 后，本豁免随之删除。
static TEST_HOOK_EXEMPTIONS: &[Exemption] = &[Exemption {
	path: "cb_core/src",
	// 7 = `probe_store_write` / `probe_store_try_write`(D5-G1 快速失败) /
	// `probe_cas` / `probe_event_sink` / `__test_transfer_finish`(D5-G3) /
	// `__test_block_shutdown_phase` / `is_shutdown`。
	// 增值都有明确用途：前者验证 STORE_BUSY 不阻塞，后者验证传输收口与关闭阶段超时。
	audited: 7,
	expires: "2027-03-31",
	owner: "runtime-owner（t45：改 cfg(test)/feature gate 后删除）",
}];

#[test]
fn l3_test_hook_surface_only_shrinks() {
	let root = src_root();
	let mut count = 0;
	for path in all_rust_files(&root) {
		let code = strip_comments(&read(&path));
		count += code
			.lines()
			.filter(|line| line.contains("#[doc(hidden)]"))
			.count();
	}
	check_exemption(&TEST_HOOK_EXEMPTIONS[0], count, 0, "测试钩子");
}

/// §4.4.1 I5：**生产代码里不允许裸 `tokio::spawn`**。
///
/// 判据是硬断言 0：所有任务必须登记到 `CoreTasks`（owner 退出即取消）。这里没有
/// 豁免通道——登记到 `CoreTasks` 只是一行改动，比维护一份带到期日的清单更便宜。
///
/// 判据只看 `cb_core/src`：I5 说的是“登记表管理**执行体**内的任务”，而
/// `cb_core/tests/` 的探针是自带 runtime 的独立 harness（不是任何执行体），
/// 它们单独由 [`i5b_probe_harness_spawn_is_pinned`] 锁定不得增长。
///
/// 扫描实现保留“剔除注释 + 剔除字符串”：注释里的说明、以及本文件里的匹配串
/// `"tokio::spawn("` 都不该让门禁变红（退化成字面 grep 会自己把自己判红）。
#[test]
fn i5_no_raw_tokio_spawn_in_src() {
	let root = src_root();
	let mut violations = Vec::new();
	for path in all_rust_files(&root) {
		let rel = posix_rel(&root, &path);
		let code = strip_strings(&strip_comments(&read(&path)));
		for (idx, line) in code.lines().enumerate() {
			if !line.contains("tokio::spawn(") {
				continue;
			}
			violations.push(format!(
				"src/{rel}:{} 出现裸 `tokio::spawn(..)`：§4.4.1 I5 要求所有任务登记到 `CoreTasks`（owner 退出即取消）。用 `tasks.spawn(..)` / `tasks.spawn_named(..)`",
				idx + 1
			));
		}
	}
	assert!(
		violations.is_empty(),
		"§4.4.1 I5 违反：生产代码里 `tokio::spawn(` 必须为 0\n{}",
		violations.join("\n")
	);
}

/// 探针 harness（`cb_core/tests/`）里的 `tokio::spawn` 白名单：**只许减不许增**。
///
/// 这两个文件是 QUIC 调参 / 弱网注入的标定工具，自己在 `#[tokio::test]` 里建
/// runtime 并开任务；`CoreTasks` 是 `pub(crate)`，集成测试够不到——所以它们
/// 不属于 I5 的登记范围，但也**不允许**变成“再往测试里塞任务的暗道”：每条都带
/// 到期日与 owner，数量只会往下走。
static PROBE_HARNESS_SPAWN_EXEMPTIONS: &[Exemption] = &[
	Exemption {
		path: "cb_core/tests/quinn_tuning_probe.rs",
		audited: 3,
		expires: "2027-03-31",
		owner: "runtime-owner（QUIC 调参 harness）",
	},
	Exemption {
		path: "cb_core/tests/wan_delay_probe.rs",
		audited: 2,
		expires: "2027-03-31",
		owner: "runtime-owner（弱网注入 harness）",
	},
];

#[test]
fn i5b_probe_harness_spawn_is_pinned() {
	let root = repo_root();
	let mut violations = Vec::new();
	for path in all_rust_files(&manifest_dir().join("tests")) {
		let rel = posix_rel(&root, &path);
		let code = strip_strings(&strip_comments(&read(&path)));
		let count = code
			.lines()
			.filter(|line| line.contains("tokio::spawn("))
			.count();
		if let Some(exemption) = find_exemption(PROBE_HARNESS_SPAWN_EXEMPTIONS, &rel) {
			check_exemption(exemption, count, 0, "探针 harness spawn");
			continue;
		}
		if count > 0 {
			violations.push(format!(
				"{rel} 有 {count} 处 `tokio::spawn(`：测试 harness 的 spawn 也必须登记白名单（只能减不能增）"
			));
		}
	}
	assert!(
		violations.is_empty(),
		"测试 harness spawn 未登记\n{}",
		violations.join("\n")
	);
}

/// I5：会话退出路径必须**先 close 再有界 wait** per-session tracker。
///
/// per-session `CoreTasks` 是 `pub(crate)`，集成测试观测不到它的 `len()`——
/// 能机械检查的就是这段退出路径本身：少任何一环（不 close → 迟到任务继续跑；
/// 裸 wait → 永不返回；换掉 drain 预算 → 无界）都在这里变红。
#[test]
fn i5c_session_exit_closes_and_drains_its_tracker() {
	let actor = strip_strings(&strip_comments(&read(&src_root().join("session/actor.rs"))));
	for (marker, why) in [
		("CoreTasks::new()", "每个会话必须自建 per-session tracker"),
		(".close()", "退出路径必须先 close（迟到 spawn 立即 abort）"),
		("tokio::time::timeout(", "等待必须是有界的"),
		(".wait()", "close 后必须等待已登记任务结束"),
		(
			"SHUTDOWN_DRAIN_NET_DEADLINE",
			"有界预算必须取自 runtime/budget.rs，不得写字面量",
		),
	] {
		assert!(
			actor.contains(marker),
			"session/actor.rs 缺少退出清理标记 `{marker}`：{why}（§4.4.1 I5）"
		);
	}
}

/// I9（§4.4.1）/ §4.11.2 #7：上限常量的唯一出处。
///
/// 字面量式的 `const *_MAX / *_TIMEOUT / *_CAPACITY` 只允许出现在这三个文件：
/// 线上值 → `proto/limits.rs`；本地并发/超时 → `runtime/budget.rs`；
/// QUIC 调参 → `transport/tuning.rs`（§3.6）。
const LIMITS_SOURCE_FILES: &[&str] = &[
	"cb_core/src/proto/limits.rs",
	"cb_core/src/runtime/budget.rs",
	"cb_core/src/transport/tuning.rs",
];

/// 存量豁免：这些模块自带上限常量，收敛到上面三个文件前只能减不能增。
static CONST_LITERAL_EXEMPTIONS: &[Exemption] = &[
	Exemption {
		path: "cb_core/src/session.rs",
		audited: 2,
		expires: "2027-03-31",
		owner: "session-owner",
	},
	Exemption {
		path: "cb_core/src/planes/net/limits.rs",
		audited: 2,
		expires: "2027-03-31",
		owner: "runtime-owner",
	},
	Exemption {
		path: "cb_core/src/planes/log/host.rs",
		audited: 2,
		expires: "2027-03-31",
		owner: "event-owner",
	},
	Exemption {
		path: "cb_core/src/api/sink.rs",
		audited: 1,
		expires: "2027-03-31",
		owner: "event-owner",
	},
	Exemption {
		path: "cb_core/src/content/fsync.rs",
		audited: 1,
		expires: "2027-03-31",
		owner: "store-owner",
	},
	Exemption {
		path: "cb_core/src/planes/store/mod.rs",
		audited: 1,
		expires: "2027-03-31",
		owner: "store-owner",
	},
];

/// 字面量式上限常量：`[pub[(crate)]] const NAME: TY = <数字>...`，且名字以
/// `_MAX` / `_TIMEOUT` / `_CAPACITY` 结尾。
fn is_capacity_const_literal(line: &str) -> bool {
	let Some(const_pos) = line.find("const ") else {
		return false;
	};
	let rest = &line[const_pos + "const ".len()..];
	let name: String = rest
		.chars()
		.take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
		.collect();
	let named = name.ends_with("_MAX") || name.ends_with("_TIMEOUT") || name.ends_with("_CAPACITY");
	if !named {
		return false;
	}
	let Some(eq) = line.find('=') else {
		return false;
	};
	let value = line[eq + 1..].trim_start();
	value.chars().next().is_some_and(|c| c.is_ascii_digit())
}

#[test]
fn g9b_capacity_constants_have_single_source() {
	let root = repo_root();
	let mut violations = Vec::new();
	for path in all_rust_files(&src_root()) {
		let rel = posix_rel(&root, &path);
		if LIMITS_SOURCE_FILES.contains(&rel.as_str()) {
			continue;
		}
		let code = strip_comments(&read(&path));
		let count = code
			.lines()
			.filter(|line| is_capacity_const_literal(line))
			.count();
		if let Some(exemption) = find_exemption(CONST_LITERAL_EXEMPTIONS, &rel) {
			check_exemption(exemption, count, 0, "上限常量字面量");
			continue;
		}
		if count > 0 {
			violations.push(format!(
				"{rel} 有 {count} 个字面量式上限常量：搬到 proto/limits.rs（线上值）或 runtime/budget.rs（本地并发/超时），或登记带到期日的豁免（§4.4.1 I9）"
			));
		}
	}
	assert!(
		violations.is_empty(),
		"§4.11.2 #7 常量唯一出处违反\n{}",
		violations.join("\n")
	);
}

/// G10（加严）：生产代码**不得**再走 `Inner::emit_json` 这类手拼 JSON 出口。
///
/// 类型化 `CoreEvent`（`api/events.rs`）是唯一事件源；这条断言防止有人新开
/// 「拼 JSON 再 emit」的第二条出口。
#[test]
fn g10b_no_handwritten_event_json_entry() {
	let root = src_root();
	let mut violations = Vec::new();
	for path in all_rust_files(&root) {
		let rel = posix_rel(&root, &path);
		let code = strip_comments(&read(&path));
		for (idx, line) in code.lines().enumerate() {
			if line.contains("emit_json") {
				violations.push(format!(
					"{rel}:{} 出现 `emit_json`：事件必须由 api/events.rs 的 CoreEvent 构造（§4.5.6 / G10）",
					idx + 1
				));
			}
		}
	}
	assert!(
		violations.is_empty(),
		"G10 加严违反\n{}",
		violations.join("\n")
	);
}

/// G10c：`hex::encode` / `hex::decode` 只允许出现在 `util/hash.rs`（§4.11.2 #1/#2）。
///
/// 唯一 hex 编码入口是 `util::hash::hex_lower`：其它模块需要 hex 时就调它，不要各自
/// 再引 `hex`。判据只看代码（`strip_comments`：注释里提到函数名不算违规）。
#[test]
fn g10c_hex_only_in_util_hash() {
	const ALLOWED: &str = "cb_core/src/util/hash.rs";
	let root = repo_root();
	let mut violations = Vec::new();
	for path in all_rust_files(&src_root()) {
		let rel = posix_rel(&root, &path);
		if rel == ALLOWED {
			continue;
		}
		let code = strip_comments(&read(&path));
		for needle in ["hex::encode(", "hex::decode("] {
			for line in line_of(&code, needle) {
				violations.push(format!(
					"{rel}:{line} 出现 `{needle}`：hex 编码只有 util/hash.rs 一个出处，请调 `util::hash::hex_lower`（§4.11.2 #1/#2 / G10c）"
				));
			}
		}
	}
	assert!(
		violations.is_empty(),
		"G10c 违反\n{}",
		violations.join("\n")
	);
}

/// 生产代码里允许出现的 `ErrorCode` wire 名字面量（按文件登记，只能减不能增）。
///
/// 这些是**协议字符串 → 错误码**的映射（对端发来的 `ContentCancel.code` 等），
/// 不是事件/FFI 侧自己写错误码；协议字符串本来就不属于 `ErrorCode` 的枚举来源。
static ERROR_CODE_LITERAL_EXEMPTIONS: &[Exemption] = &[Exemption {
	path: "cb_core/src/session/transfer/recv/lifecycle.rs",
	audited: 2,
	expires: "2027-03-31",
	owner: "session-owner（协议字符串映射：CONN_TIMEOUT / TRANSFER_CANCELLED）",
}];

/// 从 `ErrorCode::as_str` 的 match arm 里取 wire 名（那是唯一出处）。
///
/// 只解析生产部分：`model/error.rs` 末尾的 `#[cfg(test)] mod tests` 里有同一批字符串
/// 的期望表，不能算进来。
fn error_code_wire_names() -> Vec<String> {
	let source = read(&src_root().join("model/error.rs"));
	let code = strip_comments(without_inline_test_module(&source));
	let mut names = Vec::new();
	for line in code.lines() {
		if let Some(start) = line.find("=> \"") {
			let rest = &line[start + "=> \"".len()..];
			let name: String = rest
				.chars()
				.take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
				.collect();
			if !name.is_empty() {
				names.push(name);
			}
		}
	}
	names
}

/// G10d：`ErrorCode` 的 wire 名只允许出现在 `model/error.rs`（§4.7.1 / §4.11.2 #13）。
///
/// 直接写 `"CONTENT_TOO_LARGE"` 就是绕过枚举的第二出处：改名/新增码时不会有编译器
/// 提醒。判据同 G11——测试代码不算生产代码（整文件跳过 + 截断内联 `#[cfg(test)] mod`）。
#[test]
fn g10d_error_code_wire_literals_only_in_model_error() {
	const SOURCE: &str = "cb_core/src/model/error.rs";
	let root = repo_root();
	let wires = error_code_wire_names();
	assert!(
		wires.len() >= 20,
		"必须能从 `ErrorCode::as_str` 解析出 wire 名（实际 {} 个）：解析规则随实现变化了？",
		wires.len()
	);
	let mut violations = Vec::new();
	let mut hit = vec![false; ERROR_CODE_LITERAL_EXEMPTIONS.len()];
	for path in all_rust_files(&src_root()) {
		let rel = posix_rel(&root, &path);
		if rel == SOURCE {
			continue;
		}
		// 测试代码不是"错误码第二出处"的判据：整文件跳过，内联测试模块截断。
		if rel.contains("/tests/") || rel.ends_with("tests.rs") {
			continue;
		}
		let source = read(&path);
		let code = strip_comments(without_inline_test_module(&source));
		let mut hits: Vec<usize> = Vec::new();
		for wire in &wires {
			hits.extend(line_of(&code, &format!("\"{wire}\"")));
		}
		hits.sort_unstable();
		hits.dedup();
		if hits.is_empty() {
			continue;
		}
		if let Some(index) = ERROR_CODE_LITERAL_EXEMPTIONS
			.iter()
			.position(|exemption| exemption.path == rel)
		{
			check_exemption(
				&ERROR_CODE_LITERAL_EXEMPTIONS[index],
				hits.len(),
				0,
				"错误码 wire 字面量",
			);
			hit[index] = true;
			continue;
		}
		for line in hits {
			violations.push(format!(
				"{rel}:{line} 出现 `ErrorCode` 的 wire 名字面量：错误码只能由 `model/error.rs` 的 `ErrorCode` 构造，改名/新增码才不会被静默绕过（§4.7.1 / G10d）"
			));
		}
	}
	for (index, exemption) in ERROR_CODE_LITERAL_EXEMPTIONS.iter().enumerate() {
		assert!(
			hit[index],
			"登记未命中：`{}` 已没有 wire 名字面量——请删掉这条豁免（owner: {}）",
			exemption.path, exemption.owner
		);
	}
	assert!(
		violations.is_empty(),
		"G10d 违反\n{}",
		violations.join("\n")
	);
}

// ============================================================================
// G11（启发式）：`async fn` 体内不得直接调用同步阻塞的 store 命令面
// ============================================================================

/// `async fn` 体内**不允许直接出现**的同步命令面调用（文本 needle）。
///
/// **为什么是文本启发式而不是类型证明**：真做类型级约束（`BlockingCtx` 令牌）要给
/// 54 个调用点全部加签名，判定为过度设计（t2 决策记录）。这里用一条便宜的扫描
/// 兜住最常见的误用：`async fn` 里直接写 `store.run_write(..)`。它不会 panic，
/// 只会阻塞一个 tokio worker——表现为“偶发卡顿”，线上极难定位。
///
/// **已知局限（必须一起读）**：
/// - 只看 `async fn` 的**直接函数体**；经同步辅助函数转手调用的看不到；
/// - 不区分“在 `spawn_blocking` 闭包里”（那种用法是**合法**的，但会被命中，
///   只能逐条登记 [`ASYNC_BLOCKING_EXEMPTIONS`]）；
/// - `fn .. -> impl Future`（手写 future）不算 `async fn`，不在范围内；
/// - 注释按行裁剪（`strip_comments`）：同一行里字符串出现 `//` 时，该行后续代码也
///   看不见（本仓没有这种写法，遇到再补）；
/// - `#[cfg(test)]` 内联测试模块按约定在文件末尾，扫描在此截断；`*/tests/*.rs`
///   与 `*tests.rs` 整文件跳过（测试不是生产 async 路径的判据）。
const ASYNC_BLOCKING_STORE_NEEDLES: &[&str] = &[
	// 同步可靠写（阻塞发送 + 阻塞等回复）。
	"run_write(",
	// 同步变体：发送不阻塞，但等回复仍会阻塞 worker。
	"run_write_retryable(",
	"run_write_droppable(",
	// 具名命令的快速失败版（`try_call_blocking(` 也含这个子串）。
	"call_blocking(",
	// 无界阻塞投递。
	"blocking_send(",
];

/// 一条“async fn 体内含同步阻塞命令面调用”的登记。
///
/// 只允许登记**确实在 `spawn_blocking`（或等价阻塞池）里**调用的场景；每条都要写
/// 清 reason 与 owner。登记未命中也算失败（防止函数改名/修掉之后豁免烂在清单里）。
struct AsyncBlockingExemption {
	/// 相对 `cb_core/src` 的 POSIX 路径。
	path: &'static str,
	/// `async fn` 的名字（不含参数）。
	function: &'static str,
	reason: &'static str,
	owner: &'static str,
}

static ASYNC_BLOCKING_EXEMPTIONS: &[AsyncBlockingExemption] = &[
	AsyncBlockingExemption {
		path: "session/control.rs",
		function: "handle_control_msg",
		reason: "三段闭包内混合「策略判定 + 入站落库 + 删除决策」，整体在 \
                 tokio::task::spawn_blocking 内执行（合法用法）；改成 async 版需要先把\
                 「决策 / 写入」边界拆开（session 层重构，非 t2 范围）",
		owner: "session-owner",
	},
	AsyncBlockingExemption {
		path: "session/transfer/recv/begin.rs",
		function: "handle_content_begin",
		reason: "闭包内先做 Path::exists / 磁盘空间检查，再写库，整体在 \
                 tokio::task::spawn_blocking 内；迁移需拆开 FS 检查与写库（非 t2 范围）",
		owner: "session-owner",
	},
	AsyncBlockingExemption {
		path: "session/transfer/send/actor.rs",
		function: "handle_content_get",
		reason: "闭包内先 Path::exists 再写库，整体在 tokio::task::spawn_blocking 内；\
                 迁移同上（非 t2 范围）",
		owner: "session-owner",
	},
];

/// 截断文件末尾的 `#[cfg(test)] mod tests { .. }`（加 `mod`/`pub mod`/`pub(crate) mod`
/// 三种写法；紧邻的空行与注释不算终止）。
///
/// 之所以要截断：内联测试模块里的 `async fn` 夹具天生可以驱动阻塞 API，扫描它们没有
/// 判据价值，只会逼着登记一堆测试豁免。
fn without_inline_test_module(source: &str) -> &str {
	let mut cursor = 0usize;
	let mut pending_cfg_test = false;
	for line in source.split_inclusive('\n') {
		// `trim`（两端）而不是 `trim_start`：这里要按"整行内容"比较，行尾的换行符不能
		// 参与判断，否则 `#[cfg(test)]` 永远匹配不上、空行也永远不算空。
		let trimmed = line.trim();
		if pending_cfg_test
			&& (trimmed.starts_with("mod ")
				|| trimmed.starts_with("pub mod ")
				|| trimmed.starts_with("pub(crate) mod "))
		{
			return &source[..cursor];
		}
		if pending_cfg_test
			&& !trimmed.is_empty()
			&& !trimmed.starts_with("//")
			&& !trimmed.starts_with("#[")
		{
			pending_cfg_test = false;
		}
		if trimmed == "#[cfg(test)]" {
			pending_cfg_test = true;
		}
		cursor += line.len();
	}
	source
}

/// 找出所有 `async fn` 的「名字 + 声明行号 + 函数体全文」（用于文本启发式扫描）。
///
/// 函数体用花括号配平界定：从 `async fn` 所在行开始数 `{`/`}`，回到 0 即结束。
/// 没有函数体的 trait 声明（`async fn f(&self);`）在遇到 `;` 时跳过。
fn async_fn_bodies(code: &str) -> Vec<(String, usize, String)> {
	let lines: Vec<&str> = code.lines().collect();
	let mut out = Vec::new();
	let mut index = 0usize;
	while index < lines.len() {
		let Some(position) = lines[index].find("async fn ") else {
			index += 1;
			continue;
		};
		let rest = &lines[index][position + "async fn ".len()..];
		let name: String = rest
			.chars()
			.take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
			.collect();
		if name.is_empty() {
			index += 1;
			continue;
		}
		let mut depth = 0i32;
		let mut started = false;
		let mut body = String::new();
		let mut cursor = index;
		while cursor < lines.len() {
			let current = lines[cursor];
			body.push_str(current);
			body.push('\n');
			for ch in current.chars() {
				match ch {
					'{' => {
						depth += 1;
						started = true;
					}
					'}' => depth -= 1,
					_ => {}
				}
			}
			if started && depth <= 0 {
				break;
			}
			if !started && current.trim_end().ends_with(';') {
				body.clear(); // trait 声明：没有函数体
				break;
			}
			cursor += 1;
		}
		if !body.is_empty() {
			out.push((name, index + 1, body));
		}
		index = cursor + 1;
	}
	out
}

/// G11（t2）：`cb_core/src` 的生产代码里，`async fn` 体内不得直接调用同步阻塞的
/// store 命令面——async 上下文必须用 `StoreHandle::run_write_async`。
///
/// 合法例外（`spawn_blocking` 内）逐条登记在 [`ASYNC_BLOCKING_EXEMPTIONS`]，
/// 带 reason + owner；登记未命中也失败（豁免不能烂在清单里）。
#[test]
fn g11_async_fn_must_not_call_blocking_store_api() {
	let root = src_root();
	let mut violations = Vec::new();
	let mut exempted: Vec<(String, String)> = Vec::new();
	for path in all_rust_files(&root) {
		let rel = posix_rel(&root, &path);
		// 测试代码不是生产 async 路径的判据：整文件跳过。
		if rel.contains("/tests/") || rel.ends_with("tests.rs") {
			continue;
		}
		let source = read(&path);
		let code = strip_strings(&strip_comments(without_inline_test_module(&source)));
		for (function, line, body) in async_fn_bodies(&code) {
			let Some(needle) = ASYNC_BLOCKING_STORE_NEEDLES
				.iter()
				.find(|needle| body.contains(**needle))
			else {
				continue;
			};
			if ASYNC_BLOCKING_EXEMPTIONS
				.iter()
				.any(|exemption| exemption.path == rel && exemption.function == function)
			{
				exempted.push((rel.clone(), function.clone()));
				continue;
			}
			violations.push(format!(
				"src/{rel}:{line} 的 async fn `{function}` 体内出现 `{needle}`：async 上下文必须用 \
                 `StoreHandle::run_write_async`（或把阻塞调用移进 spawn_blocking 并登记豁免）。\
                 注意：这是文本启发式，不是类型证明"
			));
		}
	}
	for exemption in ASYNC_BLOCKING_EXEMPTIONS {
		if !exempted
			.iter()
			.any(|(path, function)| path == exemption.path && function == exemption.function)
		{
			violations.push(format!(
				"登记未命中：`{}::{}` 的 async fn 体内已没有阻塞命令面调用（或函数名写错）——\
                 请删掉这条豁免（owner: {}；原登记原因: {}）",
				exemption.path, exemption.function, exemption.owner, exemption.reason
			));
		}
	}
	assert!(
		violations.is_empty(),
		"G11 违反（async fn 内直接调用同步阻塞的 store 命令面）\n{}",
		violations.join("\n")
	);
}

// ============================================================================
// G6：三平台 ABI 面一致（§4.8.7）
// ============================================================================

fn header_paths() -> Vec<PathBuf> {
	let workspace = repo_root();
	["windows", "android", "macos"]
		.iter()
		.map(|platform| workspace.join(format!("platforms/{platform}/include/clipbridge_core.h")))
		.collect()
}

/// 头文件里声明的函数名（跳过注释行，避免注释里的函数名被误判）。
fn declared_symbols(header: &str) -> BTreeSet<String> {
	let mut symbols = BTreeSet::new();
	for line in header.lines() {
		let trimmed = line.trim_start();
		if trimmed.starts_with("//") || trimmed.starts_with('*') || trimmed.starts_with("/*") {
			continue;
		}
		let Some(cb_pos) = line.find("cb_") else {
			continue;
		};
		let rest = &line[cb_pos..];
		let name: String = rest
			.chars()
			.take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
			.collect();
		let after = &rest[name.len()..];
		if after.trim_start().starts_with('(') {
			// `cb_handle`（typedef）后面是 `;`，不会被当成函数。
			symbols.insert(name);
		}
	}
	symbols
}

/// `crates/cb_core_ffi/src/exports.rs` 里的 `#[no_mangle] pub extern "C" fn cb_*` 集合。
fn exported_symbols() -> BTreeSet<String> {
	let exports = read(&repo_root().join("crates/cb_core_ffi/src/exports.rs"));
	let mut symbols = BTreeSet::new();
	for line in exports.lines() {
		let Some(pos) = line.find("pub extern \"C\" fn cb_") else {
			continue;
		};
		let rest = &line[pos + "pub extern \"C\" fn ".len()..];
		let name: String = rest
			.chars()
			.take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
			.collect();
		// 只认 `cb_` 之后还有标识符字符的名字：文档注释里出现的
		// `` `pub extern "C" fn cb_*` `` 会被上面的查找命中，但 `*` 不是
		// 标识符字符，`take_while` 会停在 `cb_`，必须挡掉这个伪符号。
		if name.len() > "cb_".len() {
			symbols.insert(name);
		}
	}
	symbols
}

#[test]
fn g6_platform_headers_are_byte_identical() {
	let paths = header_paths();
	let first = read(&paths[0]);
	for other in &paths[1..] {
		assert_eq!(
			first,
			read(other),
			"三份头文件必须逐字相同（§4.8.7）：{} 与 {} 不一致",
			paths[0].display(),
			other.display()
		);
	}
}

#[test]
fn g6_header_symbols_match_exports() {
	let exports = exported_symbols();
	let headers = header_paths();
	for path in &headers {
		let declared = declared_symbols(&read(path));
		assert_eq!(
			declared,
			exports,
			"头文件 {} 的声明集与 crates/cb_core_ffi/src/exports.rs 的导出集不一致（§4.8.7：头文件是导出表的投影）",
			path.display()
		);
		assert_eq!(
			declared.len(),
			HEADER_SYMBOL_COUNT,
			"头文件 {} 必须声明 §4.8.7 的 {HEADER_SYMBOL_COUNT} 个符号，实际 {}",
			path.display(),
			declared.len()
		);
	}
}

#[test]
fn g6_platform_crates_do_not_redefine_exports() {
	let workspace = repo_root();
	let mut violations = Vec::new();
	for platform in ["windows", "android", "macos"] {
		let src = workspace.join(format!("platforms/{platform}/core-ffi/src"));
		for path in all_rust_files(&src) {
			let hits = line_of(&read(&path), "no_mangle");
			if !hits.is_empty() {
				violations.push(format!(
					"{}:{} 出现 #[no_mangle]：导出实现只能有一份（crates/cb_core_ffi）",
					path.display(),
					hits[0]
				));
			}
		}
	}
	assert!(
		violations.is_empty(),
		"§4.3.2 禁止项 6 违反（平台 crate 不得重复定义导出）\n{}",
		violations.join("\n")
	);
}

// ============================================================================
// H5：`Inner` 能力白名单（god object 收敛的机械证据）
// ============================================================================
//
// 为什么需要这一节：`arch.rs` 其余断言都停在**crate 级**分层（L0–L3）、能力唯一
// 出处与文件预算上；而 `api/core/inner.rs::Inner` 这个 god object 在 crate 内部——
// 文件拆小了，`api/**` 里每个模块却仍能随手拿 store/cas/sink/net/runtime，门禁
// 看不见。H5 的顺序不可颠倒：
//
//   1. **字段私有化**：`pub struct Inner` 的字段不再带 `pub(crate)`，跨模块只能走
//      `Inner` 的**窄访问器**（只读引用；`&mut` 能力一律另设具名方法）。构造收口到
//      组装期 DTO `InnerInit`，它只允许出现在定义处与组装点，不许变成第二个读取面。
//   2. **门禁（本节）**：扫 `api/**` 里形如 `inner.<访问器>(` 的调用，以及
//      `impl Inner` 块里的 `self.<访问器>(`（方法搬出去不算绕过），映射到能力组，
//      与白名单比对。
//   3. **按红拆分**：白名单里能力组 ≥3 的文件是“先于门禁存在”的集中度，门禁不
//      拆它们（拆 5 个文件远超门禁职责）——门禁的职责是把它们钉住、只减不增。
//
// 判据是**文本启发式**：与全文件其余门禁一致（纯文本扫描器，不做 AST）。
// 已知盲区（有意接受、并写在这里而不是假装没有）：`inner.health()` /
// `inner.event_seq()` 这类**已经组合好**的窄方法不折算成能力组——它们的字段读
// 发生在 `api/core/diagnostics.rs`，那个文件已经在白名单里按 5 个能力组登记，
// 所以“读的事实”不会因为多包一层方法而消失；盲区只剩“同一份已登记能力再包一层
// 方便方法”这种无信息量重复，不值得为它引入 AST。
//
// 豁免规则沿用 §4.11.4：存量债只能减不能增、每条带 owner + 到期日；
// **新文件/新代码从 0 起算**（未登记文件里出现任何能力组访问器即红）。

/// 访问器 → 能力组（`api/core/inner.rs` 里那批窄访问器的唯一出处）。
///
/// `h5_inner_access_whitelist` 会校验两件事，防止这张表自己腐烂：
/// 表里的每个名字都仍能在 `inner.rs` 找到 `fn <名字>(`；被用到的访问器必须
/// 在表里（否则门禁看不见它，等于没有）。
static H5_CAPABILITY_ACCESSORS: &[(&str, &[&str])] = &[
	("store", &["store", "store_reader"]),
	("log", &["log_sink", "log_store", "log_executor_health"]),
	("event", &["event_sink", "emit", "peers_snapshot"]),
	("net", &["net"]),
	("cas", &["cas"]),
	(
		"runtime",
		&["runtime", "lifecycle", "tasks_alive", "shutdown_report"],
	),
	(
		"config",
		&["config", "is_shutting_down", "history_retention_rows"],
	),
	("testhook", &["gc_cas_full_walks", "finish_test_transfer"]),
];

/// `Inner` 上**不折算能力组**的已组合窄方法（见本节顶部“已知盲区”）。
///
/// 新加 `Inner` 方法时必须二选一：要么是能力访问器（登记到
/// `H5_CAPABILITY_ACCESSORS`），要么在这里登记“为什么它不需要分组”。
static H5_NON_CAPABILITY_METHODS: &[&str] = &[
	// 健康/水位投影：字段读已由 `api/core/diagnostics.rs` 的 5 组登记。
	"health",
	"event_seq",
	"event_instance_id",
	"log_health",
	// 关闭编排：`Core::drop` 的唯一入口，六阶段表在 `inner.rs` 内部。
	"shutdown",
];

/// 一个 `api/**` 文件允许的能力组（freeze 基线：审计值 = 实测集合）。
struct H5Allowance {
	/// 相对仓库根的 POSIX 路径。
	path: &'static str,
	/// 允许的能力组（组名来自 `H5_CAPABILITY_ACCESSORS`）。
	///
	/// **只许收紧**：删组不会红；加组必须先拆文件或走 §4.11.4 的存量债流程。
	allowed: &'static [&'static str],
	expires: &'static str,
	owner: &'static str,
}

/// H5 白名单：`api/**` 里**当前**已经跨能力组的文件。
///
/// 这些条目是“先于门禁存在”的集中度，不是批准继续加耦合。能力组 ≥3 的条目
/// （`ingest.rs` 6 组、`mod.rs` 7 组、`commands.rs` 6 组、`queries.rs` 5 组、
/// `lifecycle.rs` 5 组、`diagnostics.rs` 5 组）就是“按红拆分”的候选清单；本文件只
/// 负责让门禁看得见它们，拆分另派。
///
/// owner 一律记为 `api` 分层任务：这些文件不是某个执行体 owner 的私有债，而是
/// facade 层的职责混装。
static H5_WHITELIST: &[H5Allowance] = &[
	H5Allowance {
		path: "cb_core/src/api/commands.rs",
		allowed: &["cas", "config", "event", "log", "net", "store"],
		expires: "2027-03-31",
		owner: "arch-owner（H5 之后的 api 分层任务）",
	},
	H5Allowance {
		path: "cb_core/src/api/ingest.rs",
		allowed: &["cas", "config", "log", "net", "runtime", "store"],
		expires: "2027-03-31",
		owner: "arch-owner（H5 之后的 api 分层任务）",
	},
	H5Allowance {
		path: "cb_core/src/api/mod.rs",
		allowed: &[
			"cas", "config", "event", "log", "runtime", "store", "testhook",
		],
		expires: "2027-03-31",
		owner: "arch-owner（H5 之后的 api 分层任务）",
	},
	H5Allowance {
		path: "cb_core/src/api/queries.rs",
		allowed: &["config", "event", "log", "net", "store"],
		expires: "2027-03-31",
		owner: "arch-owner（H5 之后的 api 分层任务）",
	},
	H5Allowance {
		path: "cb_core/src/api/ingest/gc.rs",
		allowed: &["cas", "config", "log", "store", "testhook"],
		expires: "2027-03-31",
		owner: "arch-owner（H5 之后的 api 分层任务）",
	},
	H5Allowance {
		// `apply_ingest` / `run_local_ingest_job`（带 `Instant` 计时）住在 `phases.rs`，
		// 因为 `api/ingest.rs` 贴着 G9 的 600 行硬预算。**不是新增耦合**：这 5 组就是
		// 这段 ingest 实现本身需要的能力组。
		path: "cb_core/src/api/ingest/phases.rs",
		allowed: &["cas", "config", "log", "net", "store"],
		expires: "2027-03-31",
		owner: "arch-owner（G9 拆分，能力组未扩张）",
	},
	H5Allowance {
		path: "cb_core/src/api/core/lifecycle.rs",
		allowed: &["cas", "config", "log", "runtime", "store"],
		// `Core::try_init` 是唯一组装点：所有执行体句柄都在这里被建出来再交给
		// `InnerInit`，天然需要多组能力。它不该拆：拆开只会把“组装”变成跨文件
		// 的隐式约定（比 5 组能力更难审）。
		expires: "2027-03-31",
		owner: "arch-owner（组装点，允许常驻多组）",
	},
	H5Allowance {
		path: "cb_core/src/api/core/diagnostics.rs",
		allowed: &["store", "log", "event", "net", "runtime"],
		// `impl Inner::health()` 是唯一聚合投影：每个执行体的健康项都要读一次。
		// 拆成两个文件只会把同样的 5 组读搬到两处，不减少耦合。
		expires: "2027-03-31",
		owner: "arch-owner（只读健康投影，允许常驻多组）",
	},
	H5Allowance {
		path: "cb_core/src/api/core/tests/clear_cache.rs",
		allowed: &["cas", "store"],
		expires: "2027-03-31",
		owner: "test-owner",
	},
	H5Allowance {
		path: "cb_core/src/api/core/tests/gc_walk.rs",
		allowed: &["cas", "store", "testhook"],
		expires: "2027-03-31",
		owner: "test-owner",
	},
	H5Allowance {
		path: "cb_core/src/api/core/tests/log_sink_shutdown.rs",
		allowed: &["log"],
		expires: "2027-03-31",
		owner: "test-owner",
	},
	H5Allowance {
		// L3（durability worker 配置顺序）：运行时不变量必须观察“唯一 worker 的
		// claim 已被 init 消费”，因此读一次 `Inner::cas()`；没有别的可见入口。
		path: "cb_core/src/api/core/tests/durability_worker.rs",
		allowed: &["cas"],
		expires: "2027-03-31",
		owner: "lifecycle-owner（L3：worker 只能由 init 启动）",
	},
	H5Allowance {
		path: "cb_core/src/api/core/tests/startup_reconciliation.rs",
		allowed: &["cas", "store"],
		expires: "2027-03-31",
		owner: "test-owner",
	},
	H5Allowance {
		path: "cb_core/src/api/tests/export_backup.rs",
		allowed: &["cas", "store"],
		expires: "2027-03-31",
		owner: "test-owner",
	},
	H5Allowance {
		path: "cb_core/src/api/tests/gc.rs",
		allowed: &["cas", "store"],
		expires: "2027-03-31",
		owner: "test-owner",
	},
	H5Allowance {
		path: "cb_core/src/api/tests/image.rs",
		allowed: &["cas", "store"],
		expires: "2027-03-31",
		owner: "test-owner",
	},
	H5Allowance {
		path: "cb_core/src/api/tests/ingest.rs",
		allowed: &["cas", "store"],
		expires: "2027-03-31",
		owner: "test-owner",
	},
	H5Allowance {
		path: "cb_core/src/api/tests/m2_meta.rs",
		allowed: &["net"],
		expires: "2027-03-31",
		owner: "test-owner",
	},
	H5Allowance {
		path: "cb_core/src/api/tests/m3_content.rs",
		allowed: &["cas", "net", "store"],
		expires: "2027-03-31",
		owner: "test-owner",
	},
];

/// `api/core/inner.rs`：`Inner` 的定义处，也是唯一允许直接读字段的文件。
const H5_INNER_FILE: &str = "cb_core/src/api/core/inner.rs";

/// `Inner` 字段数基线（H5 审计：23；其中 `gc_cas_full_walks` 是 `#[cfg(test)]`，
/// 生产构建 22 个）。**只减不增**：god object 的规模本身也是被门禁盯住的量。
const H5_INNER_FIELD_BASELINE: usize = 23;

/// 能力组 → 组名（访问器名 → 组名）；没登记返回 `None`。
fn h5_group_of_accessor(name: &str) -> Option<&'static str> {
	for (group, names) in H5_CAPABILITY_ACCESSORS {
		if names.contains(&name) {
			return Some(group);
		}
	}
	None
}

fn h5_skip_ws(bytes: &[u8], mut i: usize) -> usize {
	while i < bytes.len() && bytes[i].is_ascii_whitespace() {
		i += 1;
	}
	i
}

fn h5_line_of(source: &str, byte_index: usize) -> usize {
	source[..byte_index].matches('\n').count() + 1
}

/// 扫 `inner . <ident> (`（允许 `.inner` 与 `.` 之间换行：rustfmt 的长链式会这么写）。
fn h5_inner_accessor_calls(source: &str) -> Vec<(usize, String)> {
	let bytes = source.as_bytes();
	let mut out = Vec::new();
	let mut search = 0;
	while let Some(pos) = source[search..].find("inner") {
		let start = search + pos;
		search = start + "inner".len();
		// 左边必须是字段访问的点：`x.inner`，而不是 `inner` 变量或 `Inner` 类型。
		if start == 0 || bytes[start - 1] != b'.' {
			continue;
		}
		let mut i = h5_skip_ws(bytes, start + "inner".len());
		if i >= bytes.len() || bytes[i] != b'.' {
			continue;
		}
		i = h5_skip_ws(bytes, i + 1);
		let ident_start = i;
		while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
			i += 1;
		}
		let ident = &source[ident_start..i];
		let j = h5_skip_ws(bytes, i);
		if !ident.is_empty() && j < bytes.len() && bytes[j] == b'(' {
			out.push((h5_line_of(source, start), ident.to_string()));
		}
	}
	out
}

/// 扫 `self . <ident> (`（只用于 `impl Inner` 出现在别的文件时的字段读）。
fn h5_self_accessor_calls(source: &str) -> Vec<(usize, String)> {
	let bytes = source.as_bytes();
	let mut out = Vec::new();
	let mut search = 0;
	while let Some(pos) = source[search..].find("self") {
		let start = search + pos;
		search = start + "self".len();
		if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
			continue;
		}
		let mut i = h5_skip_ws(bytes, start + "self".len());
		if i >= bytes.len() || bytes[i] != b'.' {
			continue;
		}
		i = h5_skip_ws(bytes, i + 1);
		let ident_start = i;
		while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
			i += 1;
		}
		let ident = &source[ident_start..i];
		let j = h5_skip_ws(bytes, i);
		if !ident.is_empty() && j < bytes.len() && bytes[j] == b'(' {
			out.push((h5_line_of(source, start), ident.to_string()));
		}
	}
	out
}

/// 取 `header` 之后的第一个“列 0 的 `}`”之前的内容（结构体 body）。
fn h5_struct_body<'a>(source: &'a str, header: &str) -> Option<&'a str> {
	let start = source.find(header)? + header.len();
	let rest = &source[start..];
	let mut offset = 0;
	for line in rest.split_inclusive('\n') {
		if line.trim_start().starts_with('}') && !line.starts_with('\t') && !line.starts_with(' ') {
			return Some(&rest[..offset]);
		}
		offset += line.len();
	}
	None
}

/// H5 主门禁：`api/**` 的能力组 ⊆ 白名单；未登记文件从 0 起算。
#[test]
fn h5_inner_access_whitelist() {
	let root = repo_root();
	let api_root = src_root().join("api");
	let mut violations: Vec<String> = Vec::new();

	for path in all_rust_files(&api_root) {
		let rel = posix_rel(&root, &path);
		if rel == H5_INNER_FILE {
			continue; // 定义处：访问器本体，不算使用者
		}
		let code = strip_strings(&strip_comments(&read(&path)));
		let mut calls = h5_inner_accessor_calls(&code);
		// `impl Inner` 挪到别的文件时，字段读长成 `self.<访问器>(`：同样计入能力组
		// （否则“把方法搬出去”就是绕过门禁的暗道）。
		if code.contains("impl Inner") {
			calls.extend(h5_self_accessor_calls(&code));
		}
		let mut groups: BTreeSet<&'static str> = BTreeSet::new();
		for (line, name) in &calls {
			if let Some(group) = h5_group_of_accessor(name) {
				groups.insert(group);
			} else if !H5_NON_CAPABILITY_METHODS.contains(&name.as_str()) {
				violations.push(format!(
					"{rel}:{line} 出现未登记的能力访问器 `{name}(`：新访问器必须同时登记到 H5_CAPABILITY_ACCESSORS（否则门禁看不见它，等于没有）"
				));
			}
		}
		if groups.is_empty() {
			continue;
		}
		let Some(entry) = H5_WHITELIST.iter().find(|entry| entry.path == rel) else {
			violations.push(format!(
				"{rel} 出现 {} 个能力组 [{}]：**未登记文件从 0 起算**——新代码不许一上来就跨能力组；先拆文件/收窄访问面，再按 §4.11.4 登记 allowed（带 owner + 到期日）",
				groups.len(),
				groups.iter().copied().collect::<Vec<_>>().join(", ")
			));
			continue;
		};
		// 到期日 / owner / 能力组数只减不增（audited = allowed.len()）。
		let exemption = Exemption {
			path: entry.path,
			audited: entry.allowed.len(),
			expires: entry.expires,
			owner: entry.owner,
		};
		check_exemption(&exemption, groups.len(), 0, "Inner 能力组");
		for group in &groups {
			if !entry.allowed.contains(group) {
				violations.push(format!(
					"{rel} 用了未声明的能力组 `{group}`（白名单只允许 [{}]）：能力组只能收紧，不能加",
					entry.allowed.join(", ")
				));
			}
		}
	}

	// 白名单条目必须指向真实存在的文件（改名/删除后要同步删条目）。
	for entry in H5_WHITELIST {
		if !root.join(entry.path).is_file() {
			violations.push(format!(
				"H5 白名单条目 {} 指向不存在的文件：文件已改名/删除，请同步删掉这个条目",
				entry.path
			));
		}
	}

	// 表不能腐烂：登记过的访问器必须仍存在于 `inner.rs`。
	let inner_src = strip_comments(&read(&root.join(H5_INNER_FILE)));
	for (_, names) in H5_CAPABILITY_ACCESSORS {
		for name in *names {
			if !inner_src.contains(&format!("fn {name}(")) {
				violations.push(format!(
					"H5_CAPABILITY_ACCESSORS 里的 `{name}` 在 {H5_INNER_FILE} 找不到 `fn {name}(`：表已腐烂，请同步"
				));
			}
		}
	}

	// `impl Inner` 只允许出现在定义文件与已登记的投影文件里（见白名单注释）。
	let impl_allow = [H5_INNER_FILE, "cb_core/src/api/core/diagnostics.rs"];
	for path in all_rust_files(&src_root()) {
		let rel = posix_rel(&root, &path);
		if impl_allow.contains(&rel.as_str()) {
			continue;
		}
		let code = strip_comments(&read(&path));
		if code.contains("impl Inner") {
			violations.push(format!(
				"{rel} 出现 `impl Inner`：`Inner` 的方法只允许在定义文件与已登记的投影文件（{}）里实现，否则能力边界会漏",
				impl_allow.join(" / ")
			));
		}
	}

	assert!(
		violations.is_empty(),
		"H5 违反：`Inner` 能力白名单\n{}",
		violations.join("\n")
	);
}

/// H5：字段可见性不许回退，god object 规模只许变小。
#[test]
fn h5_inner_fields_stay_private() {
	let root = repo_root();
	let source = strip_comments(&read(&root.join(H5_INNER_FILE)));
	let body = h5_struct_body(&source, "pub struct Inner {")
		.unwrap_or_else(|| panic!("{H5_INNER_FILE} 必须仍有 `pub struct Inner {{`"));
	assert!(
		!body.contains("pub(crate)"),
		"`Inner` 的字段必须保持私有（H5 第一步）：body 里又出现了 `pub(crate)`。\
		 跨模块读状态请加窄访问器并登记 H5_CAPABILITY_ACCESSORS，不要放宽字段可见性"
	);
	let fields = body
		.lines()
		.filter(|line| {
			let trimmed = line.trim();
			!trimmed.is_empty()
				&& !trimmed.starts_with("//")
				&& !trimmed.starts_with("#[")
				&& trimmed.ends_with(',')
				&& trimmed.contains(':')
		})
		.count();
	assert!(
		fields <= H5_INNER_FIELD_BASELINE,
		"`Inner` 字段数 {fields} > 基线 {H5_INNER_FIELD_BASELINE}：god object 只许变小。\
		 新能力若要长期驻留，先问“它是不是该有自己的执行体/子结构”，并把基线往下调"
	);
}

/// H5：组装 DTO `InnerInit` 只许出现在定义处与唯一构造点。
#[test]
fn h5_inner_init_only_at_assembly() {
	let root = repo_root();
	let allowed = [H5_INNER_FILE, "cb_core/src/api/core/lifecycle.rs"];
	let mut violations = Vec::new();
	for path in all_rust_files(&src_root()) {
		let rel = posix_rel(&root, &path);
		if allowed.contains(&rel.as_str()) {
			continue;
		}
		let code = strip_comments(&read(&path));
		if code.contains("InnerInit") {
			violations.push(format!(
				"{rel} 提到 `InnerInit`：组装 DTO 只允许在定义（inner.rs）与构造点（lifecycle.rs）出现——\
				 否则它就变成第二个读取面（H5 的“组装 DTO 不许变成能力面”）"
			));
		}
	}
	assert!(
		violations.is_empty(),
		"H5 违反：`InnerInit` 边界\n{}",
		violations.join("\n")
	);
}
