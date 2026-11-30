package com.ryan416.clipbridgeshellandroid.events;

import android.util.Log;

import com.ryan416.clipbridgeshellandroid.clipboard.IngestTracker;

import org.json.JSONObject;

/**
 * 事件分发：只认固定信封（{@link EventPump} 已完成信封校验）里的**精确**事件类型。
 *
 * <p>目录与载荷（§4.5.6）：</p>
 * <ul>
 *   <li>{@code ITEM_META_ADDED {meta, origin}}：origin=local 时提交 ingest 账本，再交给上层应用层；</li>
 *   <li>{@code CONTENT_CACHED {request_id, transfer_id, local_ref}}：解析 local_ref → 完成 awaiter；</li>
 *   <li>{@code TRANSFER_FAILED {transfer_id, code, message?}} / {@code TRANSFER_CANCELLED {transfer_id}}：失败/取消 awaiter；</li>
 *   <li>{@code INGEST_REJECTED {request_id, code, message?}}：丢弃对应 pending（不推进去重）；</li>
 *   <li>其余（CORE_PHASE / CORE_ERROR / PEER_* / TRANSFER_PROGRESS / BACKPRESSURE）：只记日志。</li>
 * </ul>
 *
 * <p>已删除的旧兼容：额外的 item 别名事件、顶层 meta 兜底、
 * “payload 本体就是 meta”兜底、{@code TRANSFER_FAILED.payload.detail.transfer_id} 兜底。</p>
 */
public class CoreEventRouter implements EventPump.Handler {
	private static final String TAG = "CB.EventRouter";

	public interface MetaListener {
		/**
		 * @param meta  ItemMeta 对象（payload.meta）
		 * @param local 是否 origin=local（本机复制的回显）
		 */
		void onItemMeta(JSONObject meta, boolean local);
	}

	private final ContentFetchAwaiter awaiter;
	private final IngestTracker ingestTracker;
	private final MetaListener metaListener;

	public CoreEventRouter(ContentFetchAwaiter awaiter, IngestTracker ingestTracker, MetaListener metaListener) {
		this.awaiter = awaiter;
		this.ingestTracker = ingestTracker;
		this.metaListener = metaListener;
	}

	@Override
	public void handle(JSONObject env) {
		String type = env.optString("type", "");
		JSONObject payload = env.optJSONObject("payload");
		if (payload == null) {
			// EventPump 已保证 payload 是对象；这里只是防御
			Log.w(TAG, "dropped " + type + ": payload missing");
			return;
		}

		switch (type) {
			case "ITEM_META_ADDED":
				handleItemMetaAdded(payload);
				break;
			case "CONTENT_CACHED":
				handleContentCached(payload);
				break;
			case "TRANSFER_FAILED":
				handleTransferFailed(payload);
				break;
			case "TRANSFER_CANCELLED":
				handleTransferCancelled(payload);
				break;
			case "INGEST_REJECTED":
				handleIngestRejected(payload);
				break;
			case "CORE_ERROR": {
				Log.w(TAG, "CORE_ERROR code=" + payload.optString("code", "?")
					+ " scope=" + payload.optString("scope", "?")
					+ " retryable=" + payload.optBoolean("retryable", false)
					+ " affects_session=" + payload.optBoolean("affects_session", false)
					+ " message=" + payload.optString("message", ""));
				break;
			}
			case "CORE_PHASE": {
				Log.i(TAG, "CORE_PHASE " + payload.optString("phase", "?")
					+ (payload.has("step") ? " / " + payload.optString("step", "") : ""));
				break;
			}
			case "BACKPRESSURE": {
				Log.w(TAG, "BACKPRESSURE target=" + payload.optString("target", "?")
					+ " dropped=" + payload.optLong("dropped", 0L)
					+ " reason=" + payload.optString("reason", ""));
				break;
			}
			case "TRANSFER_PROGRESS": {
				Log.d(TAG, "TRANSFER_PROGRESS transfer_id=" + payload.optString("transfer_id", "?")
					+ " bytes=" + payload.optLong("bytes_done", 0L) + "/" + payload.optLong("bytes_total", 0L));
				break;
			}
			case "PEER_ONLINE":
			case "PEER_OFFLINE":
			case "PEER_CHANGED":
			case "PEER_REQUIRES_ATTENTION":
				Log.d(TAG, type + " device_id=" + payload.optString("device_id", "?"));
				break;
			default:
				Log.d(TAG, "ignored event type: " + type);
				break;
		}
	}

	private void handleItemMetaAdded(JSONObject payload) {
		JSONObject meta = payload.optJSONObject("meta");
		if (meta == null) {
			Log.w(TAG, "ITEM_META_ADDED without payload.meta");
			return;
		}

		boolean local = "local".equals(payload.optString("origin", ""));

		// origin=local 是 ingest 的唯一成功出口：此时才推进连续去重状态（§4.5.6）。
		if (local) {
			String committed = ingestTracker.commitNext();
			if (committed == null) {
				Log.d(TAG, "ITEM_META_ADDED(origin=local) with no pending ingest (external/local-origin production)");
			}
		}

		if (metaListener != null) {
			metaListener.onItemMeta(meta, local);
		}
	}

	private void handleContentCached(JSONObject payload) {
		String transferId = payload.optString("transfer_id", "");
		JSONObject localRef = payload.optJSONObject("local_ref");
		if (transferId.isEmpty() || localRef == null) {
			Log.w(TAG, "CONTENT_CACHED missing transfer_id/local_ref");
			return;
		}

		String textUtf8 = localRef.optString("text_utf8", "");
		String localPath = localRef.optString("local_path", "");
		String mime = localRef.optString("mime", "");

		awaiter.complete(new ContentFetchAwaiter.Result(
			transferId,
			textUtf8.isEmpty() ? null : textUtf8,
			localPath.isEmpty() ? null : localPath,
			mime.isEmpty() ? null : mime));
	}

	private void handleTransferFailed(JSONObject payload) {
		String transferId = payload.optString("transfer_id", "");
		if (transferId.isEmpty()) {
			Log.w(TAG, "TRANSFER_FAILED missing transfer_id");
			return;
		}

		String code = payload.optString("code", "");
		String message = payload.optString("message", "");
		String reason = code.isEmpty() ? message : (message.isEmpty() ? code : code + ": " + message);
		if (reason.isEmpty()) {
			reason = "TRANSFER_FAILED";
		}

		awaiter.fail(transferId, reason);
	}

	private void handleTransferCancelled(JSONObject payload) {
		String transferId = payload.optString("transfer_id", "");
		if (transferId.isEmpty()) {
			Log.w(TAG, "TRANSFER_CANCELLED missing transfer_id");
			return;
		}
		// 取消是终态：让等待方立即返回，不要挂到 10s 超时。
		awaiter.fail(transferId, "TRANSFER_CANCELLED");
	}

	private void handleIngestRejected(JSONObject payload) {
		String requestId = payload.optString("request_id", "");
		String code = payload.optString("code", "");
		String message = payload.optString("message", "");

		boolean matched = ingestTracker.reject(requestId.isEmpty() ? null : requestId);
		Log.w(TAG, "INGEST_REJECTED request_id=" + (requestId.isEmpty() ? "(none)" : requestId)
			+ " code=" + code + " message=" + message + " pendingMatched=" + matched);
	}
}
