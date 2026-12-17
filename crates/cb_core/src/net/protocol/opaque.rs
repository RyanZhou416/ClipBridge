//! 确定性 OPAQUE（Ristretto255 + TripleDh/SHA-512 + Argon2id KSF）、会话密钥派生、
//! 双向 KeyConfirmation、SAS 与数据面会话证明（主文档 §3.3.5–§3.3.7、§3.5.1）。

use argon2::{Algorithm, Argon2, Params, Version};
use opaque_ke::errors::InternalError;
use opaque_ke::generic_array::{ArrayLength, GenericArray};
use opaque_ke::ksf::Ksf;
use opaque_ke::{
	CipherSuite, ClientLogin, ClientLoginFinishParameters, ClientRegistration,
	ClientRegistrationFinishParameters, CredentialFinalization, CredentialRequest,
	CredentialResponse, Identifiers, Ristretto255, ServerLogin, ServerLoginParameters,
	ServerRegistration, ServerSetup, TripleDh,
};
use rand::{CryptoRng, RngCore, SeedableRng};
use rand_chacha::ChaCha20Rng;
use subtle::ConstantTimeEq;
use zeroize::{ZeroizeOnDrop, Zeroizing};

use crate::api::error::CoreError;
use crate::identity::account::AccountRootKey;
use crate::util::hash::{derive_key, keyed_hash_slices, OpaqueSha512};
use crate::util::rng;

pub const ROLE_CLIENT: u8 = 0x01;
pub const ROLE_SERVER: u8 = 0x02;
pub const OPAQUE_CREDENTIAL_ID: &[u8] = b"cb-opaque-cred";
pub const OPAQUE_CONTEXT: &[u8] = b"cb-opaque-ctx";
pub const MAX_OPAQUE_MESSAGE_BYTES: usize = 8192;

const ARGON2_SALT: &[u8; 16] = b"cb-opaque-argon2";

pub struct CbOpaqueCipherSuite;

impl CipherSuite for CbOpaqueCipherSuite {
	type OprfCs = Ristretto255;
	type KeyExchange = TripleDh<Ristretto255, OpaqueSha512>;
	type Ksf = Argon2idKsf;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Argon2idKsf;

impl Ksf for Argon2idKsf {
	fn hash<L: ArrayLength<u8>>(
		&self,
		input: GenericArray<u8, L>,
	) -> Result<GenericArray<u8, L>, InternalError> {
		let params =
			Params::new(19_456, 2, 1, Some(input.len())).map_err(|_| InternalError::KsfError)?;
		let mut output = GenericArray::default();
		Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
			.hash_password_into(&input, ARGON2_SALT, &mut output)
			.map_err(|_| InternalError::KsfError)?;
		Ok(output)
	}
}

pub struct OpaqueMaterial {
	pub opaque_password: Zeroizing<[u8; 32]>,
	pub server_setup: ServerSetup<CbOpaqueCipherSuite>,
	pub password_file: ServerRegistration<CbOpaqueCipherSuite>,
}

impl OpaqueMaterial {
	pub fn from_ark(ark: &AccountRootKey) -> Result<Self, CoreError> {
		let opaque_password = Zeroizing::new(derive_key("cb-opaque-password", ark.as_bytes()));
		let mut rng = ChaCha20Rng::from_seed(derive_key("cb-opaque-reg-drbg", ark.as_bytes()));
		let ksf = Argon2idKsf;
		let server_setup = ServerSetup::<CbOpaqueCipherSuite>::new(&mut rng);
		let client_start =
			ClientRegistration::<CbOpaqueCipherSuite>::start(&mut rng, &opaque_password[..])
				.map_err(|_| internal("opaque registration start failed"))?;
		let server_start = ServerRegistration::<CbOpaqueCipherSuite>::start(
			&server_setup,
			client_start.message,
			OPAQUE_CREDENTIAL_ID,
		)
		.map_err(|_| internal("opaque registration server start failed"))?;
		let client_finish = client_start
			.state
			.finish(
				&mut rng,
				&opaque_password[..],
				server_start.message,
				ClientRegistrationFinishParameters::new(Identifiers::default(), Some(&ksf)),
			)
			.map_err(|_| internal("opaque registration finish failed"))?;
		let password_file =
			ServerRegistration::<CbOpaqueCipherSuite>::finish(client_finish.message);
		Ok(Self {
			opaque_password,
			server_setup,
			password_file,
		})
	}

	fn password_bytes(&self) -> &[u8] {
		&self.opaque_password[..]
	}
}

pub fn is_opaque_client(local_id: &[u8; 32], remote_id: &[u8; 32]) -> bool {
	local_id < remote_id
}

#[derive(ZeroizeOnDrop)]
pub struct HandshakeKeys {
	pub opaque_session_key: [u8; 32],
	pub bind_key: [u8; 32],
	pub blob_auth_key: [u8; 32],
}

impl HandshakeKeys {
	fn from_session_key(session_key: &[u8]) -> Self {
		let opaque_session_key = derive_key("cb-session", session_key);
		let bind_key = derive_key("cb-bind-key", &opaque_session_key);
		let blob_auth_key = derive_key("cb-blob-auth", &opaque_session_key);
		Self {
			opaque_session_key,
			bind_key,
			blob_auth_key,
		}
	}
}

/// OPAQUE Client 登录状态机（C → S: KE1；收到 KE2 后生成 KE3 与会话密钥）。
pub struct OpaqueClientLogin {
	state: ClientLogin<CbOpaqueCipherSuite>,
}

impl OpaqueClientLogin {
	pub fn start(material: &OpaqueMaterial) -> Result<(Self, Vec<u8>), CoreError> {
		let mut rng = CoreRng;
		let result = ClientLogin::<CbOpaqueCipherSuite>::start(&mut rng, material.password_bytes())
			.map_err(|_| opaque_failed("opaque client login start failed"))?;
		let message = encode_opaque_message(&result.message)?;
		Ok((
			Self {
				state: result.state,
			},
			message,
		))
	}

	pub fn finish(
		self,
		material: &OpaqueMaterial,
		ke2_bytes: &[u8],
	) -> Result<(Vec<u8>, HandshakeKeys), CoreError> {
		let response: CredentialResponse<CbOpaqueCipherSuite> =
			decode_opaque_message(ke2_bytes, "ke2")?;
		let ksf = Argon2idKsf;
		let mut rng = CoreRng;
		let result = self
			.state
			.finish(
				&mut rng,
				material.password_bytes(),
				response,
				ClientLoginFinishParameters::new(
					Some(OPAQUE_CONTEXT),
					Identifiers::default(),
					Some(&ksf),
				),
			)
			.map_err(|_| opaque_failed("opaque client login finish failed"))?;
		let message = encode_opaque_message(&result.message)?;
		let keys = HandshakeKeys::from_session_key(result.session_key.as_slice());
		Ok((message, keys))
	}
}

/// OPAQUE Server 登录状态机（S 由 KE1 生成 KE2；收到 KE3 后得到会话密钥）。
pub struct OpaqueServerLogin {
	state: ServerLogin<CbOpaqueCipherSuite>,
}

impl OpaqueServerLogin {
	pub fn start(
		material: &OpaqueMaterial,
		ke1_bytes: &[u8],
	) -> Result<(Self, Vec<u8>), CoreError> {
		let request: CredentialRequest<CbOpaqueCipherSuite> =
			decode_opaque_message(ke1_bytes, "ke1")?;
		let mut rng = CoreRng;
		let result = ServerLogin::<CbOpaqueCipherSuite>::start(
			&mut rng,
			&material.server_setup,
			Some(material.password_file.clone()),
			request,
			OPAQUE_CREDENTIAL_ID,
			server_login_parameters(),
		)
		.map_err(|_| opaque_failed("opaque server login start failed"))?;
		let message = encode_opaque_message(&result.message)?;
		Ok((
			Self {
				state: result.state,
			},
			message,
		))
	}

	pub fn finish(self, ke3_bytes: &[u8]) -> Result<HandshakeKeys, CoreError> {
		let finalization: CredentialFinalization<CbOpaqueCipherSuite> =
			decode_opaque_message(ke3_bytes, "ke3")?;
		let result = self
			.state
			.finish(finalization, server_login_parameters())
			.map_err(|_| opaque_failed("opaque server login finish failed"))?;
		Ok(HandshakeKeys::from_session_key(
			result.session_key.as_slice(),
		))
	}
}

fn server_login_parameters() -> ServerLoginParameters<'static, 'static> {
	ServerLoginParameters {
		context: Some(OPAQUE_CONTEXT),
		identifiers: Identifiers::default(),
	}
}

/// OS CSPRNG 适配器：随机字节统一走 `util::rng::fill_bytes`（G2/G4/G12）。
struct CoreRng;

impl RngCore for CoreRng {
	fn next_u32(&mut self) -> u32 {
		self.next_u64() as u32
	}

	fn next_u64(&mut self) -> u64 {
		let mut bytes = [0u8; 8];
		rng::fill_bytes(&mut bytes);
		u64::from_le_bytes(bytes)
	}

	fn fill_bytes(&mut self, dest: &mut [u8]) {
		rng::fill_bytes(dest);
	}

	fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand::Error> {
		rng::fill_bytes(dest);
		Ok(())
	}
}

impl CryptoRng for CoreRng {}

fn encode_opaque_message<T: serde::Serialize>(message: &T) -> Result<Vec<u8>, CoreError> {
	let bytes =
		postcard::to_allocvec(message).map_err(|_| internal("opaque message encoding failed"))?;
	if bytes.len() > MAX_OPAQUE_MESSAGE_BYTES {
		return Err(internal("opaque message exceeds the 8192-byte limit"));
	}
	Ok(bytes)
}

fn decode_opaque_message<T: serde::de::DeserializeOwned>(
	bytes: &[u8],
	label: &str,
) -> Result<T, CoreError> {
	if bytes.is_empty() || bytes.len() > MAX_OPAQUE_MESSAGE_BYTES {
		return Err(opaque_failed(format!(
			"opaque {label} payload must be 1..={MAX_OPAQUE_MESSAGE_BYTES} bytes"
		)));
	}
	let (message, rest) = postcard::take_from_bytes::<T>(bytes)
		.map_err(|_| opaque_failed(format!("opaque {label} payload is malformed")))?;
	if !rest.is_empty() {
		return Err(opaque_failed(format!(
			"opaque {label} payload has trailing bytes"
		)));
	}
	Ok(message)
}

fn opaque_failed(reason: impl Into<String>) -> CoreError {
	CoreError::Unauthenticated {
		reason: reason.into(),
	}
}

fn internal(reason: impl Into<String>) -> CoreError {
	CoreError::Internal {
		reason: reason.into(),
	}
}

/// 有序信道绑定转录：较小 EndpointId 的 ID / nonce 在前。
pub struct BindingTranscript<'a> {
	pub low_id: &'a [u8; 32],
	pub high_id: &'a [u8; 32],
	pub tls_ekm_32: &'a [u8; 32],
	pub low_nonce: &'a [u8; 32],
	pub high_nonce: &'a [u8; 32],
}

pub fn ordered_transcript<'a>(
	local_id: &'a [u8; 32],
	remote_id: &'a [u8; 32],
	local_nonce: &'a [u8; 32],
	remote_nonce: &'a [u8; 32],
	tls_ekm_32: &'a [u8; 32],
) -> BindingTranscript<'a> {
	let local_first = local_id < remote_id;
	BindingTranscript {
		low_id: if local_first { local_id } else { remote_id },
		high_id: if local_first { remote_id } else { local_id },
		tls_ekm_32,
		low_nonce: if local_first {
			local_nonce
		} else {
			remote_nonce
		},
		high_nonce: if local_first {
			remote_nonce
		} else {
			local_nonce
		},
	}
}

pub fn compute_key_confirmation(
	bind_key: &[u8; 32],
	role_tag: u8,
	transcript: &BindingTranscript<'_>,
) -> [u8; 32] {
	keyed_hash_slices(
		bind_key,
		&[
			b"cb-bind",
			&[role_tag],
			transcript.low_id,
			transcript.high_id,
			transcript.tls_ekm_32,
			transcript.low_nonce,
			transcript.high_nonce,
		],
	)
}

pub fn verify_mac_ct(expected: &[u8; 32], actual: &[u8; 32]) -> bool {
	bool::from(expected[..].ct_eq(&actual[..]))
}

pub fn derive_sas(bind_key: &[u8; 32], transcript: &BindingTranscript<'_>) -> String {
	let mac = keyed_hash_slices(
		bind_key,
		&[
			b"cb-sas",
			transcript.low_id,
			transcript.high_id,
			transcript.tls_ekm_32,
			transcript.low_nonce,
			transcript.high_nonce,
		],
	);
	let mut head = [0u8; 8];
	head.copy_from_slice(&mac[..8]);
	format!("{:06}", u64::from_be_bytes(head) % 1_000_000)
}

pub fn compute_blob_session_proof(
	blob_auth_key: &[u8; 32],
	role_tag: u8,
	low_id: &[u8; 32],
	high_id: &[u8; 32],
	client_nonce: &[u8; 32],
	server_nonce: &[u8; 32],
) -> [u8; 32] {
	keyed_hash_slices(
		blob_auth_key,
		&[
			b"cb-blob",
			&[role_tag],
			low_id,
			high_id,
			client_nonce,
			server_nonce,
		],
	)
}

pub fn compute_space_key_ack_check(
	space_key: &[u8; 32],
	space_id: &str,
	space_epoch: u64,
	space_key_id: &[u8; 16],
) -> [u8; 32] {
	let Ok(length) = u16::try_from(space_id.len()) else {
		// 合法 space_id 为 1..=64 字节；超长输入不产生可被接受的校验值。
		return [0u8; 32];
	};
	let length = length.to_be_bytes();
	let epoch = space_epoch.to_be_bytes();
	keyed_hash_slices(
		space_key,
		&[
			b"cb-space-ack",
			&length,
			space_id.as_bytes(),
			&epoch,
			space_key_id,
		],
	)
}
