//! 设备与配对域 UniFFI 控制面 DTO（Core 文档 §4.5.4）。
//!
//! 每个类型与 `cb_core::api` 的同名类型字段一一对应；本模块只做映射，不复制
//! 任何判定逻辑。控制面 DTO 只承载文本与数值，严禁出现原始字节数组或
//! Base64 正文。

use cb_core::api::{
	PairImportOutcome as CorePairImportOutcome, PairImportState as CorePairImportState,
	PairTicket as CorePairTicket, PeerAddrs as CorePeerAddrs, PeerInfo as CorePeerInfo,
	PeerPage as CorePeerPage, PeerPolicyPatch as CorePeerPolicyPatch, PeerQuery as CorePeerQuery,
	SpaceInfo as CoreSpaceInfo, SyncPeerState as CoreSyncPeerState, TrustState as CoreTrustState,
};

pub mod events;

pub use self::events::{CoreEvent, CoreEventEnvelope};

macro_rules! conv {
	(id, $value:expr) => {
		$value.into()
	};
	(opt, $value:expr) => {
		$value.map(Into::into)
	};
	(vec, $value:expr) => {
		$value.into_iter().map(Into::into).collect()
	};
}

macro_rules! mirror_record {
	($core:ty => $ffi:ty { $($field:ident: $kind:ident),+ $(,)? }) => {
		impl From<$core> for $ffi {
			fn from(value: $core) -> Self {
				Self { $($field: conv!($kind, value.$field),)+ }
			}
		}
		impl From<$ffi> for $core {
			fn from(value: $ffi) -> Self {
				Self { $($field: conv!($kind, value.$field),)+ }
			}
		}
	};
}

macro_rules! mirror_enum {
	($core:ident => $ffi:ident { $($variant:ident),+ $(,)? }) => {
		impl From<$core> for $ffi {
			fn from(value: $core) -> Self {
				match value { $($core::$variant => $ffi::$variant,)+ }
			}
		}
		impl From<$ffi> for $core {
			fn from(value: $ffi) -> Self {
				match value { $($ffi::$variant => $core::$variant,)+ }
			}
		}
	};
}

/// 对端信任状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum TrustState {
	PendingTrust,
	Trusted,
	Revoked,
}

/// 对端地址簿提示（仅作连接提示，不作信任根）。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PeerAddrs {
	pub relay_url: Option<String>,
	pub direct_addrs: Vec<String>,
	pub observed_ms: i64,
}

/// 对端控制面投影：信任状态、共享标志、地址簿与仅内存的 pending SAS。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PeerInfo {
	pub endpoint_id: String,
	pub device_name: String,
	pub trust_state: TrustState,
	pub share_to: bool,
	pub accept_from: bool,
	pub online: bool,
	pub session_epoch: u64,
	pub last_seen_ms: Option<i64>,
	pub last_addrs: Option<PeerAddrs>,
	pub pending_sas: Option<String>,
}

/// `list_peers` 的 keyset 分页查询。
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct PeerQuery {
	pub include_revoked: bool,
	pub after_cursor: Option<String>,
	pub limit: Option<u32>,
}

/// `list_peers` 的一页结果。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PeerPage {
	pub peers: Vec<PeerInfo>,
	pub next_cursor: Option<String>,
}

/// `set_peer_policy` 的字段补丁。
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct PeerPolicyPatch {
	pub share_to: Option<bool>,
	pub accept_from: Option<bool>,
}

/// 签发的 `cb-pair://` 配对票据。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PairTicket {
	pub uri: String,
	pub endpoint_id: String,
	pub expires_ms: i64,
}

/// 导入配对票据后的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum PairImportState {
	Dialing,
	AlreadyTrusted,
	AlreadyPending,
	RePairingRevoked,
}

/// `import_pair_ticket` 的结果。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PairImportOutcome {
	pub endpoint_id: String,
	pub expires_ms: i64,
	pub state: PairImportState,
}

/// 单对端的 OpLog 同步状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SyncPeerState {
	Idle,
	Exchanging,
	Error,
}

/// 空间控制面投影。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SpaceInfo {
	pub space_id: String,
	pub name: String,
	pub space_epoch: u64,
	pub space_key_id_hex: String,
	pub created_ms: i64,
}

mirror_enum!(CoreTrustState => TrustState { PendingTrust, Trusted, Revoked });
mirror_enum!(CorePairImportState => PairImportState {
	Dialing,
	AlreadyTrusted,
	AlreadyPending,
	RePairingRevoked,
});
mirror_enum!(CoreSyncPeerState => SyncPeerState { Idle, Exchanging, Error });

mirror_record!(CorePeerAddrs => PeerAddrs {
	relay_url: opt,
	direct_addrs: vec,
	observed_ms: id,
});

mirror_record!(CorePeerInfo => PeerInfo {
	endpoint_id: id,
	device_name: id,
	trust_state: id,
	share_to: id,
	accept_from: id,
	online: id,
	session_epoch: id,
	last_seen_ms: id,
	last_addrs: opt,
	pending_sas: opt,
});

mirror_record!(CorePeerQuery => PeerQuery {
	include_revoked: id,
	after_cursor: opt,
	limit: opt,
});

mirror_record!(CorePeerPage => PeerPage {
	peers: vec,
	next_cursor: opt,
});

mirror_record!(CorePeerPolicyPatch => PeerPolicyPatch {
	share_to: opt,
	accept_from: opt,
});

mirror_record!(CorePairTicket => PairTicket {
	uri: id,
	endpoint_id: id,
	expires_ms: id,
});

mirror_record!(CorePairImportOutcome => PairImportOutcome {
	endpoint_id: id,
	expires_ms: id,
	state: id,
});

mirror_record!(CoreSpaceInfo => SpaceInfo {
	space_id: id,
	name: id,
	space_epoch: id,
	space_key_id_hex: id,
	created_ms: id,
});
