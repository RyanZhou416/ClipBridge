// cb_core/src/planes/net/cmd.rs
//
// t34（G4b）：从 `cb_core/src/net/` 整体迁入 `planes::net`（纯移动，零行为变更）。
//
// t27（G4a）机械拆分：NetManager 命令面（§4.4.3 消息即接口；跨执行体只传消息）。

use tokio::sync::oneshot;

use crate::api::PeerStatus;

#[derive(Debug)]
pub enum NetCmd {
	BroadcastMeta(Box<crate::model::ItemMeta>),
	GetPeers(oneshot::Sender<Vec<PeerStatus>>),
	Shutdown,
	/// 发起内容拉取请求 (Core -> Session)
	EnsureContentCached {
		item_id: String,
		// FileList 需要指定 file_id，Image/Text 为 None
		file_id: Option<String>,
		// 强制重传？通常 false
		force: bool,
		// 返回 transfer_id (即 req_id)
		reply: oneshot::Sender<anyhow::Result<String>>,
	},

	/// 取消传输
	CancelTransfer {
		transfer_id: String,
	},

	/// 广播删除：从所有设备删除指定 item
	BroadcastDelete {
		item_id: String,
	},
}
