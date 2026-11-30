package com.ryan416.clipbridgeshellandroid.clipboard;

import android.content.ClipData;
import android.content.Context;
import android.os.Handler;
import android.os.Looper;

import android.util.Log;

import com.ryan416.clipbridgeshellandroid.core.CoreInterop;
import com.ryan416.clipbridgeshellandroid.shizuku.ShizukuClipboardManager;

import org.json.JSONObject;

/**
 * 剪贴板采集（Shizuku 通道）。
 *
 * <p>
 * ingest 是**异步**语义（§4.5.1）：{@code ingestLocalCopy} 只拿 {@code request_id}，
 * 连续去重状态由 {@link IngestTracker} 在 {@code ITEM_META_ADDED(origin=local)} 事件到达时推进；
 * {@code INGEST_REJECTED{request_id}} 到达时丢弃 pending、不推进去重（同一内容下次仍会重试）。
 * 因此本类**不再**在命令返回后更新去重状态——那样会把被 Core 拒绝的内容误判为已采集。
 * </p>
 */
public class ClipboardWatcher {
	private static final String TAG = "CB.ShizukuWatcher";
	private final Context context;
	private final CoreInterop core;
	private final IngestTracker ingestTracker;

	// 用于切主线程
	private final Handler mainHandler = new Handler(Looper.getMainLooper());

	private final android.content.IOnPrimaryClipChangedListener.Stub listener = new android.content.IOnPrimaryClipChangedListener.Stub() {
		@Override
		public void dispatchPrimaryClipChanged() {
			Log.d(TAG, "Shizuku callback: Clipboard Changed!");
			// AIDL 回调在 Binder 线程，切到主线程处理
			mainHandler.post(() -> readClipboard());
		}
	};


	public ClipboardWatcher(Context context, CoreInterop core, IngestTracker ingestTracker) {
		this.context = context;
		this.core = core;
		this.ingestTracker = ingestTracker;
	}

	public void start() {
		Log.i(TAG, "Registering Shizuku Listener...");
		// 注册监听
		ShizukuClipboardManager.addPrimaryClipChangedListener(listener, context.getPackageName());

		// 启动时先读一次，防止漏掉启动前的复制
		mainHandler.post(() -> readClipboard());
	}

	public void stop() {
		Log.i(TAG, "Unregistering Shizuku Listener...");
		ShizukuClipboardManager.removePrimaryClipChangedListener(listener, context.getPackageName());
	}

	private void readClipboard() {
		try {
			ClipData clip = ShizukuClipboardManager.getPrimaryClip(context.getPackageName());
			if (clip == null || clip.getItemCount() == 0) return;

			CharSequence cs = clip.getItemAt(0).coerceToText(context);
			if (cs == null) return;

			String currentText = cs.toString();

			if (currentText.isEmpty()) return;

			// 连续去重：只与“已被 Core 事件确认落库”的文本比较（命令返回不代表已落库）
			if (currentText.equals(ingestTracker.getLastCommittedText())) return;

			Log.i(TAG, "Ingesting text detected by Shizuku Listener. Len: " + currentText.length());

			// 此时我们在主线程，调用 Core 应该是安全的（命令立即返回 request_id）
			ingestText(currentText);
		} catch (Exception e) {
			Log.e(TAG, "Error reading clipboard via Shizuku", e);
		}
	}

	/** 供 ApplyService 调用，用于防止回环：把外壳自己写入的文本登记为已提交。 */
	public void markNextChangeSuppressed(String text) {
		ingestTracker.suppress(text);
	}

	private void ingestText(String text) {
		try {
			JSONObject snap = new JSONObject();
			snap.put("type", "ClipboardSnapshot");
			snap.put("ts_ms", System.currentTimeMillis());
			snap.put("share_mode", "local_only");
			snap.put("kind", "text");
			JSONObject textObj = new JSONObject();
			textObj.put("mime", "text/plain");
			textObj.put("utf8", text);
			snap.put("text", textObj);

			if (core == null || !core.isReady()) {
				Log.w(TAG, "Core not ready, skipping ingest.");
				return;
			}

			Log.d(TAG, "Calling nativeIngestLocalCopy...");
			CoreInterop.IngestAck ack = core.ingestLocalCopy(snap.toString());

			if (ack.accepted) {
				// 只登记 pending：去重状态等 ITEM_META_ADDED(origin=local) 推进
				ingestTracker.registerPending(ack.requestId, text);
				Log.i(TAG, "ingest accepted: request_id=" + (ack.requestId == null ? "(none)" : ack.requestId));
			} else if (ack.isShuttingDown()) {
				Log.w(TAG, "ingest rejected: core is shutting down (" + ack.errorCode + ")");
			} else {
				Log.w(TAG, "ingest rejected by core: code=" + ack.errorCode + " message=" + ack.message
					+ "（去重状态未推进，下次仍会重试）");
			}
		} catch (Throwable e) {
			Log.e(TAG, "Ingest failed (Java side)", e);
		}
	}
}
