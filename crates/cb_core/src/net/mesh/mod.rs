//! 全局唯一 `MeshManager`（核心文档 §3.2.6）：iroh Endpoint + 双 ALPN Router、
//! 配对票据、信任准入与 `cb/blob/1` 数据面入口。

mod blob_channel;
mod ctrl_session;
mod handshake;
mod manager;
mod peer_ops;
mod runtime;
mod session;
mod state;
mod sync_session;
mod task_session;

pub use manager::MeshManager;

use std::sync::Arc;

use crate::api::error::CoreError;
use crate::api::events::{CoreEvent, LogLevel};
use crate::api::types::PairTicket;
use crate::identity::space::SpaceKey;
use crate::net::protocol::opaque::OpaqueMaterial;
use crate::policy::types::{NetworkPolicy, ProfilePolicy};
use crate::sync::engine::{SpaceConvergeOutcome, SpaceOfferInput};

/// Host-side hooks for the MeshManager (implemented over `Weak<Core>`).
pub trait MeshCallbacks: Send + Sync + 'static {
	fn emit_event(&self, event: CoreEvent);
	fn emit_log(&self, level: LogLevel, module: &str, message: &str);
	fn current_policy(&self) -> ProfilePolicy;
	fn current_space_key(&self, space_id: &str) -> Result<SpaceKey, CoreError>;
	fn adopt_space_key(&self, space_id: &str, new_key: SpaceKey);
	fn converge_space_key_in_tx(
		&self,
		tx: &rusqlite::Transaction<'_>,
		offer: &SpaceOfferInput,
		now_ms: i64,
	) -> Result<SpaceConvergeOutcome, CoreError>;
	#[allow(clippy::too_many_arguments)]
	fn sign_pair_ticket(
		&self,
		direct_addrs: Vec<String>,
		relay_urls: Vec<String>,
		ttl_seconds: Option<u32>,
		now_ms: i64,
		allow_http_relay: bool,
	) -> Result<(PairTicket, [u8; 32]), CoreError>;
	fn account_key_epoch(&self) -> u64;
	fn canonical_account_uid(&self) -> &str;
	fn device_name(&self) -> &str;
	fn is_shutting_down(&self) -> bool;
}

/// Inputs used to bind the single iroh Endpoint for one Profile.
pub struct MeshStartConfig {
	pub endpoint_id_hex: String,
	pub device_seed: zeroize::Zeroizing<[u8; 32]>,
	pub opaque_material: Arc<OpaqueMaterial>,
	pub network_policy: NetworkPolicy,
	pub allow_http_relay: bool,
}

/// Live per-peer view used to compose `PeerInfo` and presence UI.
#[derive(Debug, Clone, Default)]
pub struct LivePeerSnapshot {
	pub online: bool,
	pub session_epoch: u64,
	pub pending_sas: Option<String>,
}
