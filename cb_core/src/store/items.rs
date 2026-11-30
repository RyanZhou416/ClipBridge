// cb_core/src/store/items.rs
//
// t16 机械拆分：本文件内容从 store.rs 按 §4.3.1 **原样搬来**（纯移动，零行为变更）。
// 归属：items / history 行映射、入库（含入站元数据落库前校验）。

use super::*;

use crate::store::schema::changes;

impl Store {
	pub(super) fn kind_to_str(k: &ItemKind) -> &'static str {
		match k {
			ItemKind::Text => "text",
			ItemKind::Image => "image",
			ItemKind::FileList => "file_list",
		}
	}

	/// 按 item_id 直查单条元数据（主键查询，O(1)）。
	pub fn get_item_meta_by_id(&self, item_id: &str) -> anyhow::Result<Option<ItemMeta>> {
		query_item_meta_by_id(&self.conn, item_id)
	}

	// [新增] M2: 处理远端广播来的元数据
	// 返回 true 表示这是新数据（需要触发事件），false 表示已存在（忽略）
	pub fn insert_remote_item(
		&mut self,
		account_uid: &str,
		meta: &ItemMeta,
		now_ms: i64,
	) -> anyhow::Result<bool> {
		// 安全（F1）：远端 ItemMeta 是不可信输入。`files[].local_path` 一旦入库，
		// 对端只要再发 `ContentGet{item_id,file_id}` 就能让本机把任意本地文件
		// 当作内容流回去（UNC 路径还会触发 outbound SMB 认证）。因此入库前
		// 必须剥离，且明确记录对端尝试注入的 hostile input（不记录路径本身，
		// 避免攻击者控制的内容污染日志）。
		let mut sanitized_meta = meta.clone();
		let stripped_local_paths = sanitized_meta.strip_local_paths();
		if stripped_local_paths > 0 {
			// 只记计数：此时 item_id 尚未通过 F12 校验，可能是超长/控制字符，
			// 绝不能写进日志。
			eprintln!(
				"[Store] WARNING: dropped {stripped_local_paths} peer-supplied local_path value(s) from remote metadata (untrusted input)"
			);
		}
		let meta = &sanitized_meta;

		// 安全（F12）：纵深防御。入站 actor 已经先校验过一次，这里再校验一次，
		// 保证任何直接调用 `insert_remote_item` 的路径（未来的转发/重放代码）
		// 也无法把超长/带路径分隔符的 peer-controlled 元数据写进库。
		// 错误信息只带长度/计数，不拼接对端字符串。
		if let Err(violation) = validate_inbound_item_meta(meta) {
			anyhow::bail!(
				"remote ItemMeta rejected by metadata limits: reason={}, item_id_len={}, device_id_len={}, files={}, max_rel_name_len={}, preview_bytes={}, total_meta_bytes={}",
				violation.kind.as_str(),
				violation.item_id_len,
				violation.device_id_len,
				violation.files,
				violation.max_rel_name_len,
				violation.preview_bytes,
				violation.total_meta_bytes
			);
		}

		let tx = self.conn.transaction()?;

		// 1. content_cache: 远端来的默认 present=0 (Lazy Fetch)
		// 如果本地已存在(可能曾经下载过)，IGNORE 会保留原有状态
		tx.execute(
			r"INSERT OR IGNORE INTO content_cache
               (sha256_hex, total_bytes, present, last_access_ts_ms, created_ts_ms)
               VALUES (?1, ?2, 0, ?3, ?4)",
			params![
				meta.content.sha256,
				meta.content.total_bytes,
				now_ms,
				meta.created_ts_ms
			],
		)?;

		// 2. items: 插入元数据
		let preview_json = serde_json::to_string(&meta.preview)?;
		let files_json = serde_json::to_string(&meta.files)?;

		tx.execute(
            r"INSERT OR IGNORE INTO items
               (item_id, kind, owner_device_id, created_ts_ms, size_bytes, mime, sha256_hex, preview_json, files_json)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                meta.item_id,
                Self::kind_to_str(&meta.kind),
                meta.source_device_id,
                meta.created_ts_ms,
                meta.size_bytes,
                meta.content.mime,
                meta.content.sha256,
                preview_json,
                files_json
            ],
        )?;

		// 3. history: 插入历史
		// 使用 INSERT OR IGNORE。如果 (account_uid, item_id) 已存在，则不执行插入，changes() 为 0
		let changes = tx.execute(
			r"INSERT OR IGNORE INTO history(account_uid, item_id, sort_ts_ms, source_device_id)
               VALUES (?1, ?2, ?3, ?4)",
			params![
				account_uid,
				meta.item_id,
				meta.created_ts_ms,
				meta.source_device_id
			],
		)?;

		// 4. CF1：真正插入了历史行才追加 `kind=insert` 变更日志（同事务，不另开连接）；
		// 幂等重放不产生新变更。
		if changes > 0 {
			changes::append(
				&tx,
				account_uid,
				&meta.item_id,
				changes::HISTORY_CHANGE_INSERT,
				now_ms,
			)?;
		}

		tx.commit()?;

		// 如果 history 表发生了写入，说明这是一条新记录
		Ok(changes > 0)
	}

	/// M3: 获取 item 的 owner (用于 NetManager 路由)
	///
	/// 注意用途区分：本方法只回答"这个 item 声称属于谁"，不能作为授权依据。
	/// 删除/发送内容前的 owner 校验（`SessionActor`）仍在写连接上做；只读池上的
	/// 同名查询只用于 `EnsureContentCached` 的路由选择（见 net.rs）。
	pub fn get_item_owner(&self, item_id: &str) -> anyhow::Result<Option<String>> {
		query_item_owner(&self.conn, item_id)
	}

	/// M3: 获取 item 的 sha256 (用于 Session 发送文件)
	pub fn get_item_sha256(&self, item_id: &str) -> anyhow::Result<Option<String>> {
		let mut stmt = self
			.conn
			.prepare("SELECT sha256_hex FROM items WHERE item_id = ?")?;
		let mut rows = stmt.query([item_id])?;
		if let Some(row) = rows.next()? {
			let sha: String = row.get(0)?;
			Ok(Some(sha))
		} else {
			Ok(None)
		}
	}

	/// M3: 获取 item 的 mime (用于 Session 发送 ContentBegin)
	///
	/// MIME 在接收侧参与硬上限分类（安全相关，见
	/// `SessionActor::inbound_item_kind`），那一处必须走写连接；只读池上的同名
	/// 查询只用于 `CONTENT_CACHED` 事件的展示字段（见 `handle_receiver_done`）。
	pub fn get_item_mime(&self, item_id: &str) -> anyhow::Result<Option<String>> {
		query_item_mime(&self.conn, item_id)
	}

	/// M3-3: 获取 FileList 中指定 file_id 的详细信息 (sha256, rel_name, size)
	pub fn get_file_meta(&self, item_id: &str, file_id: &str) -> anyhow::Result<Option<FileMeta>> {
		let mut stmt = self
			.conn
			.prepare("SELECT files_json FROM items WHERE item_id = ?")?;
		let mut rows = stmt.query([item_id])?;

		if let Some(row) = rows.next()? {
			let json_str: Option<String> = row.get(0)?;
			if let Some(s) = json_str {
				let files: Vec<FileMeta> = serde_json::from_str(&s).unwrap_or_default();
				// 找到对应的 file_id
				let target = files.into_iter().find(|f| f.file_id == file_id);
				return Ok(target);
			}
		}
		Ok(None)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	use crate::store::test_util::*;

	/// 回归（F1）：远端 `ItemMeta.files[].local_path` 是 hostile input，入库前
	/// 必须被剥离；否则对端只需 `ContentGet` 就能读到任意本地文件。
	#[test]
	fn insert_remote_item_strips_peer_supplied_local_path() {
		use crate::model::{ItemContent, ItemPreview};

		let dir = tempfile::tempdir().unwrap();
		let mut store = Store::open(dir.path()).unwrap();

		// 真实存在的本地文件：若 local_path 被保留，ContentGet 会把它流给对端。
		let secret = dir.path().join("victim-secret.docx");
		std::fs::write(&secret, b"top secret").unwrap();
		let secret_str = secret.to_string_lossy().to_string();
		let file_sha = "a".repeat(64);

		let meta = ItemMeta {
			ty: "ItemMeta".to_string(),
			item_id: "item-evil".to_string(),
			kind: ItemKind::FileList,
			created_ts_ms: 1,
			source_device_id: "peer-evil".to_string(),
			source_device_name: None,
			size_bytes: 10,
			preview: ItemPreview::default(),
			content: ItemContent {
				mime: "application/x-clipbridge-files".to_string(),
				sha256: "b".repeat(64),
				total_bytes: 10,
			},
			files: vec![FileMeta {
				file_id: "file-evil".to_string(),
				rel_name: "secret.docx".to_string(),
				size_bytes: 10,
				sha256: Some(file_sha),
				local_path: Some(secret_str.clone()),
			}],
			expires_ts_ms: None,
		};

		assert!(store.insert_remote_item("acct", &meta, 1).unwrap());
		// 调用方传入的原始 DTO 不应被修改（调用方还要用它发事件）。
		assert_eq!(
			meta.files[0].local_path.as_deref(),
			Some(secret_str.as_str())
		);

		let files_json: String = store
			.conn
			.query_row(
				"SELECT files_json FROM items WHERE item_id = 'item-evil'",
				[],
				|r| r.get(0),
			)
			.unwrap();
		let persisted: Vec<serde_json::Value> = serde_json::from_str(&files_json).unwrap();
		assert!(
			persisted[0].get("local_path").is_none(),
			"local_path must be stripped before persistence: {files_json}"
		);
		assert_eq!(
			store
				.get_file_meta("item-evil", "file-evil")
				.unwrap()
				.unwrap()
				.local_path,
			None,
			"store accessor must never return a peer-supplied local path"
		);
		// owner 仍保持远端身份：防守逻辑（local_path 仅本地 owner 可用）依赖它。
		assert_eq!(
			store.get_item_owner("item-evil").unwrap().as_deref(),
			Some("peer-evil")
		);
	}

	/// F5.2：引用集合必须同时覆盖 content_cache、items 本体与 FileList 子文件
	/// （子文件 blob 没有独立的 content_cache 行，漏掉就会被孤儿清扫误删）。
	#[test]
	fn referenced_hashes_include_cache_items_and_file_blobs() {
		use crate::model::{ItemContent, ItemPreview};

		let dir = tempfile::tempdir().unwrap();
		let mut store = Store::open(dir.path()).unwrap();

		let item_sha = "1".repeat(64);
		let file_sha = "2".repeat(64);
		let cache_only_sha = "3".repeat(64);

		let meta = ItemMeta {
			ty: "ItemMeta".to_string(),
			item_id: "item-files".to_string(),
			kind: ItemKind::FileList,
			created_ts_ms: 1,
			source_device_id: "peer-a".to_string(),
			source_device_name: None,
			size_bytes: 10,
			preview: ItemPreview::default(),
			content: ItemContent {
				mime: "application/x-clipbridge-filelist+json".to_string(),
				sha256: item_sha.clone(),
				total_bytes: 10,
			},
			files: vec![FileMeta {
				file_id: "file-1".to_string(),
				rel_name: "a.bin".to_string(),
				size_bytes: 10,
				sha256: Some(file_sha.clone()),
				local_path: None,
			}],
			expires_ts_ms: None,
		};
		store.insert_remote_item("acct", &meta, 1).unwrap();
		store
			.conn
			.execute(
				r"INSERT OR IGNORE INTO content_cache
                   (sha256_hex, total_bytes, present, last_access_ts_ms, created_ts_ms)
                   VALUES (?1, 1, 0, 1, 1)",
				params![cache_only_sha],
			)
			.unwrap();

		let referenced = store.list_referenced_content_hashes().unwrap();
		assert!(referenced.contains(&item_sha), "items.sha256_hex 必须计入");
		assert!(
			referenced.contains(&file_sha),
			"files_json[].sha256 必须计入（否则清扫会误删 FileList 子文件）"
		);
		assert!(
			referenced.contains(&cache_only_sha),
			"content_cache 行必须计入"
		);
	}

	/// F8：删除共享 blob 前必须确认没有其他“未删除”item 引用同一 sha。
	#[test]
	fn other_live_content_reference_respects_soft_delete() {
		let dir = tempfile::tempdir().unwrap();
		let mut store = Store::open(dir.path()).unwrap();
		let shared = "4".repeat(64);

		store
			.insert_remote_item("acct", &test_item_meta("item-a", &shared), 1)
			.unwrap();
		store
			.insert_remote_item("acct", &test_item_meta("item-b", &shared), 2)
			.unwrap();

		assert!(
			store
				.has_other_live_content_reference(&shared, "item-a")
				.unwrap(),
			"item-b 仍存活时 item-a 的删除不得清掉共享 blob"
		);

		assert!(store.soft_delete_item("acct", "item-b", 3).unwrap());
		assert!(
			!store
				.has_other_live_content_reference(&shared, "item-a")
				.unwrap(),
			"除被删 item 之外没有存活引用时才允许清理 blob"
		);

		// item-b 视角：item-a 仍存活，必须保留。
		assert!(store
			.has_other_live_content_reference(&shared, "item-b")
			.unwrap());
		// 两个 item 都软删除后，谁再删都不应保留 blob。
		assert!(store.soft_delete_item("acct", "item-a", 4).unwrap());
		assert!(!store
			.has_other_live_content_reference(&shared, "item-b")
			.unwrap());
	}

	// -----------------------------------------------------------------------
	// F12：入站元数据上限 + 历史行数保留
	// -----------------------------------------------------------------------

	fn limit_meta(item_id: &str) -> ItemMeta {
		use crate::model::{ItemContent, ItemPreview};
		ItemMeta {
			ty: "ItemMeta".to_string(),
			item_id: item_id.to_string(),
			kind: ItemKind::FileList,
			created_ts_ms: 1,
			source_device_id: "dev-a".to_string(),
			source_device_name: None,
			size_bytes: 10,
			preview: ItemPreview::default(),
			content: ItemContent {
				mime: "application/x-clipbridge-filelist+json".to_string(),
				sha256: "a".repeat(64),
				total_bytes: 10,
			},
			files: Vec::new(),
			expires_ts_ms: None,
		}
	}

	fn limit_file(file_id: &str, rel_name: &str) -> FileMeta {
		FileMeta {
			file_id: file_id.to_string(),
			rel_name: rel_name.to_string(),
			size_bytes: 1,
			sha256: None,
			local_path: None,
		}
	}

	/// 边界：恰好等于上限必须接受，超过 1 字节必须拒绝；ID 白名单只允许
	/// 可打印 ASCII 且不含路径分隔符。
	#[test]
	fn inbound_meta_limits_accept_boundaries_and_reject_oversize() {
		// 恰好达到所有单字段上限：128 / 128 / 128 / 512 / 1 个文件。
		let mut meta = limit_meta(&"i".repeat(MAX_ITEM_META_ID_BYTES));
		meta.source_device_id = "d".repeat(MAX_ITEM_META_ID_BYTES);
		meta.files = vec![limit_file(
			&"f".repeat(MAX_ITEM_META_ID_BYTES),
			&"r".repeat(MAX_ITEM_META_REL_NAME_BYTES),
		)];
		assert!(validate_inbound_item_meta(&meta).is_ok());

		// files.len() 恰好 256 可以接受。
		meta.files = (0..MAX_ITEM_META_FILES)
			.map(|i| limit_file(&format!("f{i}"), "r.txt"))
			.collect();
		assert!(validate_inbound_item_meta(&meta).is_ok());
		meta.files.push(limit_file("f-extra", "r.txt"));
		assert_eq!(
			validate_inbound_item_meta(&meta).unwrap_err().kind,
			MetaLimitKind::TooManyFiles
		);

		// 单字段 +1 字节必须拒绝。
		let mut meta = limit_meta(&"i".repeat(MAX_ITEM_META_ID_BYTES + 1));
		assert_eq!(
			validate_inbound_item_meta(&meta).unwrap_err().kind,
			MetaLimitKind::ItemIdLength
		);
		meta.item_id = "ok".to_string();
		meta.source_device_id = "d".repeat(MAX_ITEM_META_ID_BYTES + 1);
		assert_eq!(
			validate_inbound_item_meta(&meta).unwrap_err().kind,
			MetaLimitKind::DeviceIdLength
		);
		meta.source_device_id = "dev".to_string();
		meta.files = vec![limit_file(&"f".repeat(MAX_ITEM_META_ID_BYTES + 1), "r")];
		assert_eq!(
			validate_inbound_item_meta(&meta).unwrap_err().kind,
			MetaLimitKind::FileIdLength
		);
		meta.files = vec![limit_file(
			"f",
			&"r".repeat(MAX_ITEM_META_REL_NAME_BYTES + 1),
		)];
		assert_eq!(
			validate_inbound_item_meta(&meta).unwrap_err().kind,
			MetaLimitKind::RelNameLength
		);
	}

	/// ID 白名单：控制字符 / 路径分隔符 / `:` 都拒绝（不记录对端字符串，只报原因）。
	#[test]
	fn inbound_meta_id_whitelist_rejects_control_and_path_chars() {
		for bad in ["a/b", "a\\b", "C:evil", "evil\u{0}", "evil\u{1f}", "联想"] {
			let mut meta = limit_meta(bad);
			let err = validate_inbound_item_meta(&meta).unwrap_err();
			assert_eq!(err.kind, MetaLimitKind::ItemIdChars, "item_id={bad:?}");
			meta.item_id = "ok".to_string();
			meta.source_device_id = bad.to_string();
			assert_eq!(
				validate_inbound_item_meta(&meta).unwrap_err().kind,
				MetaLimitKind::DeviceIdChars,
				"device_id={bad:?}"
			);
			meta.source_device_id = "dev".to_string();
			meta.files = vec![limit_file(bad, "r.txt")];
			assert_eq!(
				validate_inbound_item_meta(&meta).unwrap_err().kind,
				MetaLimitKind::FileIdChars,
				"file_id={bad:?}"
			);
		}
	}

	/// `preview` 的序列化大小边界：恰好 64 KiB 接受，+1 字节拒绝。
	#[test]
	fn inbound_meta_preview_serialized_size_boundary() {
		use crate::model::ItemPreview;

		let overhead = serde_json::to_vec(&ItemPreview {
			text: Some(String::new()),
			..Default::default()
		})
		.unwrap()
		.len();
		let exact = MAX_ITEM_META_PREVIEW_BYTES - overhead;

		let mut meta = limit_meta("item-preview");
		meta.preview.text = Some("x".repeat(exact));
		assert!(validate_inbound_item_meta(&meta).is_ok());

		meta.preview.text = Some("x".repeat(exact + 1));
		assert_eq!(
			validate_inbound_item_meta(&meta).unwrap_err().kind,
			MetaLimitKind::PreviewTooLarge
		);

		// 远大于上限的 text 走“长度下界”快速拒绝，不做 JSON 转义。
		meta.preview.text = Some("x".repeat(MAX_ITEM_META_PREVIEW_BYTES * 2));
		assert_eq!(
			validate_inbound_item_meta(&meta).unwrap_err().kind,
			MetaLimitKind::PreviewTooLarge
		);
	}

	/// 总逻辑大小：每个字段都在上限内，但合起来超过 256 KiB 仍必须拒绝。
	#[test]
	fn inbound_meta_total_size_cap_rejects_oversize_aggregate() {
		let mut meta = limit_meta("item-total");
		meta.preview.text = Some("p".repeat(60 * 1024));
		meta.source_device_name = Some("n".repeat(200 * 1024));
		// 单字段都合法：text < 64 KiB、device_name 无独立上限、文件数为 0。
		assert_eq!(
			validate_inbound_item_meta(&meta).unwrap_err().kind,
			MetaLimitKind::TotalTooLarge
		);
	}

	/// 纵深防御：即使绕过 actor 直接调用 `insert_remote_item`，超限元数据也不得落库。
	#[test]
	fn insert_remote_item_rejects_oversize_meta() {
		let dir = tempfile::tempdir().unwrap();
		let mut store = Store::open(dir.path()).unwrap();
		let meta = limit_meta(&"i".repeat(MAX_ITEM_META_ID_BYTES + 1));

		let err = store.insert_remote_item("acct", &meta, 1).unwrap_err();
		assert!(
			err.to_string().contains("item_id_length"),
			"unexpected error: {err:#}"
		);

		let items: i64 = store
			.conn
			.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
			.unwrap();
		let history: i64 = store
			.conn
			.query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0))
			.unwrap();
		assert_eq!((items, history), (0, 0), "被拒绝的元数据不得写入任何表");
	}
}
