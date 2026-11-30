package com.ryan416.clipbridgeshellandroid.service;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ServiceInfo;
import android.os.IBinder;
import android.util.Log;

import androidx.annotation.Nullable;
import androidx.core.app.NotificationCompat;

import com.ryan416.clipbridgeshellandroid.R;
import com.ryan416.clipbridgeshellandroid.clipboard.ClipboardApplyService;
import com.ryan416.clipbridgeshellandroid.clipboard.ClipboardWatcher;
import com.ryan416.clipbridgeshellandroid.clipboard.IngestTracker;
import com.ryan416.clipbridgeshellandroid.core.CoreEventSink;
import com.ryan416.clipbridgeshellandroid.core.CoreInterop;
import com.ryan416.clipbridgeshellandroid.events.ContentFetchAwaiter;
import com.ryan416.clipbridgeshellandroid.events.CoreEventRouter;
import com.ryan416.clipbridgeshellandroid.events.EventPump;

/**
 * 前台服务：装配 Core + 事件泵 + 采集/应用链路。
 *
 * <p>契约相关（§4.8.1）：每次 {@code cb_init} 都返回全新的 {@code instance_id}；
 * 外壳持久化上一次的值，<b>首次或变化</b>即丢弃全部本地投影（content awaiter、ingest 账本）
 * 并让事件泵按新的 {@code event_seq} 重建事件水位。</p>
 */
public class ForegroundService extends Service {
	private static final String TAG = "CB.Service";
	private static final String CHANNEL_ID = "clipbridge_foreground";
	private static final int NOTIF_ID = 1001;

	// 与 CoreConfig 共用同一个 SharedPreferences 文件，避免多份设置源
	private static final String PREF_NAME = "core_prefs";
	private static final String KEY_CORE_INSTANCE_ID = "core_instance_id";

	private ClipboardWatcher clipboardWatcher;
	private IngestTracker ingestTracker;
	private CoreInterop core;
	private ContentFetchAwaiter awaiter;
	private ClipboardApplyService applyService;
	private EventPump eventPump;
	private CoreEventRouter router;
	private CoreInterop.CoreEventListener listener;
	// 已交给事件泵的实例标识（避免重复到计时把 seq 水位回退）
	private String pumpInstanceId = null;

	private final CoreEventSink sink = json -> {
		if (eventPump != null) eventPump.post(json);
	};

	@Override
	public void onCreate() {
		super.onCreate();
		Log.i(TAG, "onCreate");
		ensureNotificationChannel();

		Notification notification = buildNotification("ClipBridge Running", "Shizuku Mode Active");
		if (android.os.Build.VERSION.SDK_INT >= 34) {
			startForeground(NOTIF_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC);
		} else {
			startForeground(NOTIF_ID, notification);
		}
	}

	@Override
	public int onStartCommand(Intent intent, int flags, int startId) {
		Log.i(TAG, "onStartCommand");

		if (awaiter == null) awaiter = new ContentFetchAwaiter();
		if (ingestTracker == null) ingestTracker = new IngestTracker();
		if (listener == null) listener = sink::onCoreEvent;

		if (core == null) core = new CoreInterop();
		if (!core.isReady()) {
			Log.i(TAG, "Initializing Core...");

			// Core Init
			String configJson = com.ryan416.clipbridgeshellandroid.core.CoreConfig.build(getApplicationContext());
			String resultJson = core.init(configJson, listener);
			Log.i(TAG, "Core init result: " + resultJson);

			if (!core.isReady()) {
				// init 返回 ok:false（例如缺少凭据 / 路径不可写）：必须显式失败，不能假装核心已就绪。
				// 不创建 watcher/applyService，这样下一次 onStartCommand 会重新尝试 init。
				String code = core.getLastInitErrorCode();
				String message = core.getLastInitErrorMessage();
				Log.e(TAG, "Core init FAILED: code=" + code + " message=" + message);
				updateNotification("ClipBridge 初始化失败", code + ": " + message);
				return START_STICKY;
			}
		}

		// 先创建 ClipboardWatcher，再把它注入 ClipboardApplyService：
		// 旧顺序把 null watcher 传了进去，applyItemToClipboard 里的 markNextChangeSuppressed 必然 NPE。
		if (clipboardWatcher == null) {
			clipboardWatcher = new ClipboardWatcher(getApplicationContext(), core, ingestTracker);

			new android.os.Handler(android.os.Looper.getMainLooper()).postDelayed(() -> {
				if (clipboardWatcher != null) {
					Log.i(TAG, "Delayed start of ClipboardWatcher...");
					clipboardWatcher.start();
				}
			}, 500); // 延迟 500ms
		}

		// Apply Service（此时 clipboardWatcher 一定非空）
		if (applyService == null) {
			applyService = new ClipboardApplyService(getApplicationContext(), clipboardWatcher, core, awaiter);
		}

		if (router == null) {
			// origin=local 由 ApplyService 自行跳过（本机内容已在系统剪贴板里）
			router = new CoreEventRouter(awaiter, ingestTracker, (meta, local) -> applyService.onItemMeta(meta, local));
		}

		if (eventPump == null) {
			eventPump = new EventPump(router);
			eventPump.start();
		}

		// 事件泵必须知道“哪个 Core 实例 + 从哪个 seq 起算”（§4.5.6）
		syncCoreInstance();

		return START_STICKY;
	}

	/**
	 * 让事件泵接管当前 Core 实例，并在 {@code instance_id} 首次出现/变化时丢弃本地投影。
	 *
	 * <p>本地投影 = ContentFetchAwaiter 的等待者/早到缓存 + IngestTracker 的 pending 与去重水位。
	 * 旧实例的 transfer 不会再有结果事件，旧 pending 也不会再被结算，留着只会污染新实例。</p>
	 */
	private void syncCoreInstance() {
		if (core == null || eventPump == null) return;

		String instanceId = core.getInstanceId();
		long eventSeq = core.getEventSeq();

		if (instanceId.equals(pumpInstanceId)) {
			return;
		}

		eventPump.setCoreInstance(instanceId, eventSeq);
		pumpInstanceId = instanceId;

		SharedPreferences prefs = getSharedPreferences(PREF_NAME, Context.MODE_PRIVATE);
		String previous = prefs.getString(KEY_CORE_INSTANCE_ID, null);
		boolean firstRun = previous == null || previous.isEmpty();
		boolean changed = !firstRun && !previous.equals(instanceId);

		if (!firstRun && !changed) {
			return;
		}

		if (awaiter != null) {
			awaiter.clear();
		}
		if (ingestTracker != null) {
			ingestTracker.clear();
		}
		prefs.edit().putString(KEY_CORE_INSTANCE_ID, instanceId).apply();
		Log.i(TAG, (firstRun ? "core instance_id recorded: " : "core instance_id changed: ") + instanceId
			+ " (event_seq=" + eventSeq + ") -> local projections cleared");
	}

	@Override
	public void onDestroy() {
		Log.i(TAG, "onDestroy");
		if (clipboardWatcher != null) { clipboardWatcher.stop(); clipboardWatcher = null; }
		if (eventPump != null) {
			// 先停止接收，再丢弃实例绑定：关停后到达的旧实例事件必须整条丢弃
			eventPump.clearCoreInstance();
			eventPump.stop();
			eventPump = null;
		}
		pumpInstanceId = null;
		if (applyService != null) { applyService.shutdown(); applyService = null; }
		if (awaiter != null) { awaiter.clear(); awaiter = null; }
		if (router != null) { router = null; }
		super.onDestroy();
	}

	@Nullable
	@Override
	public IBinder onBind(Intent intent) { return null; }

	private void ensureNotificationChannel() {
		NotificationChannel channel = new NotificationChannel(CHANNEL_ID, "ClipBridge", NotificationManager.IMPORTANCE_LOW);
		NotificationManager nm = getSystemService(NotificationManager.class);
		if (nm != null) nm.createNotificationChannel(channel);
	}

	/** 前台通知已由 onCreate 的 startForeground 建立，这里只更新文案（用于暴露 init 失败）。 */
	private void updateNotification(String title, String text) {
		NotificationManager nm = getSystemService(NotificationManager.class);
		if (nm != null) nm.notify(NOTIF_ID, buildNotification(title, text));
	}

	private Notification buildNotification(String title, String text) {
		return new NotificationCompat.Builder(this, CHANNEL_ID)
			.setSmallIcon(R.mipmap.ic_launcher)
			.setContentTitle(title)
			.setContentText(text)
			.setOngoing(true)
			.build();
	}
}
