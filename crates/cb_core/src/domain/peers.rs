//! Trust state machine + persistent address book (`trusted_peers`, §4.3.5/§4.3.6).
//! Only this module writes the table; `Unknown` is "no row" and `Revoked` never
//! upgrades itself.

use rusqlite::{params, OptionalExtension, Transaction};

use crate::api::error::CoreError;
use crate::api::types::{PeerAddrs, PeerInfo, PeerPage, PeerPolicyPatch, PeerQuery, TrustState};
use crate::runtime::budget::{HISTORY_DEFAULT_LIMIT, HISTORY_MAX_LIMIT, MAX_CONTROL_DTO_BYTES};
use crate::util::time::now_ms as wall_now_ms;

const PEER_COLUMNS: &str = "endpoint_id, device_name, trust_state, share_to, accept_from, last_addrs_json, created_ms, updated_ms, last_seen_ms, revoked_ms";
const ADDRS_REFRESH_MS: i64 = 30_000;
const DIRECT_ADDRS_STALE_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_DIRECT_ADDRS: usize = 16;
const ENDPOINT_ID_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerRow {
	pub endpoint_id: String,
	pub device_name: String,
	pub trust_state: TrustState,
	pub share_to: bool,
	pub accept_from: bool,
	pub last_addrs: Option<PeerAddrs>,
	pub created_ms: i64,
	pub updated_ms: i64,
	pub last_seen_ms: Option<i64>,
	pub revoked_ms: Option<i64>,
}

impl PeerRow {
	/// Caller supplies `pending_sas` only for a live pending handshake
	/// (including an explicit `Revoked` re-pairing); regular `Revoked` passes `None`.
	pub fn to_peer_info(
		&self,
		online: bool,
		session_epoch: u64,
		pending_sas: Option<String>,
	) -> PeerInfo {
		PeerInfo {
			endpoint_id: self.endpoint_id.clone(),
			device_name: self.device_name.clone(),
			trust_state: self.trust_state,
			share_to: self.share_to,
			accept_from: self.accept_from,
			online,
			session_epoch,
			last_seen_ms: self.last_seen_ms,
			last_addrs: self.last_addrs.clone(),
			pending_sas,
		}
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerAuthOutcome {
	Trusted(PeerRow),
	PendingTrust(PeerRow),
	RevokedBlocked(PeerRow),
	RevokedRePairing(PeerRow),
}

/// Load one `trusted_peers` row, if present.
pub fn tx_get_peer(tx: &Transaction<'_>, endpoint_id: &str) -> Result<Option<PeerRow>, CoreError> {
	let sql = format!("SELECT {PEER_COLUMNS} FROM trusted_peers WHERE endpoint_id = ?1");
	let raw = tx
		.query_row(&sql, params![endpoint_id], map_raw_peer)
		.optional()
		.map_err(|error| db_error("load peer", error))?;
	raw.map(raw_to_peer).transpose()
}

/// List peers: `PendingTrust`, `Trusted`, `Revoked`; same state ordered by
/// `updated_ms DESC`, `endpoint_id ASC`.
pub fn tx_list_peers(tx: &Transaction<'_>, query: &PeerQuery) -> Result<Vec<PeerRow>, CoreError> {
	let mut rows = query_peer_rows(tx, query.include_revoked)?;
	sort_rows(&mut rows);
	Ok(rows)
}

/// One keyset page of peers, byte-budgeted like `list_history`.
pub fn tx_list_peers_page(
	tx: &Transaction<'_>,
	query: &PeerQuery,
	live_lookup: impl Fn(&str) -> (bool, u64, Option<String>),
) -> Result<PeerPage, CoreError> {
	let limit = query
		.limit
		.unwrap_or(HISTORY_DEFAULT_LIMIT)
		.clamp(1, HISTORY_MAX_LIMIT) as usize;
	let cursor = query
		.after_cursor
		.as_deref()
		.map(parse_cursor)
		.transpose()?;
	let mut rows = query_peer_rows(tx, query.include_revoked)?;
	sort_rows(&mut rows);
	let mut peers = Vec::new();
	let mut bytes = 0usize;
	let mut last_cursor = None;
	let mut truncated = false;
	for row in rows {
		if cursor
			.as_ref()
			.is_some_and(|cursor| !row_after_cursor(&row, cursor))
		{
			continue;
		}
		if peers.len() >= limit {
			truncated = true;
			break;
		}
		let (online, session_epoch, pending_sas) = live_lookup(&row.endpoint_id);
		let info = row.to_peer_info(online, session_epoch, pending_sas);
		let estimate = estimate_peer_bytes(&info);
		if !peers.is_empty() && bytes.saturating_add(estimate) > MAX_CONTROL_DTO_BYTES {
			truncated = true;
			break;
		}
		bytes = bytes.saturating_add(estimate);
		last_cursor = Some(cursor_of(&row));
		peers.push(info);
	}
	Ok(PeerPage {
		peers,
		next_cursor: if truncated { last_cursor } else { None },
	})
}

/// Record one authenticated handshake through the trust state machine.
/// `Revoked` stays `Revoked` in the DB even during an explicit re-pairing.
#[allow(clippy::too_many_arguments)]
pub fn tx_record_authenticated_peer(
	tx: &Transaction<'_>,
	endpoint_id: &str,
	device_name: &str,
	observed_addrs: Option<&PeerAddrs>,
	auto_trust_same_account: bool,
	allow_revoked_re_pair: bool,
	default_share_to: bool,
	default_accept_from: bool,
	now_ms: i64,
) -> Result<PeerAuthOutcome, CoreError> {
	validate_endpoint_id(endpoint_id)?;
	let Some(row) = tx_get_peer(tx, endpoint_id)? else {
		let trust_state = if auto_trust_same_account {
			TrustState::Trusted
		} else {
			TrustState::PendingTrust
		};
		let addrs = observed_addrs.map(sanitize_addrs);
		let addrs_json = addrs.as_ref().map(json_of).transpose()?;
		tx.execute(
			"INSERT INTO trusted_peers (endpoint_id, device_name, trust_state, share_to, accept_from, last_addrs_json, created_ms, updated_ms, last_seen_ms, revoked_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?7, NULL)",
			params![endpoint_id, device_name, trust_state.as_str(), flag(default_share_to), flag(default_accept_from), addrs_json, now_ms],
		)
		.map_err(|error| db_error("insert peer", error))?;
		let row = PeerRow {
			endpoint_id: endpoint_id.to_owned(),
			device_name: device_name.to_owned(),
			trust_state,
			share_to: default_share_to,
			accept_from: default_accept_from,
			last_addrs: addrs,
			created_ms: now_ms,
			updated_ms: now_ms,
			last_seen_ms: Some(now_ms),
			revoked_ms: None,
		};
		return Ok(if auto_trust_same_account {
			PeerAuthOutcome::Trusted(row)
		} else {
			PeerAuthOutcome::PendingTrust(row)
		});
	};
	match row.trust_state {
		TrustState::Revoked => {
			if allow_revoked_re_pair {
				Ok(PeerAuthOutcome::RevokedRePairing(row))
			} else {
				Ok(PeerAuthOutcome::RevokedBlocked(row))
			}
		}
		TrustState::PendingTrust if auto_trust_same_account => {
			let new_addrs = addr_update(row.last_addrs.as_ref(), observed_addrs, now_ms)?;
			let addrs_json = new_addrs.as_ref().map(json_of).transpose()?;
			tx.execute(
				"UPDATE trusted_peers SET trust_state = 'trusted', device_name = ?2, last_seen_ms = ?3, updated_ms = ?3, revoked_ms = NULL, last_addrs_json = COALESCE(?4, last_addrs_json) WHERE endpoint_id = ?1",
				params![endpoint_id, device_name, now_ms, addrs_json],
			)
			.map_err(|error| db_error("promote pending peer", error))?;
			Ok(PeerAuthOutcome::Trusted(PeerRow {
				device_name: device_name.to_owned(),
				trust_state: TrustState::Trusted,
				last_addrs: new_addrs.or(row.last_addrs),
				last_seen_ms: Some(now_ms),
				updated_ms: now_ms,
				revoked_ms: None,
				..row
			}))
		}
		_ => {
			let new_addrs = addr_update(row.last_addrs.as_ref(), observed_addrs, now_ms)?;
			let addrs_json = new_addrs.as_ref().map(json_of).transpose()?;
			tx.execute(
				"UPDATE trusted_peers SET device_name = ?2, last_seen_ms = ?3, last_addrs_json = COALESCE(?4, last_addrs_json) WHERE endpoint_id = ?1",
				params![endpoint_id, device_name, now_ms, addrs_json],
			)
			.map_err(|error| db_error("refresh authenticated peer", error))?;
			let state = row.trust_state;
			let row = PeerRow {
				device_name: device_name.to_owned(),
				last_addrs: new_addrs.or(row.last_addrs),
				last_seen_ms: Some(now_ms),
				..row
			};
			Ok(if state == TrustState::PendingTrust {
				PeerAuthOutcome::PendingTrust(row)
			} else {
				PeerAuthOutcome::Trusted(row)
			})
		}
	}
}

/// Promote a pending row (or an explicit `Revoked` re-pairing, or an in-memory
/// pending handshake with no row yet) to `Trusted` atomically.
pub fn tx_approve_peer(
	tx: &Transaction<'_>,
	endpoint_id: &str,
	device_name: &str,
	observed_addrs: Option<&PeerAddrs>,
	default_share_to: bool,
	default_accept_from: bool,
	now_ms: i64,
) -> Result<PeerRow, CoreError> {
	validate_endpoint_id(endpoint_id)?;
	let addrs = observed_addrs.map(sanitize_addrs);
	let addrs_json = addrs.as_ref().map(json_of).transpose()?;
	let Some(row) = tx_get_peer(tx, endpoint_id)? else {
		tx.execute(
			"INSERT INTO trusted_peers (endpoint_id, device_name, trust_state, share_to, accept_from, last_addrs_json, created_ms, updated_ms, last_seen_ms, revoked_ms) VALUES (?1, ?2, 'trusted', ?3, ?4, ?5, ?6, ?6, ?6, NULL)",
			params![endpoint_id, device_name, flag(default_share_to), flag(default_accept_from), addrs_json, now_ms],
		)
		.map_err(|error| db_error("insert approved peer", error))?;
		return Ok(PeerRow {
			endpoint_id: endpoint_id.to_owned(),
			device_name: device_name.to_owned(),
			trust_state: TrustState::Trusted,
			share_to: default_share_to,
			accept_from: default_accept_from,
			last_addrs: addrs,
			created_ms: now_ms,
			updated_ms: now_ms,
			last_seen_ms: Some(now_ms),
			revoked_ms: None,
		});
	};
	tx.execute(
		"UPDATE trusted_peers SET trust_state = 'trusted', device_name = ?2, last_addrs_json = COALESCE(?3, last_addrs_json), last_seen_ms = ?4, updated_ms = ?4, revoked_ms = NULL WHERE endpoint_id = ?1",
		params![endpoint_id, device_name, addrs_json, now_ms],
	)
	.map_err(|error| db_error("approve peer", error))?;
	Ok(PeerRow {
		device_name: device_name.to_owned(),
		trust_state: TrustState::Trusted,
		last_addrs: addrs.or(row.last_addrs),
		last_seen_ms: Some(now_ms),
		updated_ms: now_ms,
		revoked_ms: None,
		..row
	})
}

/// Mark a known peer `Revoked`, dropping address-book hints while keeping the
/// refusal fact. Unknown endpoint ids return `PeerNotTrusted`.
pub fn tx_revoke_peer(
	tx: &Transaction<'_>,
	endpoint_id: &str,
	now_ms: i64,
) -> Result<PeerRow, CoreError> {
	validate_endpoint_id(endpoint_id)?;
	let Some(row) = tx_get_peer(tx, endpoint_id)? else {
		return Err(CoreError::PeerNotTrusted {
			endpoint_id: endpoint_id.to_owned(),
		});
	};
	tx.execute(
		"UPDATE trusted_peers SET trust_state = 'revoked', last_addrs_json = NULL, revoked_ms = ?2, updated_ms = ?2 WHERE endpoint_id = ?1",
		params![endpoint_id, now_ms],
	)
	.map_err(|error| db_error("revoke peer", error))?;
	Ok(PeerRow {
		trust_state: TrustState::Revoked,
		last_addrs: None,
		revoked_ms: Some(now_ms),
		updated_ms: now_ms,
		..row
	})
}

/// Patch `share_to`/`accept_from`; `Revoked` peers reject policy changes.
pub fn tx_set_peer_policy(
	tx: &Transaction<'_>,
	endpoint_id: &str,
	patch: &PeerPolicyPatch,
	now_ms: i64,
) -> Result<PeerRow, CoreError> {
	validate_endpoint_id(endpoint_id)?;
	let Some(row) = tx_get_peer(tx, endpoint_id)? else {
		return Err(CoreError::PeerNotTrusted {
			endpoint_id: endpoint_id.to_owned(),
		});
	};
	if row.trust_state == TrustState::Revoked {
		return Err(CoreError::PeerRevoked {
			endpoint_id: endpoint_id.to_owned(),
		});
	}
	let share_to = patch.share_to.unwrap_or(row.share_to);
	let accept_from = patch.accept_from.unwrap_or(row.accept_from);
	tx.execute(
		"UPDATE trusted_peers SET share_to = ?2, accept_from = ?3, updated_ms = ?4 WHERE endpoint_id = ?1",
		params![endpoint_id, flag(share_to), flag(accept_from), now_ms],
	)
	.map_err(|error| db_error("patch peer policy", error))?;
	Ok(PeerRow {
		share_to,
		accept_from,
		updated_ms: now_ms,
		..row
	})
}

/// Trusted peers for reconnect: direct-address hints older than 7 days are
/// dropped, the relay URL is always kept.
pub fn tx_list_trusted_peers_for_reconnect(
	tx: &Transaction<'_>,
) -> Result<Vec<PeerRow>, CoreError> {
	let mut rows = query_peer_rows(tx, false)?;
	rows.retain(|row| row.trust_state == TrustState::Trusted);
	sort_rows(&mut rows);
	let now = wall_now_ms();
	for row in &mut rows {
		if let Some(addrs) = &mut row.last_addrs {
			if now.saturating_sub(addrs.observed_ms) > DIRECT_ADDRS_STALE_MS {
				addrs.direct_addrs.clear();
			}
		}
	}
	Ok(rows)
}

/// Throttled address refresh: write `last_addrs_json` only on address change
/// or when more than 30 s has passed since the last write.
pub fn tx_touch_peer_addrs(
	tx: &Transaction<'_>,
	endpoint_id: &str,
	device_name: Option<&str>,
	addrs: &PeerAddrs,
	now_ms: i64,
) -> Result<(), CoreError> {
	validate_endpoint_id(endpoint_id)?;
	let Some(row) = tx_get_peer(tx, endpoint_id)? else {
		return Ok(());
	};
	if row.trust_state == TrustState::Revoked {
		return Ok(());
	}
	let Some(updated) = addr_update(row.last_addrs.as_ref(), Some(addrs), now_ms)? else {
		return Ok(());
	};
	let addrs_json = json_of(&updated)?;
	let name = device_name.filter(|name| !name.is_empty());
	tx.execute(
		"UPDATE trusted_peers SET last_addrs_json = ?2, device_name = COALESCE(?3, device_name), last_seen_ms = ?4 WHERE endpoint_id = ?1",
		params![endpoint_id, addrs_json, name, now_ms],
	)
	.map_err(|error| db_error("touch peer addrs", error))?;
	Ok(())
}

// ---------------------------------------------------------------------------

struct RawPeer {
	endpoint_id: String,
	device_name: String,
	trust_state: String,
	share_to: i64,
	accept_from: i64,
	last_addrs_json: Option<String>,
	created_ms: i64,
	updated_ms: i64,
	last_seen_ms: Option<i64>,
	revoked_ms: Option<i64>,
}

fn map_raw_peer(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawPeer> {
	Ok(RawPeer {
		endpoint_id: row.get(0)?,
		device_name: row.get(1)?,
		trust_state: row.get(2)?,
		share_to: row.get(3)?,
		accept_from: row.get(4)?,
		last_addrs_json: row.get(5)?,
		created_ms: row.get(6)?,
		updated_ms: row.get(7)?,
		last_seen_ms: row.get(8)?,
		revoked_ms: row.get(9)?,
	})
}

fn raw_to_peer(raw: RawPeer) -> Result<PeerRow, CoreError> {
	let trust_state =
		TrustState::parse(&raw.trust_state).ok_or_else(|| CoreError::CorruptData {
			reason: format!(
				"trusted_peers.trust_state has an unknown value: {}",
				raw.trust_state
			),
		})?;
	Ok(PeerRow {
		endpoint_id: raw.endpoint_id,
		device_name: raw.device_name,
		trust_state,
		share_to: raw.share_to != 0,
		accept_from: raw.accept_from != 0,
		last_addrs: parse_addrs(raw.last_addrs_json),
		created_ms: raw.created_ms,
		updated_ms: raw.updated_ms,
		last_seen_ms: raw.last_seen_ms,
		revoked_ms: raw.revoked_ms,
	})
}

fn query_peer_rows(tx: &Transaction<'_>, include_revoked: bool) -> Result<Vec<PeerRow>, CoreError> {
	let filter = if include_revoked {
		""
	} else {
		" WHERE trust_state <> 'revoked'"
	};
	let sql = format!("SELECT {PEER_COLUMNS} FROM trusted_peers{filter}");
	let mut stmt = tx
		.prepare(&sql)
		.map_err(|error| db_error("prepare peer list", error))?;
	let rows = stmt
		.query_map([], map_raw_peer)
		.map_err(|error| db_error("query peers", error))?;
	let mut peers = Vec::new();
	for row in rows {
		let raw = row.map_err(|error| db_error("read peer row", error))?;
		peers.push(raw_to_peer(raw)?);
	}
	Ok(peers)
}

fn sort_rows(rows: &mut [PeerRow]) {
	rows.sort_by(|left, right| {
		trust_rank(left.trust_state)
			.cmp(&trust_rank(right.trust_state))
			.then_with(|| right.updated_ms.cmp(&left.updated_ms))
			.then_with(|| left.endpoint_id.cmp(&right.endpoint_id))
	});
}

fn trust_rank(state: TrustState) -> u8 {
	match state {
		TrustState::PendingTrust => 0,
		TrustState::Trusted => 1,
		TrustState::Revoked => 2,
	}
}

struct PeerCursor {
	rank: u8,
	updated_ms: i64,
	endpoint_id: String,
}

fn cursor_of(row: &PeerRow) -> String {
	format!(
		"{}:{}:{}",
		trust_rank(row.trust_state),
		row.updated_ms,
		row.endpoint_id
	)
}

fn parse_cursor(cursor: &str) -> Result<PeerCursor, CoreError> {
	let mut parts = cursor.splitn(3, ':');
	let rank = parts.next().and_then(|part| part.parse::<u8>().ok());
	let updated_ms = parts.next().and_then(|part| part.parse::<i64>().ok());
	let endpoint_id = parts.next().filter(|part| !part.is_empty());
	match (rank, updated_ms, endpoint_id) {
		(Some(rank), Some(updated_ms), Some(endpoint_id)) if rank <= 2 => Ok(PeerCursor {
			rank,
			updated_ms,
			endpoint_id: endpoint_id.to_owned(),
		}),
		_ => Err(CoreError::InvalidArgument {
			reason: "peer page cursor is malformed".to_owned(),
		}),
	}
}

fn row_after_cursor(row: &PeerRow, cursor: &PeerCursor) -> bool {
	let rank = trust_rank(row.trust_state);
	if rank != cursor.rank {
		return rank > cursor.rank;
	}
	if row.updated_ms != cursor.updated_ms {
		return row.updated_ms < cursor.updated_ms;
	}
	row.endpoint_id > cursor.endpoint_id
}

fn estimate_peer_bytes(info: &PeerInfo) -> usize {
	let mut bytes = 160 + info.endpoint_id.len() + info.device_name.len();
	if let Some(sas) = &info.pending_sas {
		bytes += sas.len();
	}
	if let Some(addrs) = &info.last_addrs {
		bytes += 32 + addrs.relay_url.as_ref().map_or(0, String::len);
		for addr in &addrs.direct_addrs {
			bytes += 16 + addr.len();
		}
	}
	bytes
}

fn addr_update(
	existing: Option<&PeerAddrs>,
	observed: Option<&PeerAddrs>,
	now_ms: i64,
) -> Result<Option<PeerAddrs>, CoreError> {
	let Some(observed) = observed else {
		return Ok(None);
	};
	let observed = sanitize_addrs(observed);
	if let Some(existing) = existing {
		let changed = existing.relay_url != observed.relay_url
			|| existing.direct_addrs != observed.direct_addrs;
		if !changed && now_ms.saturating_sub(existing.observed_ms) < ADDRS_REFRESH_MS {
			return Ok(None);
		}
	}
	Ok(Some(observed))
}

fn sanitize_addrs(addrs: &PeerAddrs) -> PeerAddrs {
	let mut direct_addrs = addrs.direct_addrs.clone();
	direct_addrs.truncate(MAX_DIRECT_ADDRS);
	PeerAddrs {
		relay_url: addrs.relay_url.clone(),
		direct_addrs,
		observed_ms: addrs.observed_ms,
	}
}

fn parse_addrs(raw: Option<String>) -> Option<PeerAddrs> {
	let parsed: PeerAddrs = serde_json::from_str(&raw?).ok()?;
	if parsed.direct_addrs.len() > MAX_DIRECT_ADDRS {
		return None;
	}
	Some(parsed)
}

fn json_of(addrs: &PeerAddrs) -> Result<String, CoreError> {
	serde_json::to_string(addrs).map_err(|error| CoreError::Internal {
		reason: format!("serialize peer addrs: {error}"),
	})
}

fn validate_endpoint_id(endpoint_id: &str) -> Result<(), CoreError> {
	let bytes = endpoint_id.as_bytes();
	let valid = bytes.len() == ENDPOINT_ID_LEN
		&& bytes
			.iter()
			.all(|byte| matches!(*byte, b'0'..=b'9' | b'a'..=b'f'));
	if valid {
		Ok(())
	} else {
		Err(CoreError::InvalidArgument {
			reason: "endpoint_id must be 64 lowercase hex characters".to_owned(),
		})
	}
}

fn flag(value: bool) -> i64 {
	i64::from(value)
}

fn db_error(context: &str, error: rusqlite::Error) -> CoreError {
	CoreError::Internal {
		reason: format!("state.db {context}: {error}"),
	}
}
