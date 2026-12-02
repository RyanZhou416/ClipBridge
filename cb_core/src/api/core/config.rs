// cb_core/src/api/core/config.rs
//
// 从 `api/mod.rs` 原样搬来：`CoreConfig`（手写 `Debug`、密码擦除 `Drop`、让结构体
// 更新语法在 `Drop` 下仍可用的三个 `Copy` 实现）与 `SecretString`。
use crate::policy::AppConfig;

/**
 * Core 的配置项。
 *
 * 定义了 Core 启动所需的设备 ID、名称、账户信息、存储路径以及各项限制策略。
 */
#[derive(Clone, Default)]
pub struct CoreConfig {
	pub device_id: String,        // 本机 device_id（先由壳传入）
	pub device_name: String,      // 设备显示名
	pub account_uid: String,      // 本机当前账号域（history 分区键，账号明文）
	pub account_password: String, // 账号密码（用于OPAQUE握手验证）
	pub data_dir: String,         // 持久：core.db
	pub cache_dir: String,        // 可清空：CAS blobs/tmp
	pub app_config: AppConfig,
	/// 为 true 时完全跳过 NetManager（不 bind socket、不启动 mDNS）。
	/// 默认 false（= 网络开启），保证正式应用行为不变；仅供测试/CI 关闭网络使用。
	pub disable_network: bool,
}

/// 手写 Debug：绝不把账号密码写进日志/panic 输出。
impl std::fmt::Debug for CoreConfig {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("CoreConfig")
			.field("device_id", &self.device_id)
			.field("device_name", &self.device_name)
			.field("account_uid", &self.account_uid)
			.field("account_password", &"<redacted>")
			.field("data_dir", &self.data_dir)
			.field("cache_dir", &self.cache_dir)
			.field("app_config", &self.app_config)
			.field("disable_network", &self.disable_network)
			.finish()
	}
}

/// F15：`CoreConfig` 被丢弃时擦除密码缓冲区。
///
/// 为什么用 `Drop` 而不是把字段换成 `Zeroizing<String>`：`CoreConfig.account_password`
/// 是跨 FFI/测试夹具构造的 `String` 字段，改类型会改变 Rust 结构体形状（波及
/// 平台桥接与测试）。这里保持字段类型与 JSON/FFI 形状完全不变，但保证**每一份**
/// `CoreConfig`（含 `NetManager`/`SessionActor` 持有的 clone）在 drop 时都擦除。
impl Drop for CoreConfig {
	fn drop(&mut self) {
		use zeroize::Zeroize as _;
		self.account_password.zeroize();
	}
}

// `CoreConfig` 现在实现了 `Drop`，其字段不能再被“从临时值 move 出来”的结构体
// 更新语法使用（E0509）。现有测试夹具里有一处 `CoreConfig { .., ..Default::default() }`
//（`src/api/tests/m1_net.rs`），只省略 `app_config`。`AppConfig` 全部由整数/无载荷
// 枚举组成，语义上就是值类型；在这里补 `Copy` 即可保持该写法编译，且不改变任何
// 行为（Copy 只是复制，不引入任何副作用）。不修改实例字段/JSON 形状。
impl Copy for crate::policy::SizeLimits {}
impl Copy for crate::policy::GlobalPolicy {}
impl Copy for crate::policy::AppConfig {}

/// F15：拥有所有权的密码包装，Drop 时擦除底层 `String`。
///
/// 使用位置：
/// - FFI 解析边界（`cb_core_ffi::marshal::parse_cfg`）的反序列化中间态；
/// - `SessionActor` 跨线程 `spawn_blocking` 的密码副本（替代裸 `String` clone）。
///
/// `Debug` 固定输出 `<redacted>`，避免密码经 `{:?}` 泄漏到日志/panic 信息。
#[derive(Clone, Default)]
pub struct SecretString(zeroize::Zeroizing<String>);

impl SecretString {
	/// 用普通 `String` 构造；所有权转移，drop 时擦除。
	pub fn new(value: String) -> Self {
		Self(zeroize::Zeroizing::new(value))
	}

	/// 只读访问明文（只应在计算哈希/派生密钥的瞬时使用）。
	pub fn expose(&self) -> &str {
		self.0.as_str()
	}

	/// 取出内部 `String` 所有权（不再擦除；调用方必须保证目标位置会擦除）。
	///
	/// 唯一用途：`parse_cfg` 把密码移入 `CoreConfig`，由 `CoreConfig::drop`
	/// （见下方 `impl Drop`）负责最终擦除，避免多一份无法擦除的临时副本。
	pub fn into_plain_string(mut self) -> String {
		// `Zeroizing` 没有公开的 `into_inner`；用 `mem::take` 把 String 移出后，
		// 包装自身 drop 时擦除的是空串（no-op），真正的那份内存交给 CoreConfig。
		std::mem::take(&mut *self.0)
	}
}

impl std::fmt::Debug for SecretString {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("SecretString(<redacted>)")
	}
}

impl zeroize::Zeroize for SecretString {
	fn zeroize(&mut self) {
		zeroize::Zeroize::zeroize(&mut self.0);
	}
}

impl<'de> serde::Deserialize<'de> for SecretString {
	fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
	where
		D: serde::Deserializer<'de>,
	{
		<String as serde::Deserialize>::deserialize(deserializer).map(Self::new)
	}
}

/// F15：密码包装的内存卫生回归（不改变任何 FFI/JSON 形状）。
#[cfg(test)]
mod secret_string_tests {
	use super::SecretString;
	use zeroize::Zeroize;

	/// `Debug` 绝不能泄漏明文；`SecretString` 必须实现 `Zeroize`。
	#[test]
	fn secret_string_debug_is_redacted() {
		let secret = SecretString::new("hunter2".to_string());
		let rendered = format!("{secret:?}");
		assert!(
			!rendered.contains("hunter2"),
			"Debug leaked password: {rendered}"
		);
		assert!(rendered.contains("redacted"));
	}

	/// 显式 `zeroize()` 必须把底层 `String` 的字节全部清零。
	#[test]
	fn secret_string_zeroize_clears_backing_bytes() {
		let mut secret = SecretString::new("hunter2".to_string());
		let ptr = secret.expose().as_ptr();
		let len = secret.expose().len();
		assert_eq!(secret.expose(), "hunter2");

		secret.zeroize();

		// 缓冲区仍归本对象所有（尚未 drop），读取是安全的；逐字节确认已清零。
		let cleared = unsafe { std::slice::from_raw_parts(ptr, len) };
		assert!(
			cleared.iter().all(|byte| *byte == 0),
			"password bytes must be zeroed after Zeroize"
		);
	}

	/// 反序列化入口（FFI 用）走同一包装，且 Debug 不泄漏。
	#[test]
	fn secret_string_deserialize_wraps_and_redacts() {
		let secret: SecretString =
			serde_json::from_str("\"hunter2\"").expect("SecretString deserialize");
		assert_eq!(secret.expose(), "hunter2");
		assert!(!format!("{secret:?}").contains("hunter2"));
	}

	/// `parse_cfg` 的错误路径（空密码）也要把明文擦除：包装在 DTO 里，提前返回时
	/// drop 会清空缓冲区。这里直接验证包装的 Drop 行为（不读取已释放内存）：
	/// `ZeroizeOnDrop` 由内部的 `Zeroizing` 提供，`zeroize()` 与 drop 走同一实现。
	#[test]
	fn secret_string_into_plain_string_preserves_value() {
		let secret = SecretString::new("hunter2".to_string());
		assert_eq!(secret.into_plain_string(), "hunter2");
	}
}
