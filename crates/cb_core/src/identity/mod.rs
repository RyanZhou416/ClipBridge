//! 三层身份与密码学模块（核心文档 §4.3）。
//!
//! - [`account`]：`account_uid`/口令规范化、创建期口令门槛、Argon2id `AccountRootKey`。
//! - [`device`]：每 Profile 的 Ed25519 `DeviceKey` 与 64 字符小写 hex `endpoint_id`。
//! - [`recovery`]：160-bit Crockford Base32 恢复密钥与其 X25519 密钥对。
//! - [`space`]：随机 `SpaceKey`、`space_key_id` 与账号/恢复双包裹。
//!
//! 安全边界声明（§4.3.1）：本地 `state.db` 中的 `clipboard_items`、
//! `item_representations`、Blob CAS 与任务表是**明文**的，便利本机性能与崩溃恢复；
//! 本地静态机密性依赖操作系统磁盘加密与 Profile 目录权限。`SpaceKey`/
//! `AccountRootKey` 保护的是 OpLog 载荷、密钥包裹与未来云端上传；不得宣称它们
//! 加密了所有本地数据。
//!
//! 实现约束：随机数一律使用 OS CSPRNG（`crate::util::rng` 或 `rand::rngs::OsRng`）；
//! 哈希、密钥派生与 hex 编解码只经 `crate::util::hash`；密钥材料只保存在
//! `zeroize` 保护的类型中，且不出现在 `Debug` 输出、错误文案或日志里。

pub mod account;
pub mod device;
pub mod recovery;
pub mod space;

pub use self::account::AccountRootKey;
pub use self::device::DeviceIdentity;
pub use self::recovery::RecoveryKeypair;
pub use self::space::SpaceKey;
