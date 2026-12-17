//! `cb/blob/1` data plane: session-authorised serving and verified lazy fetch
//! (§3.5.1–§3.5.4).

mod fetch;
mod serve;
pub(crate) mod task_fetch;

pub(crate) use fetch::fetch_clipboard_blob;

use std::sync::Weak;

use iroh::endpoint::{Connection, VarInt};
use iroh::protocol::{AcceptError, ProtocolHandler};

use super::session::CtrlSession;
use super::state::MeshShared;
use crate::net::protocol::opaque::compute_blob_session_proof;

pub(crate) struct BlobHandler {
	pub shared: Weak<MeshShared>,
}

impl std::fmt::Debug for BlobHandler {
	fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		formatter.write_str("BlobHandler")
	}
}

impl ProtocolHandler for BlobHandler {
	async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
		let Some(shared) = self.shared.upgrade() else {
			connection.close(VarInt::from_u32(0), b"");
			return Ok(());
		};
		if shared.is_shutdown() {
			connection.close(VarInt::from_u32(0), b"");
			return Ok(());
		}
		let tasks = shared.tasks.clone();
		drop(tasks.spawn(async move {
			serve::serve_blob(shared, connection).await;
		}));
		Ok(())
	}
}

pub(crate) fn local_proof(session: &CtrlSession) -> [u8; 32] {
	compute_blob_session_proof(
		&session.keys.blob_auth_key,
		session.keys.local_role_tag,
		&session.keys.low_id,
		&session.keys.high_id,
		&session.keys.client_nonce,
		&session.keys.server_nonce,
	)
}

pub(crate) fn remote_proof(session: &CtrlSession) -> [u8; 32] {
	compute_blob_session_proof(
		&session.keys.blob_auth_key,
		session.keys.remote_role_tag,
		&session.keys.low_id,
		&session.keys.high_id,
		&session.keys.client_nonce,
		&session.keys.server_nonce,
	)
}
