//! `cb-pair://` 配对票据的签发、离线验签与两阶段防重放（主文档 §3.2.4）。

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ciborium::Value;

use crate::api::error::CoreError;
use crate::api::PairTicket;
use crate::identity::device::DeviceIdentity;
use crate::net::protocol::close_code;
use crate::net::protocol::wire::{decode_strict_cbor, encode_canonical_cbor};
use crate::runtime::budget::{
	PAIR_TICKET_CLOCK_SKEW_MS, PAIR_TICKET_DEFAULT_TTL_SECS, PAIR_TICKET_MAX_ACTIVE,
	PAIR_TICKET_MAX_CBOR_BYTES, PAIR_TICKET_MAX_TTL_SECS, PAIR_TICKET_MAX_URI_CHARS,
	PAIR_TICKET_MIN_TTL_SECS,
};
use crate::util::hash::bytes_to_hex;
use crate::util::rng;

/// 票据 URI 前缀。
pub const PAIR_TICKET_URI_PREFIX: &str = "cb-pair://";

const PAIR_TICKET_VERSION: u8 = 1;
const PAIR_TICKET_SIGN_DOMAIN: &[u8] = b"cb-pair-ticket";
const MAX_DIRECT_ADDRS: usize = 8;
const MAX_RELAY_URLS: usize = 4;
const MAX_RELAY_URL_BYTES: usize = 512;
const MAX_TTL_MS: i64 = PAIR_TICKET_MAX_TTL_SECS as i64 * 1000;

/// 离线验签后得到的票据内容（不含签名）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPairTicket {
	pub endpoint_id: [u8; 32],
	pub endpoint_id_hex: String,
	pub direct_addrs: Vec<String>,
	pub relay_urls: Vec<String>,
	pub issued_at_ms: i64,
	pub expires_at_ms: i64,
	pub nonce: [u8; 32],
}

/// 由出票方 `DeviceIdentity` 签发一张新票据；返回 API DTO 与票据 nonce。
pub fn encode_pair_ticket(
	device: &DeviceIdentity,
	direct_addrs: Vec<String>,
	relay_urls: Vec<String>,
	ttl_seconds: Option<u32>,
	now_ms: i64,
	allow_http_relay: bool,
) -> Result<(PairTicket, [u8; 32]), CoreError> {
	let ttl = ttl_seconds.unwrap_or(PAIR_TICKET_DEFAULT_TTL_SECS);
	if !(PAIR_TICKET_MIN_TTL_SECS..=PAIR_TICKET_MAX_TTL_SECS).contains(&ttl) {
		return Err(invalid_argument(format!(
			"pair ticket ttl must be within [{PAIR_TICKET_MIN_TTL_SECS}, {PAIR_TICKET_MAX_TTL_SECS}] seconds"
		)));
	}
	let direct_addrs = normalize_direct_addrs(direct_addrs).map_err(invalid_argument)?;
	let relay_urls =
		normalize_relay_urls(relay_urls, allow_http_relay).map_err(invalid_argument)?;
	let issued_at_ms = u64::try_from(now_ms)
		.map_err(|_| invalid_argument("pair ticket issue time must not be negative"))?;
	let expires_at_ms = now_ms
		.checked_add(i64::from(ttl) * 1000)
		.and_then(|value| u64::try_from(value).ok())
		.ok_or_else(|| invalid_argument("pair ticket expiry is out of range"))?;
	let mut nonce = [0u8; 32];
	rng::fill_bytes(&mut nonce);
	let endpoint_id = *device.public_key_bytes();

	let unsigned = ticket_map(
		&endpoint_id,
		&direct_addrs,
		&relay_urls,
		issued_at_ms,
		expires_at_ms,
		&nonce,
		None,
	);
	let unsigned_cbor = encode_canonical_cbor(&unsigned)
		.map_err(|error| invalid_argument(format!("pair ticket CBOR failed: {error}")))?;
	let signature = device.sign(&signed_message(&unsigned_cbor));

	let signed = ticket_map(
		&endpoint_id,
		&direct_addrs,
		&relay_urls,
		issued_at_ms,
		expires_at_ms,
		&nonce,
		Some(&signature),
	);
	let cbor = encode_canonical_cbor(&signed)
		.map_err(|error| invalid_argument(format!("pair ticket CBOR failed: {error}")))?;
	if cbor.len() > PAIR_TICKET_MAX_CBOR_BYTES {
		return Err(CoreError::TooLarge {
			limit_bytes: PAIR_TICKET_MAX_CBOR_BYTES as u64,
			actual_bytes: cbor.len() as u64,
		});
	}
	let uri = format!("{PAIR_TICKET_URI_PREFIX}{}", URL_SAFE_NO_PAD.encode(&cbor));
	let uri_chars = uri.chars().count();
	if uri_chars > PAIR_TICKET_MAX_URI_CHARS {
		return Err(CoreError::TooLarge {
			limit_bytes: PAIR_TICKET_MAX_URI_CHARS as u64,
			actual_bytes: uri_chars as u64,
		});
	}
	let ticket = PairTicket {
		uri,
		endpoint_id: device.endpoint_id().to_owned(),
		expires_ms: expires_at_ms as i64,
	};
	Ok((ticket, nonce))
}

/// 离线解析并验证 `cb-pair://` 票据；任何无效输入统一返回 `InvalidPairTicket`。
pub fn decode_and_verify_pair_ticket(
	uri: &str,
	now_ms: i64,
	allow_http_relay: bool,
) -> Result<DecodedPairTicket, CoreError> {
	let encoded = uri
		.strip_prefix(PAIR_TICKET_URI_PREFIX)
		.ok_or_else(|| invalid_ticket("pair ticket URI has an invalid prefix"))?;
	if encoded.is_empty() || uri.chars().count() > PAIR_TICKET_MAX_URI_CHARS {
		return Err(invalid_ticket("pair ticket URI has an invalid length"));
	}
	let cbor = URL_SAFE_NO_PAD
		.decode(encoded)
		.map_err(|_| invalid_ticket("pair ticket is not base64url without padding"))?;
	if URL_SAFE_NO_PAD.encode(&cbor) != encoded || cbor.len() > PAIR_TICKET_MAX_CBOR_BYTES {
		return Err(invalid_ticket(
			"pair ticket encoding is not canonical or exceeds the size limit",
		));
	}
	let value =
		decode_strict_cbor(&cbor).map_err(|_| invalid_ticket("pair ticket CBOR is malformed"))?;
	let canonical = encode_canonical_cbor(&value)
		.map_err(|_| invalid_ticket("pair ticket CBOR is not canonical"))?;
	if canonical != cbor {
		return Err(invalid_ticket("pair ticket CBOR is not canonical"));
	}
	let fields = TicketFields::parse(&value)?;
	let direct_addrs = normalize_direct_addrs(fields.direct_addrs).map_err(invalid_ticket)?;
	let relay_urls =
		normalize_relay_urls(fields.relay_urls, allow_http_relay).map_err(invalid_ticket)?;

	let unsigned = ticket_map(
		&fields.endpoint_id,
		&direct_addrs,
		&relay_urls,
		fields.issued_at_ms,
		fields.expires_at_ms,
		&fields.nonce,
		None,
	);
	let unsigned_cbor = encode_canonical_cbor(&unsigned)
		.map_err(|_| invalid_ticket("pair ticket signing payload is invalid"))?;
	if !DeviceIdentity::verify_signature(
		&fields.endpoint_id,
		&signed_message(&unsigned_cbor),
		&fields.signature,
	) {
		return Err(invalid_ticket("pair ticket signature is invalid"));
	}
	let (issued_at_ms, expires_at_ms) =
		validate_ticket_time(fields.issued_at_ms, fields.expires_at_ms, now_ms)?;
	Ok(DecodedPairTicket {
		endpoint_id: fields.endpoint_id,
		endpoint_id_hex: bytes_to_hex(&fields.endpoint_id),
		direct_addrs,
		relay_urls,
		issued_at_ms,
		expires_at_ms,
		nonce: fields.nonce,
	})
}

fn signed_message(cbor: &[u8]) -> Vec<u8> {
	let mut message = Vec::with_capacity(PAIR_TICKET_SIGN_DOMAIN.len() + cbor.len());
	message.extend_from_slice(PAIR_TICKET_SIGN_DOMAIN);
	message.extend_from_slice(cbor);
	message
}

fn ticket_map(
	endpoint_id: &[u8; 32],
	direct_addrs: &[String],
	relay_urls: &[String],
	issued_at_ms: u64,
	expires_at_ms: u64,
	nonce: &[u8; 32],
	signature: Option<&[u8; 64]>,
) -> Value {
	let mut pairs: Vec<(u64, Value)> = vec![
		(1, Value::from(PAIR_TICKET_VERSION)),
		(2, Value::from(endpoint_id.as_slice())),
		(
			3,
			Value::Array(
				direct_addrs
					.iter()
					.map(|addr| Value::from(addr.as_str()))
					.collect(),
			),
		),
		(
			4,
			Value::Array(
				relay_urls
					.iter()
					.map(|url| Value::from(url.as_str()))
					.collect(),
			),
		),
		(5, Value::from(issued_at_ms)),
		(6, Value::from(expires_at_ms)),
		(7, Value::from(nonce.as_slice())),
	];
	if let Some(signature) = signature {
		pairs.push((8, Value::from(signature.as_slice())));
	}
	Value::Map(
		pairs
			.into_iter()
			.map(|(key, value)| (Value::from(key), value))
			.collect(),
	)
}

struct TicketFields {
	endpoint_id: [u8; 32],
	direct_addrs: Vec<String>,
	relay_urls: Vec<String>,
	issued_at_ms: u64,
	expires_at_ms: u64,
	nonce: [u8; 32],
	signature: [u8; 64],
}

impl TicketFields {
	fn parse(value: &Value) -> Result<Self, CoreError> {
		let Value::Map(entries) = value else {
			return Err(invalid_ticket("pair ticket must be a CBOR map"));
		};
		if entries.len() != 8 {
			return Err(invalid_ticket(
				"pair ticket must contain exactly keys 1..=8",
			));
		}
		for (key, _) in entries {
			let Some(key) = key
				.as_integer()
				.and_then(|integer| u64::try_from(integer).ok())
			else {
				return Err(invalid_ticket("pair ticket map keys must be integers"));
			};
			if !(1..=8).contains(&key) {
				return Err(invalid_ticket("pair ticket contains an unknown field"));
			}
		}
		if ticket_uint(entries, 1)? != u64::from(PAIR_TICKET_VERSION) {
			return Err(invalid_ticket("pair ticket version is not supported"));
		}
		Ok(Self {
			endpoint_id: ticket_fixed::<32>(entries, 2, "endpoint_id")?,
			direct_addrs: ticket_texts(entries, 3)?,
			relay_urls: ticket_texts(entries, 4)?,
			issued_at_ms: ticket_uint(entries, 5)?,
			expires_at_ms: ticket_uint(entries, 6)?,
			nonce: ticket_fixed::<32>(entries, 7, "nonce")?,
			signature: ticket_fixed::<64>(entries, 8, "sig")?,
		})
	}
}

fn ticket_field(entries: &[(Value, Value)], key: u64) -> Option<&Value> {
	entries.iter().find_map(|(candidate, value)| {
		(candidate
			.as_integer()
			.and_then(|integer| u64::try_from(integer).ok())
			== Some(key))
		.then_some(value)
	})
}

fn ticket_uint(entries: &[(Value, Value)], key: u64) -> Result<u64, CoreError> {
	ticket_field(entries, key)
		.and_then(|value| value.as_integer())
		.and_then(|integer| u64::try_from(integer).ok())
		.ok_or_else(|| invalid_ticket(format!("pair ticket field {key} must be u64")))
}

fn ticket_fixed<const N: usize>(
	entries: &[(Value, Value)],
	key: u64,
	name: &str,
) -> Result<[u8; N], CoreError> {
	let bytes = ticket_field(entries, key)
		.and_then(|value| value.as_bytes())
		.map(|bytes| bytes.as_slice())
		.ok_or_else(|| invalid_ticket(format!("pair ticket {name} must be bytes")))?;
	bytes
		.try_into()
		.map_err(|_| invalid_ticket(format!("pair ticket {name} must be {N} bytes")))
}

fn ticket_texts(entries: &[(Value, Value)], key: u64) -> Result<Vec<String>, CoreError> {
	let Some(Value::Array(items)) = ticket_field(entries, key) else {
		return Err(invalid_ticket(format!(
			"pair ticket field {key} must be an array"
		)));
	};
	let mut texts = Vec::with_capacity(items.len());
	for item in items {
		let Some(text) = item.as_text() else {
			return Err(invalid_ticket(format!(
				"pair ticket field {key} must contain text"
			)));
		};
		texts.push(text.to_owned());
	}
	Ok(texts)
}

fn validate_ticket_time(
	issued_at_ms: u64,
	expires_at_ms: u64,
	now_ms: i64,
) -> Result<(i64, i64), CoreError> {
	let Ok(issued) = i64::try_from(issued_at_ms) else {
		return Err(invalid_ticket("pair ticket issue time is out of range"));
	};
	let Ok(expires) = i64::try_from(expires_at_ms) else {
		return Err(invalid_ticket("pair ticket expiry time is out of range"));
	};
	if issued > expires || expires - issued > MAX_TTL_MS {
		return Err(invalid_ticket("pair ticket validity window is invalid"));
	}
	if issued > now_ms.saturating_add(PAIR_TICKET_CLOCK_SKEW_MS) {
		return Err(invalid_ticket(
			"pair ticket is issued too far in the future",
		));
	}
	if now_ms > expires.saturating_add(PAIR_TICKET_CLOCK_SKEW_MS) {
		return Err(invalid_ticket("pair ticket has expired"));
	}
	Ok((issued, expires))
}

fn normalize_direct_addrs(addrs: Vec<String>) -> Result<Vec<String>, String> {
	if addrs.len() > MAX_DIRECT_ADDRS {
		return Err(format!(
			"at most {MAX_DIRECT_ADDRS} direct addresses are allowed"
		));
	}
	let mut out: Vec<String> = Vec::with_capacity(addrs.len());
	for addr in addrs {
		let parsed: SocketAddr = addr
			.parse()
			.map_err(|_| "direct address is not a canonical ip:port".to_owned())?;
		if parsed.to_string() != addr {
			return Err("direct address is not in canonical ip:port form".to_owned());
		}
		if !out.contains(&addr) {
			out.push(addr);
		}
	}
	Ok(out)
}

fn normalize_relay_urls(urls: Vec<String>, allow_http_relay: bool) -> Result<Vec<String>, String> {
	if urls.len() > MAX_RELAY_URLS {
		return Err(format!("at most {MAX_RELAY_URLS} relay URLs are allowed"));
	}
	let mut out: Vec<String> = Vec::with_capacity(urls.len());
	for url in urls {
		if !valid_relay_url(&url, allow_http_relay) {
			return Err("relay URL is invalid".to_owned());
		}
		if !out.contains(&url) {
			out.push(url);
		}
	}
	Ok(out)
}

fn valid_relay_url(url: &str, allow_http_relay: bool) -> bool {
	if url.len() < 9
		|| url.len() > MAX_RELAY_URL_BYTES
		|| url.chars().any(|c| c.is_control() || c.is_whitespace())
	{
		return false;
	}
	let rest = if let Some(rest) = url.strip_prefix("https://") {
		rest
	} else if allow_http_relay {
		match url.strip_prefix("http://") {
			Some(rest) => rest,
			None => return false,
		}
	} else {
		return false;
	};
	if rest.is_empty() || rest.contains('@') || rest.contains('#') {
		return false;
	}
	let authority = rest.split(['/', '?']).next().unwrap_or("");
	valid_url_authority(authority)
}

fn valid_url_authority(authority: &str) -> bool {
	if let Some(rest) = authority.strip_prefix('[') {
		let Some((host, after)) = rest.split_once(']') else {
			return false;
		};
		if host.parse::<Ipv6Addr>().is_err() {
			return false;
		}
		return match after.strip_prefix(':') {
			Some(port) => valid_port(port),
			None => after.is_empty(),
		};
	}
	let (host, port) = match authority.split_once(':') {
		Some((host, port)) => (host, Some(port)),
		None => (authority, None),
	};
	if !valid_host(host) {
		return false;
	}
	match port {
		Some(port) => valid_port(port),
		None => true,
	}
}

fn valid_host(host: &str) -> bool {
	if host.is_empty() || host.len() > 253 {
		return false;
	}
	if host.parse::<Ipv4Addr>().is_ok() {
		return true;
	}
	host.split('.').all(|label| {
		!label.is_empty()
			&& label.len() <= 63
			&& label
				.chars()
				.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
	})
}

fn valid_port(port: &str) -> bool {
	!port.is_empty()
		&& port.len() <= 5
		&& port.bytes().all(|byte| byte.is_ascii_digit())
		&& port.parse::<u16>().is_ok_and(|value| value > 0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TicketStatus {
	Unused,
	Reserved { conn_token: u64 },
	Consumed,
}

#[derive(Debug, Clone, Copy)]
struct TicketState {
	nonce: [u8; 32],
	expires_at_ms: i64,
	status: TicketStatus,
}

/// 出票方内存防重放表：上限 8 张，`Unused → Reserved(conn_token) → Consumed`。
#[derive(Debug, Default)]
pub struct PairTicketRegistry {
	tickets: Vec<TicketState>,
}

impl PairTicketRegistry {
	/// 登记一张已签发票据；重复 nonce 视为重放。
	pub fn register(
		&mut self,
		nonce: [u8; 32],
		expires_at_ms: i64,
		now_ms: i64,
	) -> Result<(), u32> {
		self.prune(now_ms);
		if self.tickets.iter().any(|ticket| ticket.nonce == nonce) {
			return Err(close_code::PAIR_TICKET_REPLAYED);
		}
		if self.tickets.len() >= PAIR_TICKET_MAX_ACTIVE {
			return Err(close_code::PAIR_TICKET_INVALID);
		}
		self.tickets.push(TicketState {
			nonce,
			expires_at_ms,
			status: TicketStatus::Unused,
		});
		Ok(())
	}

	/// `Unused → Reserved(conn_token)`；`Consumed` 或已被其他连接保留视为重放。
	pub fn reserve(&mut self, nonce: &[u8; 32], conn_token: u64, now_ms: i64) -> Result<(), u32> {
		self.prune(now_ms);
		let ticket = self
			.find_mut(nonce)
			.ok_or(close_code::PAIR_TICKET_INVALID)?;
		match ticket.status {
			TicketStatus::Unused => {
				ticket.status = TicketStatus::Reserved { conn_token };
				Ok(())
			}
			TicketStatus::Reserved { conn_token: owner } if owner == conn_token => Ok(()),
			_ => Err(close_code::PAIR_TICKET_REPLAYED),
		}
	}

	/// `Reserved(conn_token) → Consumed`；仅 KeyConfirmation 成功或明确认证失败时调用。
	pub fn consume(&mut self, nonce: &[u8; 32], conn_token: u64) -> Result<(), u32> {
		let ticket = self
			.find_mut(nonce)
			.ok_or(close_code::PAIR_TICKET_INVALID)?;
		match ticket.status {
			TicketStatus::Reserved { conn_token: owner } if owner == conn_token => {
				ticket.status = TicketStatus::Consumed;
				Ok(())
			}
			_ => Err(close_code::PAIR_TICKET_REPLAYED),
		}
	}

	/// 纯网络瞬断时把本连接保留的票据回滚为 `Unused`；其他状态为无操作。
	pub fn release_if_reserved(&mut self, nonce: &[u8; 32], conn_token: u64) {
		if let Some(ticket) = self.find_mut(nonce) {
			if ticket.status == (TicketStatus::Reserved { conn_token }) {
				ticket.status = TicketStatus::Unused;
			}
		}
	}

	/// 清除已过期超过时钟偏差窗口的条目。
	pub fn prune(&mut self, now_ms: i64) {
		self.tickets.retain(|ticket| {
			now_ms
				<= ticket
					.expires_at_ms
					.saturating_add(PAIR_TICKET_CLOCK_SKEW_MS)
		});
	}

	fn find_mut(&mut self, nonce: &[u8; 32]) -> Option<&mut TicketState> {
		self.tickets
			.iter_mut()
			.find(|ticket| &ticket.nonce == nonce)
	}
}

fn invalid_ticket(reason: impl Into<String>) -> CoreError {
	CoreError::InvalidPairTicket {
		reason: reason.into(),
	}
}

fn invalid_argument(reason: impl Into<String>) -> CoreError {
	CoreError::InvalidArgument {
		reason: reason.into(),
	}
}
