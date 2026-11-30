// cb_core/src/store/peers.rs
//
// t16 机械拆分：本文件内容从 store.rs 按 §4.3.1 **原样搬来**（纯移动，零行为变更）。
// 归属：trusted_peers 指纹与 peer_rules 共享策略。

use super::*;

impl Store {
	/// 获取已保存的设备指纹
	pub fn get_peer_fingerprint(
		&self,
		account_uid: &str,
		device_id: &str,
	) -> anyhow::Result<Option<String>> {
		let res: Option<String> = self.conn.query_row(
            "SELECT fingerprint_sha256 FROM trusted_peers WHERE account_uid=?1 AND device_id=?2",
            params![account_uid, device_id],
            |r| r.get(0),
        ).optional()?;
		Ok(res)
	}

	/// 保存/更新设备指纹 (TOFU pinning)
	pub fn save_peer_fingerprint(
		&mut self,
		account_uid: &str,
		device_id: &str,
		fingerprint: &str,
		now_ms: i64,
	) -> anyhow::Result<()> {
		self.conn.execute(
            "INSERT OR REPLACE INTO trusted_peers (account_uid, device_id, fingerprint_sha256, updated_at_ms) VALUES (?1, ?2, ?3, ?4)",
            params![account_uid, device_id, fingerprint, now_ms]
        )?;
		Ok(())
	}

	/// 删除设备指纹（用于重新配对）
	pub fn delete_peer_fingerprint(
		&mut self,
		account_uid: &str,
		device_id: &str,
	) -> anyhow::Result<()> {
		self.conn.execute(
			"DELETE FROM trusted_peers WHERE account_uid=?1 AND device_id=?2",
			params![account_uid, device_id],
		)?;
		Ok(())
	}

	/// 获取或创建默认的 PeerRule（如果不存在则创建默认值）
	pub fn get_or_create_peer_rule(
		&mut self,
		account_uid: &str,
		device_id: &str,
		now_ms: i64,
	) -> anyhow::Result<PeerRule> {
		// 先尝试查询
		let existing: Option<(bool, bool, i64)> = self.conn.query_row(
            "SELECT share_to_peer, accept_from_peer, updated_at_ms FROM peer_rules WHERE account_uid=?1 AND device_id=?2",
            params![account_uid, device_id],
            |r| Ok((r.get::<_, i32>(0)? != 0, r.get::<_, i32>(1)? != 0, r.get(2)?)),
        ).optional()?;

		if let Some((share_to, accept_from, updated_at)) = existing {
			Ok(PeerRule {
				account_uid: account_uid.to_string(),
				device_id: device_id.to_string(),
				share_to_peer: share_to,
				accept_from_peer: accept_from,
				updated_at_ms: updated_at,
			})
		} else {
			// 创建默认规则（默认都允许）
			let rule = PeerRule {
				account_uid: account_uid.to_string(),
				device_id: device_id.to_string(),
				share_to_peer: true,
				accept_from_peer: true,
				updated_at_ms: now_ms,
			};
			self.upsert_peer_rule(&rule)?;
			Ok(rule)
		}
	}

	/// 更新或插入 PeerRule
	pub fn upsert_peer_rule(&mut self, rule: &PeerRule) -> anyhow::Result<()> {
		self.conn.execute(
            "INSERT OR REPLACE INTO peer_rules (account_uid, device_id, share_to_peer, accept_from_peer, updated_at_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                rule.account_uid,
                rule.device_id,
                i32::from(rule.share_to_peer),
                i32::from(rule.accept_from_peer),
                rule.updated_at_ms
            ]
        )?;
		Ok(())
	}

	/// 获取 PeerRule（如果不存在返回 None）
	///
	/// 授权路径（`SessionActor::load_peer_rule`）必须继续使用**写连接**，见那里的
	/// 注释；只读池上的同名查询只用于 `list_peers` 展示。
	pub fn get_peer_rule(
		&self,
		account_uid: &str,
		device_id: &str,
	) -> anyhow::Result<Option<PeerRule>> {
		query_peer_rule(&self.conn, account_uid, device_id)
	}

	/// 列出所有 PeerRule（用于调试或迁移）
	pub fn list_peer_rules(&self, account_uid: &str) -> anyhow::Result<Vec<PeerRule>> {
		let mut stmt = self.conn.prepare(
            "SELECT device_id, share_to_peer, accept_from_peer, updated_at_ms FROM peer_rules WHERE account_uid=?1"
        )?;
		let rows = stmt.query_map([account_uid], |r| {
			Ok(PeerRule {
				account_uid: account_uid.to_string(),
				device_id: r.get(0)?,
				share_to_peer: r.get::<_, i32>(1)? != 0,
				accept_from_peer: r.get::<_, i32>(2)? != 0,
				updated_at_ms: r.get(3)?,
			})
		})?;

		let mut rules = Vec::new();
		for row in rows {
			rules.push(row?);
		}
		Ok(rules)
	}
}
