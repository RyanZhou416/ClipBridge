// cb_core/src/proto/codec.rs
//
// 控制流帧编解码（§4.3.1）。线格式：`[u32 LE len][type][payload]`，
// 其中 `len` 只覆盖 `type + payload`（见 [`super::limits`] 的长度约束）。
//
// 另外这里还有全库共用的 postcard 编解码助手：数据流头（[`super::transfer`]）
// 与 OPAQUE 的 KE 消息都用它，保证"序列化失败 -> anyhow 错误文案"只写一次。

use super::ctrl::CtrlMsg;
use super::limits::{FRAME_TYPE_CTRL, MAX_FRAME_SIZE, MIN_FRAME_LEN};
use anyhow::Result;
use bytes::{Buf, BufMut, BytesMut};
use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio_util::codec::{Decoder, Encoder};

#[derive(Debug)]
pub enum CBFrame {
	/// 控制流上唯一的帧类型。数据传输已迁移到独立的每传输数据流
	/// （见 [`super::transfer::TransferHeader`]），不再走这条流。
	Control(Box<CtrlMsg>),
}

/// 通用 postcard 编码（线格式与 OPAQUE 消息共用，见 actor 的 opaque_encode）。
pub fn postcard_encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
	postcard::to_stdvec(value).map_err(|e| anyhow::anyhow!("postcard 序列化失败: {e}"))
}

/// 通用 postcard 解码（见 actor 的 opaque_decode）。
pub fn postcard_decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
	postcard::from_bytes(bytes).map_err(|e| anyhow::anyhow!("postcard 反序列化失败: {e}"))
}

pub struct CBFrameCodec;

impl Encoder<CBFrame> for CBFrameCodec {
	type Error = anyhow::Error;

	fn encode(&mut self, frame: CBFrame, dst: &mut BytesMut) -> Result<(), Self::Error> {
		match frame {
			CBFrame::Control(msg) => {
				let json_bytes = serde_json::to_vec(&msg)?;
				let len = json_bytes.len() + 1; // +1 for Type byte
				if len > MAX_FRAME_SIZE {
					return Err(anyhow::anyhow!("Frame too large"));
				}

				dst.reserve(4 + len);
				dst.put_u32_le(len as u32);
				dst.put_u8(FRAME_TYPE_CTRL); // Type = 1
				dst.put_slice(&json_bytes);
			}
		}
		Ok(())
	}
}

impl Decoder for CBFrameCodec {
	type Item = CBFrame;
	type Error = anyhow::Error;

	fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
		if src.len() < 4 {
			return Ok(None);
		}

		let mut len_bytes = [0u8; 4];
		len_bytes.copy_from_slice(&src[..4]);
		let len = u32::from_le_bytes(len_bytes) as usize;

		// F10：长度前缀不可信。`len < MIN_FRAME_LEN` 时连 Type 字节都不完整，
		// 后续 `split_to` / `split_off` 会在空缓冲区上 panic，必须先拒绝。
		if len < MIN_FRAME_LEN {
			return Err(anyhow::anyhow!(
				"Frame too short during decode: len={len} (minimum {MIN_FRAME_LEN})"
			));
		}

		if len > MAX_FRAME_SIZE {
			return Err(anyhow::anyhow!("Frame too large during decode"));
		}

		if src.len() < 4 + len {
			src.reserve(4 + len - src.len());
			return Ok(None);
		}

		// 消费 Length (4 bytes)
		src.advance(4);

		// 读取 Type (1 byte) + Payload。`len >= MIN_FRAME_LEN` 已保证 split_to
		// 不会 panic；payload 允许为空，由 JSON 解码返回错误而不是 panic。
		let mut body = src.split_to(len);
		let type_byte = body.split_to(1)[0];
		let payload = body.freeze();

		match type_byte {
			FRAME_TYPE_CTRL => {
				let msg: CtrlMsg = serde_json::from_slice(&payload)?;
				Ok(Some(CBFrame::Control(Box::new(msg))))
			}
			_ => {
				// B1 起数据帧不再出现在控制流上；旧版的 TYPE=2 也被视为协议违规。
				Err(anyhow::anyhow!(
					"Unknown control-stream frame type: {type_byte} (data frames are no longer allowed on the control stream)"
				))
			}
		}
	}
}
