// cb_core/src/session/imports.rs
//
// t18 机械拆分：原 `session/actor.rs` 顶部的全部 `use` 语句**原样搬来**，只加了
// `pub(crate)`（纯移动，零行为变更）。拆开后的四个兄弟模块统一 `use super::imports::*;`
// 复用同一批导入，这样拆分不需要逐个文件重算导入表，也不会出现"漏导入"。
//
// 注意：本文件只有 re-export，没有任何逻辑；新增导入请只加在这里。

pub(crate) use anyhow::{Context, Result};

pub(crate) use futures::{SinkExt, StreamExt};

pub(crate) use std::collections::{HashMap, VecDeque};

pub(crate) use std::io::SeekFrom;

pub(crate) use std::path::PathBuf;

pub(crate) use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

pub(crate) use std::sync::{Arc, Mutex};

pub(crate) use std::time::Duration;

pub(crate) use tokio::fs::{File, OpenOptions};

pub(crate) use tokio::io::AsyncSeekExt;

pub(crate) use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};

pub(crate) use tokio::sync::{mpsc, oneshot, OwnedSemaphorePermit, Semaphore};

pub(crate) use tokio::time::{interval, MissedTickBehavior};

pub(crate) use tokio_util::codec::{FramedRead, FramedWrite};

pub(crate) use crate::api::{CoreConfig, CoreEventSink};

pub(crate) use crate::crypto::{
	p2p_get_server_registration, CbClientLogin, CbClientLoginState, CbServerLogin,
	CbServerLoginState, DefaultCipherSuite,
};

// 只引入存在的结构体
pub(crate) use opaque_ke::{ClientLoginFinishParameters, ServerLoginParameters};

pub(crate) use rand::rngs::OsRng;

pub(crate) use zeroize::Zeroize;

pub(crate) use super::{
	HandshakeStep, SessionCmd, SessionHandle, SessionKind, SessionRole, SessionState, TransferLoad,
};

pub(crate) use crate::cas::DurabilityOutcome;

pub(crate) use crate::model::ItemKind;

pub(crate) use crate::proto::{
	encode_transfer_header_frame, postcard_decode, postcard_encode, AuthSessionFlags, CBFrame,
	CBFrameCodec, CtrlMsg, TransferHeader, TransferRange, MAX_TRANSFER_HEADER_BYTES,
	PROTOCOL_VERSION, TRANSFER_HEADER_LEN_BYTES,
};

pub(crate) use crate::store::Store;

pub(crate) use crate::store::StoreReader;

pub(crate) use crate::store::{validate_inbound_item_meta, MetaLimitViolation};

pub(crate) use crate::transport::{Connection, RecvStream, SendStream};

pub(crate) use crate::util::{now_ms, sha256_hex};
