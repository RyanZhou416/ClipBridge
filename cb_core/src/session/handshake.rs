// cb_core/src/session/handshake.rs
//
// 机械拆分（纯移动，零行为变更）：本文件从原 `session/actor.rs` 搬来握手相关实现 ——
// Hello/HelloAck 校验、OPAQUE 登录/响应/确认、TOFU 指纹固定，以及 §4.4.10 的
// **预认证预算**（`PreAuthDeadline`：PreAuth → Authenticating 共享同一个 deadline，
// PAKE 排队时间也计入）。主循环与状态迁移在 `actor.rs`。

use super::imports::*;

pub(crate) use super::actor::SessionActor;

/// OPAQUE 登录消息的二进制编码（postcard + serde）。
///
/// 历史：早期用 bincode 1.3 的 `serialize`/`deserialize`。bincode 项目已永久停止开发
/// （RUSTSEC-2025-0141 覆盖所有版本，2.0.1 同样触发；3.0.0 是只含一行 compile_error!
/// 的"墓碑版本"），因此整体换成仍活跃维护、同样紧凑的 postcard。
///
/// **线格式与 bincode 1.x 不兼容**：这是有意的产品决定 —— 不保留与老对端的互通，
/// 双方必须运行同一协议版本。将来若需兼容旧版本，必须引入显式的协议版本协商。
pub(crate) fn opaque_encode<T: serde::Serialize>(value: &T) -> Result<Vec<u8>> {
	postcard_encode(value)
}

pub(crate) fn opaque_decode<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T> {
	postcard_decode(bytes)
}

/// 预认证握手的硬截止时间（默认 10 s）。
///
/// F4.2：未进入 Online 的会话必须在固定时间内结束。普通心跳只看
/// `last_active_at`，而认证前的 `Ping` 是白名单消息、会刷新活动时间，因此
/// 恶意对端可以靠 Ping 永远停在 Handshaking。预认证时钟只从
/// [`SessionActor::auth_started_at`] 起算，任何帧（包括 Ping）都不能延长。
pub(crate) const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// 环境变量：覆盖预认证握手截止时间（秒）。
pub(crate) const HANDSHAKE_TIMEOUT_ENV: &str = "CB_HANDSHAKE_TIMEOUT_SECS";

/// 允许的预认证超时范围（秒）：过小会误杀慢速 WAN 上的正常 OPAQUE 握手，
/// 过大则失去资源保护意义（审计要求 10 s 量级）。
pub(crate) const HANDSHAKE_TIMEOUT_MIN_SECS: u64 = 1;

pub(crate) const HANDSHAKE_TIMEOUT_MAX_SECS: u64 = 300;

/// 解析 `CB_HANDSHAKE_TIMEOUT_SECS`（纯函数，便于单测）。
///
/// 未设置 / 空串 / 非法值 / 0 → 返回 `default`；合法值夹到
/// `[1, 300]` 秒。与 `CB_QUIC_WORKERS` 的处理风格一致：配置错了不能默默
/// 变成一个危险值，也不能让进程启动失败。
pub(crate) fn resolve_handshake_timeout(raw: Option<&str>, default: Duration) -> Duration {
	let Some(raw) = raw else {
		return default;
	};
	let trimmed = raw.trim();
	if trimmed.is_empty() {
		return default;
	}
	match trimmed.parse::<u64>() {
		Ok(0) | Err(_) => default,
		Ok(secs) => {
			Duration::from_secs(secs.clamp(HANDSHAKE_TIMEOUT_MIN_SECS, HANDSHAKE_TIMEOUT_MAX_SECS))
		}
	}
}

pub(crate) fn handshake_timeout_from_env() -> Duration {
	let raw = std::env::var(HANDSHAKE_TIMEOUT_ENV).ok();
	resolve_handshake_timeout(raw.as_deref(), DEFAULT_HANDSHAKE_TIMEOUT)
}

/// 预认证截止时间的决策结果（纯函数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreAuthDeadline {
	/// 已 Online：预认证时钟不再适用，由普通空闲超时策略接管。
	Online,
	/// 仍在预认证宽限内。
	Alive,
	/// 预认证超时，必须终止会话。
	Expired,
}

/// 纯函数：预认证截止时间判定。
///
/// 关键安全性质：`last_activity_ms` **故意不参与**判定。认证前 `Ping`/`Pong`
/// 是白名单消息，会刷新 actor 的 `last_active_at`；若这里使用活动时间，恶意
/// 对端只需每 2 s 发一个 Ping 就能无限期停在 Handshaking（F4.2）。
/// 只有 `auth_started_ms`（创建会话时固定）与 `timeout_ms` 决定是否超时。
///
/// 参数保留 `last_activity_ms` 是为了把“它被忽略”这件事写进签名与测试：
/// 即使调用方传入刚刚刷新的活动时间，结果也只由预认证时钟决定。
pub(crate) fn pre_auth_deadline_decision(
	now_ms: i64,
	auth_started_ms: i64,
	_last_activity_ms: i64,
	timeout_ms: i64,
	online: bool,
) -> PreAuthDeadline {
	if online {
		return PreAuthDeadline::Online;
	}
	if now_ms.saturating_sub(auth_started_ms) > timeout_ms {
		PreAuthDeadline::Expired
	} else {
		PreAuthDeadline::Alive
	}
}

/// 认证前（尚未进入 Online）允许处理的消息白名单。
///
/// 只放行握手、OPAQUE、心跳与会话控制消息；业务消息（内容读写、元数据、删除等）
/// 必须等 OPAQUE 完成且设备指纹校验通过后才能处理。
///
/// 注意：`AuthOk` / `AuthFail` 是 OPAQUE 的最后一步（客户端收到 `AuthOk` 才转为
/// Online），`Pong` 是对白名单中 `Ping` 的应答，三者同样属于协议控制消息。
pub(crate) fn ctrl_is_pre_auth_allowed(msg: &CtrlMsg) -> bool {
	matches!(
		msg,
		CtrlMsg::Hello { .. }
			| CtrlMsg::HelloAck { .. }
			| CtrlMsg::OpaqueStart { .. }
			| CtrlMsg::OpaqueResponse { .. }
			| CtrlMsg::OpaqueFinish { .. }
			| CtrlMsg::AuthOk { .. }
			| CtrlMsg::AuthFail { .. }
			| CtrlMsg::Ping { .. }
			| CtrlMsg::Pong { .. }
			| CtrlMsg::Error { .. }
			| CtrlMsg::Close { .. }
	)
}

/// 消息类型名，仅用于拒绝日志与错误信息。
///
/// 这里是穷举 match：以后新增 `CtrlMsg` 变体必须在此命名，从而提醒实现者
/// 判断它是否应加入认证前白名单。
pub(crate) fn ctrl_msg_kind(msg: &CtrlMsg) -> &'static str {
	match msg {
		CtrlMsg::Hello { .. } => "Hello",
		CtrlMsg::HelloAck { .. } => "HelloAck",
		CtrlMsg::AuthFail { .. } => "AuthFail",
		CtrlMsg::OpaqueStart { .. } => "OpaqueStart",
		CtrlMsg::OpaqueResponse { .. } => "OpaqueResponse",
		CtrlMsg::OpaqueFinish { .. } => "OpaqueFinish",
		CtrlMsg::AuthOk { .. } => "AuthOk",
		CtrlMsg::Ping { .. } => "Ping",
		CtrlMsg::Pong { .. } => "Pong",
		CtrlMsg::ItemMeta { .. } => "ItemMeta",
		CtrlMsg::ItemDelete { .. } => "ItemDelete",
		CtrlMsg::Error { .. } => "Error",
		CtrlMsg::Close { .. } => "Close",
		CtrlMsg::ContentGet { .. } => "ContentGet",
		CtrlMsg::ContentBegin { .. } => "ContentBegin",
		CtrlMsg::ContentEnd { .. } => "ContentEnd",
		CtrlMsg::ContentCancel { .. } => "ContentCancel",
		CtrlMsg::ContentDenied { .. } => "ContentDenied",
	}
}

/// 握手阶段闸门：只有处于 `expected` 阶段才允许推进。
///
/// 线格式上 OPAQUE 消息是独立的控制帧，对端（或中间人）可以重复/乱序发送。
/// 例如在 `OpaqueStart` 阶段直接发 `OpaqueFinish` 会让 finish 拿 `None` 的
/// server state（只报 Missing server state），但 duplicate OpaqueStart
/// 会覆盖已生成的 server state，等于让对端重置认证状态机。这里统一在入口拒绝。
pub(crate) fn ensure_handshake_step(
	state: &SessionState,
	expected: &HandshakeStep,
	what: &str,
) -> Result<()> {
	if matches!(state, SessionState::Handshaking(step) if step == expected) {
		return Ok(());
	}
	anyhow::bail!(
		"Protocol error: {what} not allowed in state {state:?} (expected Handshaking({expected:?}))"
	)
}

/// 客户端 `AuthOk` 只允许在 OPAQUE 客户端 login 完成之后接受。
///
/// `handle_opaque_response` 成功后会进入 `Handshaking(WaitingAuthOk)`；任何更早
/// 的状态（WaitingForHelloAck / OpaqueResponse / ...）收到 `AuthOk` 都说明对端
/// 跳过了 OPAQUE 认证，此时绝不能进入 Online，更不能写 `trusted_peers`。
pub(crate) fn ensure_auth_ok_after_opaque(state: &SessionState) -> Result<()> {
	if *state == SessionState::Handshaking(HandshakeStep::WaitingAuthOk) {
		return Ok(());
	}
	anyhow::bail!(
		"Protocol error: AuthOk before OPAQUE login completed (state={state:?}); refusing to pin or go online"
	)
}

/// `HelloAck.server_device_id` 必须等于拨号目标（`expected_peer_id`，若已知）。
///
/// 否则恶意服务端可以先回 HelloAck 抢注任意设备 ID，再完成 OPAQUE/TOFU，
/// 让本机把指纹永久固定到错误 ID 上（ID squatting）。
pub(crate) fn validate_hello_ack_device(
	expected_peer_id: Option<&str>,
	advertised: &str,
) -> Result<()> {
	if let Some(expected) = expected_peer_id {
		if expected != advertised {
			anyhow::bail!(
				"Protocol error: HelloAck server_device_id mismatch: dialed={expected}, advertised={advertised}"
			);
		}
	}
	Ok(())
}

/// S1（P0）：服务端 `Hello` 里 `device_id` 的拒绝原因；`None` = 可接受。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HelloDeviceIdProblem {
	/// 空串 / 纯空白：没有任何身份可言。
	Empty,
	/// 自称本机 id（冒充本机）。
	ImpersonatesLocal,
	/// 形态非法：超长、不可打印字符、路径分隔符或 `:`、首尾带空白（仿冒近似 id）。
	Malformed,
}

impl HelloDeviceIdProblem {
	/// 稳定的短原因串：只写进日志/错误，**绝不**拼接对端可控的原始 id。
	pub(crate) const fn as_str(self) -> &'static str {
		match self {
			Self::Empty => "empty_device_id",
			Self::ImpersonatesLocal => "impersonates_local_device",
			Self::Malformed => "malformed_device_id",
		}
	}
}

/// S1（P0）：服务端 `Hello` 的 `device_id` 是否可接受（纯函数，便于单测）。
///
/// 为什么必须在这里拦（不能只靠 TOFU / `ItemDelete` 的属主判定）：
/// 1. 服务端没有拨号目标，`PeerIdentity::with_expected(None)` 让
///    [`validate_hello_ack_device`] 对任何自称 id 都放行（它只比对"拨号目标 ==
///    自称 id"，服务端没有目标）；
/// 2. 随后 OPAQUE + TOFU `FirstPin` 会把这个自称 id **连同攻击者指纹**写进
///    `trusted_peers`，等于把本机身份永久固定到攻击者的证书上；
/// 3. `ItemDelete` 的属主判定是纯相等（`super::meta::item_delete_owner_allowed`），
///    而本机条目落库时的 `owner_device_id` 就是本机 id —— 于是攻击者只要在 Hello
///    里自称本机 id，就能远程软删本机条目并删掉 blob。
///
/// 同账号下的空 id / 非法 id 也一并拒绝：它们会被写进 `trusted_peers`、日志与
/// 事件，既污染诊断输出，也让"谁是本机"的语义出现歧义。
pub(crate) fn hello_device_id_problem(
	local_device_id: &str,
	advertised_device_id: &str,
) -> Option<HelloDeviceIdProblem> {
	if advertised_device_id.trim().is_empty() {
		return Some(HelloDeviceIdProblem::Empty);
	}
	// 冒充本机优先于形态校验：本机 id 恰好"形态非法"（配置错误）时也要报出
	// 真正的攻击面，而不是被 Malformed 掩盖。
	if advertised_device_id == local_device_id {
		return Some(HelloDeviceIdProblem::ImpersonatesLocal);
	}
	if !hello_device_id_is_well_formed(advertised_device_id) {
		return Some(HelloDeviceIdProblem::Malformed);
	}
	None
}

/// `device_id` 的形态白名单：非空、≤ `crate::proto::limits::MAX_HELLO_DEVICE_ID_BYTES`、
/// 可打印 ASCII、不含路径分隔符与 `:`、首尾无空白。
///
/// 与入站元数据的 `source_device_id`（`store::is_safe_meta_id`）同一套策略：
/// 这个字符串会进 `trusted_peers`、日志与事件，不能带控制字符或路径语义；
/// 首尾空白单独拒绝，避免 `" local-dev"` 这类"看起来就是本机"的近似 id。
fn hello_device_id_is_well_formed(value: &str) -> bool {
	value.len() <= crate::proto::limits::MAX_HELLO_DEVICE_ID_BYTES
		&& value.trim() == value
		&& value
			.bytes()
			.all(|b| (0x20..=0x7E).contains(&b) && !matches!(b, b'/' | b'\\' | b':'))
}

/// F4（体验债）：`Hello`/`HelloAck` 里的 `device_name` 白名单（纯函数，便于单测）。
///
/// 这是**纯展示**字段（设备页显示对端名称、`PEER_ONLINE.name`），因此策略与
/// `device_id` 不同：**非法就丢弃（`None`），不拒绝握手** —— 一个奇怪的名字
/// 不该让两台正常设备连不上。但"丢弃"必须是完整的：
///
/// - `None`/空串/纯空白 → `None`（外壳按"未知设备"兜底）；
/// - 超过 [`crate::proto::limits::MAX_HELLO_DEVICE_NAME_BYTES`] → `None`
///   （**不截断**：截断会把恶意长名伪装成合法短名）；
/// - 含控制字符（含 `\u{7}`、ANSI 转义、换行）→ `None`
///   （这些会伪造日志行、污染 UI 文本）；
/// - 首尾空白 → 去掉后为空则 `None`，非空则返回**去掉空白后的**副本。
///
/// 不做 `to_ascii`/大小写归一：设备名是用户自己的语言（中文/emoji 都是合法字节），
/// 按 UTF-8 字符边界判断即可。
pub(crate) fn sanitize_hello_device_name(raw: Option<&str>) -> Option<String> {
	let trimmed = raw?.trim();
	if trimmed.is_empty()
		|| trimmed.len() > crate::proto::limits::MAX_HELLO_DEVICE_NAME_BYTES
		|| trimmed.chars().any(char::is_control)
	{
		return None;
	}
	Some(trimmed.to_string())
}

/// 握手期间的对端设备 ID 暂存区。
///
/// `Hello`/`HelloAck` 里的 `device_id` 在 OPAQUE + TOFU 完成前**不可信**：
/// - 恶意服务端可以先回 `AuthOk`/伪造 `HelloAck` 抢注 ID；
/// - TOFU 需要该 ID，但校验通过前不能写进 `SessionHandle::peer_id`，
///   否则外壳/连接池会把未认证身份当成已认证对端。
#[derive(Debug, Default)]
pub(crate) struct PeerIdentity {
	/// 拨号目标（客户端）；服务端为 None。
	pub(crate) expected: Option<String>,
	/// Hello/HelloAck 通告、尚未认证的 ID。
	pub(crate) pending: Option<String>,
	/// OPAQUE + TOFU 都成功后才会被写入，并同步到 `SessionHandle::peer_id`。
	pub(crate) committed: Option<String>,
}

impl PeerIdentity {
	pub(crate) fn with_expected(expected: Option<String>) -> Self {
		Self {
			expected,
			..Self::default()
		}
	}

	pub(crate) fn expected(&self) -> Option<&str> {
		self.expected.as_deref()
	}

	pub(crate) fn pending(&self) -> Option<&str> {
		self.pending.as_deref()
	}

	pub(crate) fn committed(&self) -> Option<&str> {
		self.committed.as_deref()
	}

	/// 供日志使用的显示 ID：已认证优先，未认证时回退到 pending。
	pub(crate) fn display(&self) -> Option<&str> {
		self.committed.as_deref().or(self.pending.as_deref())
	}

	/// 记录 Hello/HelloAck 中的 device id，但**不**对外发布。
	pub(crate) fn note_pending(&mut self, device_id: String) -> Result<()> {
		validate_hello_ack_device(self.expected(), &device_id)?;
		self.pending = Some(device_id);
		Ok(())
	}

	/// OPAQUE + TOFU 都成功后调用：把待验证身份升级为已认证身份。
	pub(crate) fn commit(&mut self) -> Result<String> {
		let device_id = self
			.pending
			.take()
			.context("Protocol error: no pending peer device id to commit")?;
		self.committed = Some(device_id.clone());
		Ok(device_id)
	}
}

/// 客户端 `AuthOk` 的收尾顺序：先要求 OPAQUE 已完成，再 TOFU 校验，最后才
/// 提交对端身份。任何一步失败都会终止会话，不会进入 Online，也不会把未认证
/// 的 device id 发布给外壳。
pub(crate) async fn finish_client_auth_ok<F, Fut>(
	state: &SessionState,
	peer: &mut PeerIdentity,
	run_tofu: F,
) -> Result<String>
where
	F: FnOnce(&str) -> Fut,
	Fut: std::future::Future<Output = Result<()>>,
{
	ensure_auth_ok_after_opaque(state)?;
	let device_id = peer
		.pending()
		.context("Protocol error: AuthOk before Hello/HelloAck recorded a peer device id")?
		.to_string();
	run_tofu(&device_id).await?;
	peer.commit()
}

/// TOFU 指纹校验/首次固定（走 `core.db` 单写者执行体的命令面）。
///
/// **安全关键，绝不上只读池**：TOFU pin 是"是否信任这个对端"的唯一判据，必须看到
/// 最新已提交的 `trusted_peers` 行，并在首次配对时把它写回。自己 `Store::open`
/// 两次来做校验是不可行的——那会是同一个库的第二、第三条写连接，既破坏单写者
/// 假设，也让"读-比对-写"不是同一个临界区。
///
/// 因此整段逻辑在 `cb-store` 线程的 `StoreCmd::TofuPin` 里一次完成（读+写同一
/// 临界区），调用方只等 `oneshot` 回复：
/// - `TofuOutcome::Matched` → `Ok(())`；
/// - `TofuOutcome::FirstPin` → `Ok(())`（首次固定已落库）；
/// - `TofuOutcome::Mismatch { saved }` → `TLS_PIN_MISMATCH`（绝不覆盖已固定的身份）。
pub(crate) async fn tofu_check_and_pin(
	store: &crate::planes::store::StoreHandle,
	account_uid: String,
	device_id: String,
	fingerprint: String,
) -> Result<()> {
	let store = store.clone();
	let to_pin_fp = fingerprint.clone();
	tokio::task::spawn_blocking(move || -> Result<()> {
		// `tofu_pin` 内部用 `blocking_send` + `blocking_recv`，因此必须在
		// `spawn_blocking` 里调用（本函数历来就在阻塞池里执行）。
		match store.tofu_pin(account_uid, device_id.clone(), to_pin_fp)? {
			crate::planes::store::TofuOutcome::Matched => Ok(()),
			crate::planes::store::TofuOutcome::FirstPin => {
				println!("[Session] TOFU pinned device {device_id} with fp {fingerprint}");
				Ok(())
			}
			crate::planes::store::TofuOutcome::Mismatch { saved } => {
				anyhow::bail!("TLS_PIN_MISMATCH: saved={saved}, got={fingerprint}")
			}
		}
	})
	.await?
}

mod hello;
mod opaque;
mod tofu;

#[cfg(test)]
mod opaque_wire_tests;

#[cfg(test)]
mod auth_gate_tests;

/// §4.4.10 预认证预算：**PreAuth → Authenticating 共用同一个 deadline**。
///
/// 关键点：
///   1. 预算从会话创建（PreAuth）起算，进入 `Authenticating`（OPAQUE 各阶段）**不重置**；
///      `pre_auth_deadline_decision` 的签名里根本没有"当前握手步骤"入参，这在结构上
///      就保证了"换一步 = 重新计时"不可能发生 —— 本测试把这个约束固化下来。
///   2. PAKE 排队时间**计入**：OPAQUE 的 Argon2id 走 `spawn_blocking`，排队 + 计算
///      期间挂钟照走；只要能等到超时窗口之后，就一定是 `Expired`。
///   3. 认证前的 `Ping` 会刷新 `last_active_at`，但它**不能**延长预算（传进去也被忽略）。
#[cfg(test)]
mod pre_auth_budget_tests;
