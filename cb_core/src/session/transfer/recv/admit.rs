// cb_core/src/session/transfer/recv/admit.rs
//
// t52 阶段 1（纯移动，零语义变更）：`ContentBegin` 准入事实与判据、提交前完整性闸门、
// `content_cache` 标记与数据块越界判定。判定顺序与调用时机完全由 `recv/begin.rs` 保持。

use super::*;

/// `ContentBegin` 准入所需的本地 item 事实（DB 快照，F5.1）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContentBeginFacts {
	/// `items.sha256_hex`（Text/Image 的内容 hash、FileList 的 manifest hash）。
	pub(crate) item_sha256: String,
	/// item 自身内容长度（来自 `content_cache.total_bytes`，不是 FileList 的文件总和）。
	pub(crate) item_total_bytes: u64,
	/// `items.owner_device_id`。
	pub(crate) owner_device_id: String,
	/// 当 `ContentBegin.file_id` 存在且能在 `files_json` 里找到时的子文件事实。
	pub(crate) file: Option<ContentBeginFileFacts>,
}

/// FileList 子文件事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContentBeginFileFacts {
	pub(crate) sha256: String,
	pub(crate) size_bytes: u64,
}

/// 纯函数：`ContentBegin` 是否允许创建 tmp 文件并接收数据（F5.1）。
///
/// 允许的两种情况：
/// - (a) item 存在，且 `content.sha256` 与 `ContentBegin.sha256` 一致、内容长度
///   也与 `total_bytes` 一致。这是正常的“拉取自己元数据里登记过的内容”路径；
/// - (b) 发送方就是 item 的 owner，且 `ContentBegin` 是 FileList 的子文件
///   （`file_id` 存在），该文件的 sha 与长度都与 `files_json` 登记值一致。
///   这是正常的“owner 推送 FileList 子文件”路径。
///
/// 其余情况一律拒绝：item 不存在（旧实现会静默 commit 一个永远没有
/// `content_cache` 引用的孤儿 blob）、sha/长度不符（把合法 blob 的 sha 当
/// “投递地址”）、或第三方试图为别人的 item 写内容。
pub(crate) fn content_begin_admission(
	facts: Option<&ContentBeginFacts>,
	remote_device_id: &str,
	begin_file_id: Option<&str>,
	begin_sha256: &str,
	begin_total_bytes: u64,
) -> std::result::Result<(), (&'static str, String)> {
	let Some(facts) = facts else {
		return Err((
			"CONTENT_ITEM_UNKNOWN",
			"item_id is not present in the local metadata store".to_string(),
		));
	};

	// (a) 内容自证：hash 与长度都对上，允许任何已认证对端投递这份内容
	// （即使 item 的 owner 是第三方——能提供正确 preimage 本身不构成越权）。
	if facts.item_sha256 == begin_sha256 && facts.item_total_bytes == begin_total_bytes {
		return Ok(());
	}

	if let Some(file_id) = begin_file_id {
		// (b) FileList 子文件：只允许 item owner 推送，且文件事实必须与元数据一致。
		if facts.owner_device_id != remote_device_id {
			return Err((
				"CONTENT_OWNER_MISMATCH",
				format!(
					"item owner is {:?}, sender is {remote_device_id}; file transfer denied",
					facts.owner_device_id
				),
			));
		}
		let Some(file) = facts.file.as_ref() else {
			return Err((
				"CONTENT_FILE_UNKNOWN",
				format!("file_id={file_id} is not registered under this item"),
			));
		};
		if file.sha256 != begin_sha256 {
			return Err((
				"CONTENT_FILE_SHA_MISMATCH",
				format!(
					"file_id={file_id} sha256 mismatch: metadata={}, begin={begin_sha256}",
					file.sha256
				),
			));
		}
		if file.size_bytes != begin_total_bytes {
			return Err((
				"CONTENT_FILE_LENGTH_MISMATCH",
				format!(
					"file_id={file_id} size mismatch: metadata={}, begin={begin_total_bytes}",
					file.size_bytes
				),
			));
		}
		return Ok(());
	}

	if facts.owner_device_id != remote_device_id {
		return Err((
			"CONTENT_OWNER_MISMATCH",
			format!(
				"item owner is {:?}, sender is {remote_device_id}; content rejected",
				facts.owner_device_id
			),
		));
	}
	if facts.item_sha256 != begin_sha256 {
		return Err((
			"CONTENT_SHA_MISMATCH",
			format!(
				"item content sha256={}, begin={begin_sha256}",
				facts.item_sha256
			),
		));
	}
	Err((
		"CONTENT_LENGTH_MISMATCH",
		format!(
			"item content length={}, begin={begin_total_bytes}",
			facts.item_total_bytes
		),
	))
}

/// 从 Store 读取 [`ContentBeginFacts`]（同步；调用方放进 `spawn_blocking`）。
pub(crate) fn load_content_begin_facts(
	store: &Store,
	item_id: &str,
	file_id: Option<&str>,
) -> anyhow::Result<Option<ContentBeginFacts>> {
	let Some(meta) = store.get_item_meta_by_id(item_id)? else {
		return Ok(None);
	};
	let item_total_bytes = u64::try_from(meta.content.total_bytes).unwrap_or(0);
	let file = file_id.and_then(|file_id| {
		meta.files
			.iter()
			.find(|file| file.file_id == file_id)
			.and_then(|file| {
				let sha256 = file.sha256.as_ref()?.clone();
				let size_bytes = u64::try_from(file.size_bytes).ok()?;
				Some(ContentBeginFileFacts { sha256, size_bytes })
			})
	});
	Ok(Some(ContentBeginFacts {
		item_sha256: meta.content.sha256,
		item_total_bytes,
		owner_device_id: meta.source_device_id,
		file,
	}))
}

/// 提交前的整文件完整性闸门（纯函数，F6.2）。
///
/// 接收端只有在本次传输**确实覆盖整文件并重算过 SHA-256** 时才允许 commit：
/// 部分区间（`base_offset > 0`）无法用 `ContentBegin.sha256` 校验，旧实现会
/// 跳过校验直接 commit，于是“0 前缀 + 垃圾”可以抢在真实传输之前占住目标
/// sha（投毒）。现在即使将来重新引入部分传输，也会在这里硬失败并删 tmp。
pub(crate) fn commit_integrity_gate(
	verify_whole_file: bool,
	calculated_sha256: Option<&str>,
	expected_sha256: &str,
) -> std::result::Result<(), (&'static str, String)> {
	if !verify_whole_file {
		return Err((
			"TRANSFER_HASH_UNVERIFIED",
			"refusing to commit: transfer does not cover the whole file, so the \
			 whole-file sha256 was not verified"
				.to_string(),
		));
	}
	match calculated_sha256 {
		Some(calculated) if calculated == expected_sha256 => Ok(()),
		Some(calculated) => Err((
			"TRANSFER_CHECKSUM_MISMATCH",
			format!("expected {expected_sha256}, calculated {calculated}"),
		)),
		None => Err((
			"TRANSFER_HASH_UNVERIFIED",
			"refusing to commit: whole-file sha256 was not calculated".to_string(),
		)),
	}
}

///
/// FileList 传输里 `ContentBegin.sha256` 只是**单个文件**的 hash，而 `content_cache`
/// 以 item 的 `content.sha256` 为键；直接用它 UPDATE 会命中 0 行（旧代码还把结果丢弃）。
/// 因此优先取 item 的 `sha256_hex`，查不到时才回退到本次传输的 hash。
///
/// `durable=false` 只在 `large-only` 且大文件（≥ 8 MiB）时传入：blob 已 rename
/// 到最终路径并允许上报完成，但 `sync_data` 还没做；后台 worker / 30s sweep 负责
/// 把它翻回 1。
///
/// 返回 `(实际标记的 sha, 受影响行数)`，调用方负责在 0 行时记录警告而不是硬失败。
pub(crate) fn mark_item_content_cached(
	store: &mut Store,
	item_id: &str,
	fallback_sha: &str,
	now: i64,
	durable: bool,
) -> anyhow::Result<(String, usize)> {
	let item_sha = store
		.get_item_sha256(item_id)?
		.filter(|sha| !sha.is_empty())
		.unwrap_or_else(|| fallback_sha.to_string());
	let rows = store.mark_cache_present_with_durability(&item_sha, now, durable)?;
	Ok((item_sha, rows))
}

/// 数据块越界判定：绝不允许对端写出其声明的 `total_bytes`，也不允许超过硬上限。
///
/// 返回 `Some(code)` 表示本块必须让整个传输失败（code 用于 TRANSFER_FAILED 事件）。
pub(crate) fn chunk_overrun(
	received: u64,
	chunk: u64,
	declared_total: u64,
	hard_cap: u64,
) -> Option<&'static str> {
	let next = received.saturating_add(chunk);
	if next > declared_total {
		Some("TRANSFER_OVERRUN")
	} else if next > hard_cap {
		Some("ITEM_TOO_LARGE")
	} else {
		None
	}
}
