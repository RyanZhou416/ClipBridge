//! C 字符串 helper、所有 JSON DTO 与 `parse_cfg` / `parse_snapshot`。
//!
//! 这是原先三个平台各自 `bridge.rs` 的唯一实现。平台 crate 的 `bridge.rs` 仅保留
//! 一行 `pub use cb_core_ffi::marshal::*;` 兼容 shim，以维持文档中的目录布局。

use crate::errors::FfiError;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use cb_core::api::{AppConfig, CoreConfig, GlobalPolicy};
use cb_core::clipboard::{ClipboardFileEntry, ClipboardSnapshot};
use cb_core::model::ItemKind;
use cb_core::policy::SizeLimits;
use cb_core::store::HistoryFilter;
use serde::Deserialize;
use std::os::raw::c_char;
use std::path::PathBuf;

/// 把 C 侧 NUL 结尾字符串借成 `&str`。
///
/// 失败一律是“参数层”错误 → `INVALID_MESSAGE`（§4.8.6 A 表第一行）。
pub(crate) fn cstr_to_str<'a>(p: *const c_char) -> anyhow::Result<&'a str> {
	if p.is_null() {
		return Err(FfiError::invalid_msg("null c string"));
	}
	let s = unsafe { std::ffi::CStr::from_ptr(p) }
		.to_str()
		.map_err(FfiError::invalid)?;
	Ok(s)
}

#[derive(Deserialize)]
struct LimitsDto {
	#[serde(default)]
	soft_text_bytes: Option<i64>,
	#[serde(default)]
	soft_image_bytes: Option<i64>,
	#[serde(default)]
	soft_file_total_bytes: Option<i64>,
	#[serde(default)]
	hard_text_bytes: Option<i64>,
	#[serde(default)]
	hard_image_bytes: Option<i64>,
	#[serde(default)]
	hard_file_total_bytes: Option<i64>,
	#[serde(default)]
	text_auto_prefetch_bytes: Option<i64>,
}

impl From<LimitsDto> for SizeLimits {
	fn from(val: LimitsDto) -> Self {
		let def = SizeLimits::default();
		SizeLimits {
			soft_text_bytes: val.soft_text_bytes.unwrap_or(def.soft_text_bytes),
			soft_image_bytes: val.soft_image_bytes.unwrap_or(def.soft_image_bytes),
			soft_file_total_bytes: val
				.soft_file_total_bytes
				.unwrap_or(def.soft_file_total_bytes),
			hard_text_bytes: val.hard_text_bytes.unwrap_or(def.hard_text_bytes),
			hard_image_bytes: val.hard_image_bytes.unwrap_or(def.hard_image_bytes),
			hard_file_total_bytes: val
				.hard_file_total_bytes
				.unwrap_or(def.hard_file_total_bytes),
			text_auto_prefetch_bytes: val
				.text_auto_prefetch_bytes
				.unwrap_or(def.text_auto_prefetch_bytes),
		}
	}
}

#[derive(Deserialize)]
struct AppConfigDto {
	#[serde(default)]
	size_limits: Option<LimitsDto>,
	#[serde(default)]
	global_policy: Option<String>,
	#[serde(default)]
	gc_history_max_items: Option<i64>,
	#[serde(default)]
	gc_cas_max_bytes: Option<i64>,
}

#[derive(Deserialize)]
struct InitConfigDto {
	device_id: String,
	device_name: String,
	account_uid: String,
	/// F15：密码在反序列化边界就进入可擦除包装；错误路径/提前返回时 drop 会
	/// 擦除缓冲区，成功路径把它移入 `CoreConfig`（由 `CoreConfig::drop` 擦除）。
	account_password: cb_core::api::SecretString,
	data_dir: String,
	cache_dir: String,

	/// 可选：true 时完全跳过 NetManager（不 bind socket、不启动 mDNS）。
	/// 缺省 false，保持正式应用网络开启。
	#[serde(default)]
	disable_network: bool,

	// 接受嵌套的 app_config
	#[serde(default)]
	app_config: Option<AppConfigDto>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum ShareMode {
	#[default]
	Default,
	LocalOnly,
	Force,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SnapshotKind {
	Text,
	Image,
	FileList,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct TextDto {
	#[serde(default)]
	mime: Option<String>,
	utf8: String,
}

#[derive(Debug, Deserialize)]
struct ImageDto {
	mime: String,
	bytes_b64: String,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct ClipboardSnapshotDto {
	#[serde(rename = "type")]
	ty: Option<String>,

	ts_ms: i64,

	#[serde(default)]
	source_app: Option<String>,

	kind: SnapshotKind,

	#[serde(default)]
	share_mode: ShareMode,

	#[serde(default)]
	text: Option<TextDto>,
	#[serde(default)]
	image: Option<ImageDto>,
	#[serde(default)]
	files: Vec<ClipboardFileEntry>,
}

/// `cb_list_history` 查询 DTO
/// （头文件的 `query_json` 投影：`{after_seq?, before_seq?, limit?, kind?, device_id?,
/// from_ms?, to_ms?}`）。
///
/// 两个游标**互斥**：`after_seq` 向前增量、`before_seq` 向后浏览（见
/// [`crate::exports::cb_list_history`] 的入口校验）。`0` 与缺省同义，两个字段都按这个
/// 编码处理，避免外壳把 `0` 当成“合法游标”而触发误判。
///
/// 四个过滤字段（F2）由 [`Self::filter`] 校验并投影成
/// [`cb_core::store::HistoryFilter`]：**非法取值是参数错误**（`INVALID_MESSAGE`），
/// 不像未知字段那样被 serde 静默忽略——否则一次拼错的 `kind` 会悄悄退化成
/// “全类型”，外壳看不出自己筛了个空气。
///
/// 头文件从未声明基于 `cursor` 的倒序翻页，因此这里没有 `cursor` 字段：未知字段由
/// serde 忽略，不会出现“两套分页游标”的分叉。
#[derive(Deserialize)]
pub(crate) struct HistoryQueryDto {
	#[serde(default = "default_limit")]
	pub(crate) limit: usize,
	/// 增量水位（`history.history_id`）：`None` / `Some(0)` 都是“未指定”，由
	/// `Core::list_history_page` 解释首拉，FFI 不做第二套首拉逻辑。
	#[serde(default)]
	pub(crate) after_seq: Option<u64>,
	/// 历史浏览水位（`history.history_id`）：`Some(n)` = “取比 `n` 更旧的倒序一页”
	/// （LoadMore），与 `after_seq` 互斥；`None` / `Some(0)` 都表示“未指定”。
	#[serde(default)]
	pub(crate) before_seq: Option<u64>,
	/// F2 过滤：只保留该类型（`text` / `image` / `file_list`）。
	#[serde(default)]
	pub(crate) kind: Option<String>,
	/// F2 过滤：只保留该来源设备（`items.owner_device_id`）。
	#[serde(default)]
	pub(crate) device_id: Option<String>,
	/// F2 过滤：`items.created_ts_ms >= from_ms`（闭区间下界，含端点）。
	#[serde(default)]
	pub(crate) from_ms: Option<i64>,
	/// F2 过滤：`items.created_ts_ms <= to_ms`（闭区间上界，含端点）。
	#[serde(default)]
	pub(crate) to_ms: Option<i64>,
}

impl HistoryQueryDto {
	/// 把四个过滤字段校验并投影成 `HistoryFilter`（借用本 DTO 的 `device_id`）。
	///
	/// fail-closed 的判据（全部映射成 `INVALID_MESSAGE`，**不静默忽略**）：
	/// - `kind` 不是 `text` / `image` / `file_list`（含空串、大小写不符）；
	/// - `device_id` 是空串（空设备号不是“不过滤”，是拼错了参数）；
	/// - `from_ms > to_ms`（空区间；`from_ms == to_ms` 是合法的单点闭区间）。
	///
	/// `kind` / `device_id` 的类型错误（例如给数字）在 serde 反序列化阶段就已经
	/// 失败，同样是 `INVALID_MESSAGE`。
	pub(crate) fn filter(&self) -> anyhow::Result<HistoryFilter<'_>> {
		let kind = match self.kind.as_deref() {
			None => None,
			Some(raw) => Some(parse_item_kind(raw)?),
		};
		let device_id = match self.device_id.as_deref() {
			None => None,
			Some("") => {
				return Err(FfiError::invalid_msg(
					"device_id must not be empty (omit the field to disable the filter)",
				));
			}
			Some(raw) => Some(raw),
		};
		let filter = HistoryFilter {
			kind,
			device_id,
			from_ms: self.from_ms,
			to_ms: self.to_ms,
		};
		// 区间合法性只有一条规则，出处与 Core/Store 相同（`HistoryFilter::validate`），
		// 这里只是把错误码换成调用方参数错误该有的 `INVALID_MESSAGE`。
		filter
			.validate()
			.map_err(|e| FfiError::invalid_msg(format!("invalid history filter: {e:#}")))?;
		Ok(filter)
	}
}

/// `ItemKind` 的 wire 形态（与 `ItemMeta.kind` 的 serde snake_case、`items.kind` 的
/// CHECK 约束同一组取值）。未知值 → `INVALID_MESSAGE`（fail-closed）。
fn parse_item_kind(raw: &str) -> anyhow::Result<ItemKind> {
	match raw {
		"text" => Ok(ItemKind::Text),
		"image" => Ok(ItemKind::Image),
		"file_list" => Ok(ItemKind::FileList),
		other => Err(FfiError::invalid_msg(format!(
			"invalid kind: {other} (expected text|image|file_list)"
		))),
	}
}

fn default_limit() -> usize {
	20
}

/// `cb_ensure_content_cached` 请求 DTO。
#[derive(Deserialize)]
pub(crate) struct EnsureContentDto {
	pub(crate) item_id: String,
	pub(crate) file_id: Option<String>,
	// prefer_peer: Option<String>, // 预留，Core API 升级后可传入
}

/// `cb_set_peer_policy` 请求 DTO。
#[derive(Deserialize)]
pub(crate) struct PeerPolicyDto {
	pub(crate) peer_id: String,
	#[serde(default)]
	pub(crate) share_to_peer: Option<bool>,
	#[serde(default)]
	pub(crate) accept_from_peer: Option<bool>,
}

/// `cb_clear_peer_fingerprint` 请求 DTO。
#[derive(Deserialize)]
pub(crate) struct ClearFingerprintDto {
	pub(crate) peer_id: String,
}

#[derive(Deserialize)]
struct ItemIdDto {
	item_id: String,
}

/// `cb_get_item_meta` / `cb_delete_item_*` 的入参兼容：JSON 字符串或 `{"item_id": ...}`。
pub(crate) fn parse_item_id(json_str: &str) -> anyhow::Result<String> {
	if let Ok(s) = serde_json::from_str::<String>(json_str) {
		Ok(s)
	} else {
		let obj: ItemIdDto = serde_json::from_str(json_str)
			.map_err(|e| FfiError::invalid_msg(format!("invalid item_id json: {e}")))?;
		Ok(obj.item_id)
	}
}

/// `cb_query_cache_stats` 查询 DTO（默认 bucket 10s）。
#[derive(Deserialize)]
pub(crate) struct CacheStatsQueryDto {
	#[serde(default)]
	pub(crate) start_ts_ms: i64,
	#[serde(default)]
	pub(crate) end_ts_ms: i64,
	#[serde(default = "default_bucket_10")]
	pub(crate) bucket_sec: i32,
}

fn default_bucket_10() -> i32 {
	10
}

/// `cb_query_net_stats` 查询 DTO（默认 bucket 10s）。
#[derive(Deserialize)]
pub(crate) struct NetStatsQueryDto {
	#[serde(default)]
	pub(crate) start_ts_ms: i64,
	#[serde(default)]
	pub(crate) end_ts_ms: i64,
	#[serde(default = "default_bucket_10")]
	pub(crate) bucket_sec: i32,
}

/// `cb_query_activity_stats` 查询 DTO（默认 bucket 60s）。
#[derive(Deserialize)]
pub(crate) struct ActivityStatsQueryDto {
	#[serde(default)]
	pub(crate) start_ts_ms: i64,
	#[serde(default)]
	pub(crate) end_ts_ms: i64,
	#[serde(default = "default_bucket_60")]
	pub(crate) bucket_sec: i32,
}

fn default_bucket_60() -> i32 {
	60
}

/// 判断账号密码是否属于“需要提醒但必须接受”的弱密码集合。
///
/// 空/纯空白密码由 [`parse_cfg`] 单独拒绝；本函数返回 `None` 表示未命中提醒条件。
/// 返回值是稳定的机器可读原因，便于日志检索：
/// - `"same_as_username"`：去掉首尾空白后与账号 uid 相同；
/// - `"too_short"`：不足 12 个字符。
///
/// 只用于**告警**，绝不用于拒绝：core 无法区分“登录已有账号”与“创建新账号”，
/// 硬拒绝会让历史短密码用户升级后直接无法启动。真正的熵约束在壳侧。
fn password_weakness_reason(password: &str, uid: &str) -> Option<&'static str> {
	if password.trim() == uid.trim() {
		return Some("same_as_username");
	}
	if password.chars().count() < 12 {
		return Some("too_short");
	}
	None
}

pub fn parse_cfg(json: &str) -> anyhow::Result<cb_core::api::CoreConfig> {
	// 1. 使用 InitConfigDto 进行反序列化 (支持 app_config 嵌套和数字类型的 GC 配置)
	let dto: InitConfigDto = serde_json::from_str(json)
		.map_err(|e| FfiError::invalid_msg(format!("invalid cfg_json: {e}")))?;

	// 1.1 拒绝空/纯空白密码（审计 F11，纵深防御）。
	// 空密码会让 core 注册一个“空密码即可认证”的 OPAQUE 账号，任何 LAN peer 都能通过
	// 握手并被自动 TOFU 固定。复杂度策略仍由壳侧负责，这里只做“绝不接受空凭据”的兜底，
	// 且在 `Core::try_init`（OPAQUE setup / 证书初始化）之前失败。
	if dto.account_password.expose().trim().is_empty() {
		return Err(FfiError::invalid_msg("account_password must not be empty"));
	}

	// 1.2 弱密码只告警、不拒绝（审计 F3 的兼容性妥协；parse_cfg 每次初始化只调用一次）。
	//
	// 背景：OPAQUE 的 ServerSetup 由共享账号密码确定性派生，攻击者观察到一次握手即可
	// 对候选密码做离线验证（约 2×Argon2id/猜测）。在没有带外配对码的前提下，真正让
	// 离线猜测不可行的是**密码熵**，硬约束落在壳侧：创建/修改账号时强制 ≥12 字符 +
	// 熵下限，并提供 160-bit 生成器。这里只是纵深防御的第二道提醒——一旦硬拒绝，
	// 历史短密码用户升级后会直接无法启动，而且 core 无法区分“登录”与“创建/修改”。
	if let Some(reason) = password_weakness_reason(dto.account_password.expose(), &dto.account_uid)
	{
		eprintln!(
			"[cb_core_ffi][WARN] weak account_password detected ({reason}); accepting for \
			 backward compatibility. Use a strong account secret generated by the ClipBridge \
			 shell (at least 12 characters, 160-bit generator)."
		);
	}

	// 2. 构造 AppConfig
	let app_config = if let Some(app) = dto.app_config {
		// 安全开关必须 **fail-closed**（B1）：旧实现把任何非 `DenyAll` 的值（含拼错的
		// 策略名）静默当 `AllowAll`，于是“已禁用分享”可能被一个笔误翻转成“全放行”。
		// 字段缺省仍走 `AppConfig::default()`（壳侧兼容）；未知值是参数错误。
		let policy = match app.global_policy.as_deref() {
			None | Some("AllowAll") => GlobalPolicy::AllowAll,
			Some("DenyAll") => GlobalPolicy::DenyAll,
			Some(other) => {
				return Err(FfiError::invalid_msg(format!(
					"invalid app_config.global_policy: {other} (expected AllowAll|DenyAll)"
				)));
			}
		};
		AppConfig {
			size_limits: app.size_limits.map(|l| l.into()).unwrap_or_default(),
			global_policy: policy,
			gc_history_max_items: app.gc_history_max_items.unwrap_or(50_000),
			gc_cas_max_bytes: app.gc_cas_max_bytes.unwrap_or(1024 * 1024 * 1024),
		}
	} else {
		AppConfig::default()
	};

	// 3. 返回 CoreConfig
	// 密码从 SecretString 取出所有权后立刻移入 CoreConfig；中间不产生第三份副本。
	let account_password = dto.account_password.into_plain_string();
	Ok(CoreConfig {
		device_id: dto.device_id,
		device_name: dto.device_name,
		account_uid: dto.account_uid,
		account_password,
		data_dir: dto.data_dir,
		cache_dir: dto.cache_dir,
		app_config,
		disable_network: dto.disable_network,
	})
}

pub fn parse_snapshot(json: &str) -> anyhow::Result<(ClipboardSnapshot, ShareMode)> {
	let dto: ClipboardSnapshotDto = serde_json::from_str(json)
		.map_err(|e| FfiError::invalid_msg(format!("invalid snapshot_json: {e}")))?;

	// type 字段：建议严格
	if dto.ty.as_deref() != Some("ClipboardSnapshot") {
		return Err(FfiError::invalid_msg(
			"invalid snapshot.type: expected ClipboardSnapshot",
		));
	}

	let ts_ms = dto.ts_ms;

	let snap = match dto.kind {
		SnapshotKind::Text => {
			let t = dto
				.text
				.ok_or_else(|| FfiError::invalid_msg("kind=text requires .text"))?;
			ClipboardSnapshot::Text {
				text_utf8: t.utf8,
				ts_ms,
			}
		}
		SnapshotKind::Image => {
			let i = dto
				.image
				.ok_or_else(|| FfiError::invalid_msg("kind=image requires .image"))?;
			let bytes = B64
				.decode(i.bytes_b64.as_bytes())
				.map_err(|e| FfiError::invalid_msg(format!("invalid image.bytes_b64: {e}")))?;
			ClipboardSnapshot::Image {
				bytes,
				mime: i.mime,
				ts_ms,
			}
		}
		SnapshotKind::FileList => {
			if dto.files.is_empty() {
				return Err(FfiError::invalid_msg(
					"kind=file_list requires non-empty files[]",
				));
			}
			ClipboardSnapshot::FileList {
				files: dto.files,
				ts_ms,
			}
		}
	};

	Ok((snap, dto.share_mode))
}

/// `cb_restore_backup`（F3）的请求 DTO。
///
/// 入参：`{"backup_dir":"...","data_dir":"...","cache_dir":"...","overwrite":false}`
#[derive(Debug, serde::Deserialize)]
struct RestoreBackupDto {
	backup_dir: String,
	data_dir: String,
	cache_dir: String,
	/// 目标 `data_dir` 已有数据时必须显式 `true`（缺省 = 只允许空/全新目标）。
	#[serde(default)]
	overwrite: bool,
}

/// `cb_restore_backup` 的**已校验**入参。
#[derive(Debug, Clone)]
pub struct RestoreCfg {
	pub backup_dir: PathBuf,
	pub data_dir: PathBuf,
	pub cache_dir: PathBuf,
	pub overwrite: bool,
}

/// 解析并校验 `cb_restore_backup` 的 `cfg_json`（F3：pre-init 覆盖式恢复）。
///
/// 为什么在 `parse_cfg` 的同一层多做一步白名单：`cb_init` 的 `data_dir` / `cache_dir`
/// 只是**只读字符串**（Core 侧自己 `create_dir_all`），而恢复会 `rename`/替换目标
/// 目录、还会在它旁边建 `*.restore-partial`。也就是说路径在这里是**写入/改名凭据**，
/// 必须 fail-closed（§4.11.2 #6 的同一口径）：空串、首尾空白、控制字符、`..` 穿越、
/// 没有 `file_name()` 的根路径一律 `INVALID_MESSAGE`。
pub fn parse_restore_cfg(json: &str) -> anyhow::Result<RestoreCfg> {
	let dto: RestoreBackupDto = serde_json::from_str(json)
		.map_err(|e| FfiError::invalid_msg(format!("invalid restore cfg_json: {e}")))?;
	let backup_dir = restore_dir("backup_dir", &dto.backup_dir)?;
	let data_dir = restore_dir("data_dir", &dto.data_dir)?;
	let cache_dir = restore_dir("cache_dir", &dto.cache_dir)?;

	// 自证灾难：把 backup_dir 当成目标，恢复会把备份自己 rename 走。
	if backup_dir == data_dir || backup_dir == cache_dir {
		return Err(FfiError::invalid_msg(
			"backup_dir must not be the restore target (data_dir / cache_dir)",
		));
	}

	Ok(RestoreCfg {
		backup_dir,
		data_dir,
		cache_dir,
		overwrite: dto.overwrite,
	})
}

/// 单个目录字段的白名单校验（恢复的写入/改名凭据）。
fn restore_dir(field: &'static str, raw: &str) -> anyhow::Result<PathBuf> {
	if raw.trim().is_empty() {
		return Err(FfiError::invalid_msg(format!("{field} must not be empty")));
	}
	// 首尾空白会被部分平台静默裁剪（NTFS 尾点/空格、Win32 路径规范化），
	// 于是“校验的那份”和“实际落盘的那份”不是同一个路径。
	if raw.trim() != raw {
		return Err(FfiError::invalid_msg(format!(
			"{field} must not carry leading/trailing whitespace: {raw:?}"
		)));
	}
	// 控制字符（含 NUL）不进文件系统路径（与 util::path 的口径一致）。
	if raw.bytes().any(|byte| byte < 0x20) {
		return Err(FfiError::invalid_msg(format!(
			"{field} contains control characters"
		)));
	}
	let path = PathBuf::from(raw);
	// 穿越：恢复会把目标目录整个 rename 走，任何 `..` 都让“目标”落在不可预期的位置。
	for component in path.components() {
		if matches!(component, std::path::Component::ParentDir) {
			return Err(FfiError::invalid_msg(format!(
				"{field} must not contain `..`: {raw}"
			)));
		}
	}
	// 根目录 / `.` / `..` 没有 file_name：无法在它旁边构造 `*.restore-partial`。
	let has_name = path.file_name().is_some_and(|name| !name.is_empty());
	if !has_name {
		return Err(FfiError::invalid_msg(format!(
			"{field} must name a directory (not a filesystem root): {raw}"
		)));
	}
	Ok(path)
}

#[cfg(test)]
mod tests {
	use super::{parse_cfg, parse_restore_cfg, password_weakness_reason, HistoryQueryDto};
	use std::path::PathBuf;

	/// 构造一份字段齐全、仅密码可变的合法 cfg JSON（parse_cfg 不访问文件系统）。
	fn cfg_json(password: &str) -> String {
		serde_json::json!({
			"device_id": "dev-test",
			"device_name": "test-device",
			"account_uid": "acct-test",
			"account_password": password,
			"data_dir": "C:/tmp/clipbridge-test/data",
			"cache_dir": "C:/tmp/clipbridge-test/cache",
		})
		.to_string()
	}

	#[test]
	fn parse_cfg_rejects_empty_account_password() {
		let err = parse_cfg(&cfg_json("")).expect_err("empty account_password must be rejected");
		assert!(
			err.to_string()
				.contains("account_password must not be empty"),
			"unexpected error: {err:#}"
		);
	}

	#[test]
	fn parse_cfg_rejects_whitespace_only_account_password() {
		let err = parse_cfg(&cfg_json(" \t\r\n "))
			.expect_err("whitespace-only password must be rejected");
		assert!(
			err.to_string()
				.contains("account_password must not be empty"),
			"unexpected error: {err:#}"
		);
	}

	#[test]
	fn parse_cfg_accepts_non_empty_account_password() {
		let cfg = parse_cfg(&cfg_json("correct horse battery staple"))
			.expect("non-empty account_password must be accepted");
		assert_eq!(cfg.account_password, "correct horse battery staple");
		assert_eq!(cfg.account_uid, "acct-test");
		assert_eq!(cfg.device_id, "dev-test");
	}

	#[test]
	fn password_weakness_reason_flags_short_password() {
		assert_eq!(
			password_weakness_reason("short", "acct-test"),
			Some("too_short")
		);
	}

	#[test]
	fn password_weakness_reason_flags_password_equal_to_uid() {
		// 首尾空白先 trim 再比较；同一密码同时命中两种条件时优先报更严重的“等于账号名”。
		assert_eq!(
			password_weakness_reason("  acct-test  ", "acct-test"),
			Some("same_as_username")
		);
		assert_eq!(
			password_weakness_reason("acct-test", "acct-test"),
			Some("same_as_username")
		);
	}

	#[test]
	fn password_weakness_reason_accepts_long_password() {
		assert_eq!(
			password_weakness_reason("correct horse battery staple", "acct-test"),
			None
		);
	}

	#[test]
	fn parse_cfg_accepts_short_account_password_but_marks_it_weak() {
		// 兼容性：短密码仍然接受（不能被 F3 的缓解变成启动阻断），只走告警路径。
		let cfg = parse_cfg(&cfg_json("short")).expect("short password must stay accepted");
		assert_eq!(cfg.account_password, "short");
		assert_eq!(
			password_weakness_reason(&cfg.account_password, &cfg.account_uid),
			Some("too_short")
		);
	}

	/// 反序列化 + 在同一个作用域里用 `filter()`（返回值借用 DTO，不能跨作用域外带）。
	fn with_dto<T>(json: &str, f: impl FnOnce(&HistoryQueryDto) -> T) -> T {
		let dto: HistoryQueryDto = serde_json::from_str(json)
			.unwrap_or_else(|e| panic!("query json {json} 解析失败: {e}"));
		f(&dto)
	}

	/// F2：四个过滤字段都能解析；缺省 = 不过滤（全 `None`）。
	#[test]
	fn history_filter_parses_all_four_fields() {
		with_dto("{}", |dto| {
			let filter = dto.filter().expect("缺省过滤字段合法");
			assert!(filter.kind.is_none());
			assert!(filter.device_id.is_none());
			assert!(filter.from_ms.is_none());
			assert!(filter.to_ms.is_none());
		});

		with_dto(
			r#"{"kind":"image","device_id":"peer-a","from_ms":100,"to_ms":200}"#,
			|dto| {
				let filter = dto.filter().expect("合法过滤字段");
				assert_eq!(filter.kind, Some(cb_core::model::ItemKind::Image));
				assert_eq!(filter.device_id, Some("peer-a"));
				assert_eq!(filter.from_ms, Some(100));
				assert_eq!(filter.to_ms, Some(200));
			},
		);

		// 三个 kind 的 wire 名与 `ItemMeta.kind` 的 serde snake_case 一致。
		for (wire, expected) in [
			("text", cb_core::model::ItemKind::Text),
			("image", cb_core::model::ItemKind::Image),
			("file_list", cb_core::model::ItemKind::FileList),
		] {
			with_dto(&format!(r#"{{"kind":"{wire}"}}"#), |dto| {
				assert_eq!(
					dto.filter().expect("合法 kind").kind,
					Some(expected.clone()),
					"kind={wire}"
				);
			});
		}

		// 单点闭区间（from == to）合法。
		with_dto(r#"{"from_ms":5,"to_ms":5}"#, |dto| {
			assert!(dto.filter().is_ok(), "from_ms == to_ms 是合法的单点区间");
		});
	}

	/// F2（fail-closed）：非法取值必须是参数错误，**不静默忽略**——一次拼错的
	/// `kind` 悄悄退化成“全类型”会让外壳以为自己筛过了。
	#[test]
	fn history_filter_rejects_invalid_values() {
		let cases = [
			(r#"{"kind":"file"}"#, "kind"),
			(r#"{"kind":""}"#, "kind"),
			(r#"{"kind":"TEXT"}"#, "kind"),
			(r#"{"device_id":""}"#, "device_id"),
			(r#"{"from_ms":200,"to_ms":100}"#, "from_ms"),
		];
		for (json, expected) in cases {
			with_dto(json, |dto| {
				let error = dto
					.filter()
					.err()
					.unwrap_or_else(|| panic!("query json {json} 必须被拒绝"));
				let message = format!("{error:#}");
				assert!(
					message.contains(expected),
					"query json {json} 的错误必须点名 {expected}（实际: {message}）"
				);
			});
		}

		// 类型错误在 serde 阶段就失败（同样是 INVALID_MESSAGE，不是“忽略该字段”）。
		for json in [
			r#"{"kind":123}"#,
			r#"{"device_id":42}"#,
			r#"{"from_ms":"100"}"#,
			r#"{"to_ms":1.5}"#,
		] {
			assert!(
				serde_json::from_str::<HistoryQueryDto>(json).is_err(),
				"query json {json} 的类型错误必须让反序列化失败"
			);
		}
	}

	/// 恢复入参（F3）：三个目录缺一不可、`overwrite` 缺省 false。
	#[test]
	fn parse_restore_cfg_accepts_three_dirs_and_defaults_overwrite_false() {
		let cfg = parse_restore_cfg(
			r#"{"backup_dir":"C:/bak","data_dir":"C:/data","cache_dir":"C:/data/cache"}"#,
		)
		.expect("合法恢复入参");
		assert_eq!(cfg.backup_dir, PathBuf::from("C:/bak"));
		assert_eq!(cfg.data_dir, PathBuf::from("C:/data"));
		// 真实布局里 cache_dir 就在 data_dir 之下，必须允许。
		assert_eq!(cfg.cache_dir, PathBuf::from("C:/data/cache"));
		assert!(
			!cfg.overwrite,
			"overwrite 缺省必须是 false（危险动作要显式声明）"
		);

		let cfg = parse_restore_cfg(
			r#"{"backup_dir":"/bak","data_dir":"/data","cache_dir":"/cache","overwrite":true}"#,
		)
		.expect("合法恢复入参（overwrite=true）");
		assert!(cfg.overwrite);
	}

	/// 恢复入参 fail-closed（§4.11.2 #6）：这些路径会被用来 `rename`/替换目标目录，
	/// 空串 / 首尾空白 / 控制字符 / `..` 穿越 / 根路径一律拒绝。
	#[test]
	fn parse_restore_cfg_rejects_unsafe_paths() {
		let unsafes = [
			"",
			"   ",
			" /bak",
			"/bak ",
			"/ba\u{0}k",
			"../escape",
			"/bak/../escape",
			"/",
			".",
		];
		for value in unsafes {
			let json = serde_json::json!({
				"backup_dir": value,
				"data_dir": "/data",
				"cache_dir": "/cache",
			})
			.to_string();
			let Err(error) = parse_restore_cfg(&json) else {
				panic!("backup_dir={value:?} 必须被拒绝");
			};
			assert!(
				format!("{error:#}").contains("backup_dir"),
				"backup_dir={value:?} 的错误必须点名字段（实际: {error:#}）"
			);
		}

		// 自证灾难：备份目录 == 恢复目标，恢复会把备份自己 rename 走。
		let error =
			parse_restore_cfg(r#"{"backup_dir":"/same","data_dir":"/same","cache_dir":"/cache"}"#)
				.expect_err("backup_dir == data_dir 必须被拒绝");
		assert!(format!("{error:#}").contains("must not be the restore target"));
	}
}
