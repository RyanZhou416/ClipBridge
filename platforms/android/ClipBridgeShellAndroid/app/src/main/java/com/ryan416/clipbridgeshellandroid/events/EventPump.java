package com.ryan416.clipbridgeshellandroid.events;

import android.util.Log;

import org.json.JSONObject;

import java.util.concurrent.BlockingQueue;
import java.util.concurrent.LinkedBlockingQueue;

/**
 * 事件泵：Core 回调线程（C 侧 cb-event-pump）→ 无锁队列 → 单消费者强类型分发。
 *
 * <p>契约（§4.5.6 / §4.8.5）：</p>
 * <ul>
 *   <li>事件外层固定为 {@code {instance_id, seq, ts_ms, type, payload}}；缺 type / payload 不是对象的事件整条丢弃；</li>
 *   <li>事件类型**精确匹配**（区分大小写），本类不做任何归一化；</li>
 *   <li>{@code instance_id} 与当前 Core 实例不符的事件整条丢弃（关停/重建后旧实例事件不得落到投影）；</li>
 *   <li>seq 缺口只计数 + 打日志（增量补拉的 after_seq 查询由 G7 提供，届时再接）。</li>
 * </ul>
 */
public class EventPump {
	private static final String TAG = "CB.EventPump";

	public interface Handler {
		void handle(JSONObject envelope);
	}

	private final BlockingQueue<String> queue = new LinkedBlockingQueue<>();
	private final Handler handler;

	private Thread thread;
	private volatile boolean running = false;

	// 实例/水位：setCoreInstance 在服务线程写，消费循环读
	private final Object instanceLock = new Object();
	private String instanceId = "";
	private long lastSeq = 0;
	private boolean hasSeq = false;
	private boolean accepting = false;
	private long sequenceGapCount = 0;

	public EventPump(Handler handler) {
		this.handler = handler;
	}

	/**
	 * cb_init 成功后由 ForegroundService 调用：接管本次实例标识与事件水位。
	 *
	 * @param instanceId cb_init 返回的 instance_id（每次 init 都不同）
	 * @param eventSeq   cb_init 返回的 event_seq（已转发事件条数起点）
	 */
	public void setCoreInstance(String instanceId, long eventSeq) {
		synchronized (instanceLock) {
			this.instanceId = instanceId == null ? "" : instanceId;
			this.lastSeq = eventSeq;
			this.hasSeq = eventSeq > 0;
			this.accepting = true;
			this.sequenceGapCount = 0;
		}
		Log.i(TAG, "accepting events for instance_id=" + (this.instanceId.isEmpty() ? "(none)" : this.instanceId)
			+ " event_seq=" + eventSeq);
	}

	/** Core 关停后调用：之后到达的旧实例事件全部丢弃。 */
	public void clearCoreInstance() {
		synchronized (instanceLock) {
			instanceId = "";
			lastSeq = 0;
			hasSeq = false;
			accepting = false;
		}
	}

	public long getSequenceGapCount() {
		synchronized (instanceLock) {
			return sequenceGapCount;
		}
	}

	/** CoreEventSink.onCoreEvent(json) 调用这里（在 FFI 回调线程上，只入队不阻塞）。 */
	public void post(String json) {
		if (!running) return;
		queue.offer(json);
	}

	public void start() {
		if (running) return;
		running = true;

		thread = new Thread(() -> {
			Log.i(TAG, "EventPump Started.");
			while (running) {
				try {
					String json = queue.take();
					JSONObject env = parseEnvelope(json);
					if (env == null) continue;
					if (!acceptSequence(env)) continue;

					try {
						handler.handle(env);
					} catch (Throwable t) {
						// 单个事件的投影失败不得阻断事件泵
						Log.e(TAG, "event handler failed: " + env.optString("type", "?"), t);
					}
				} catch (InterruptedException ie) {
					// allow exit
				} catch (Throwable t) {
					Log.e(TAG, "Event parse/handle error", t);
				}
			}
			Log.i(TAG, "EventPump Stopped.");
		}, "CB-EventPump");

		thread.start();
	}

	public void stop() {
		running = false;
		if (thread != null) {
			thread.interrupt();
			thread = null;
		}
		queue.clear();
	}

	/**
	 * 固定信封校验：必须能解析成对象、必须有非空 type、payload 必须是 JSON 对象，
	 * 且 §4.5.6 的实例字段齐全（instance_id / seq / ts_ms）。
	 * 返回 null 表示该事件应整条丢弃。
	 */
	private static JSONObject parseEnvelope(String json) {
		try {
			JSONObject env = new JSONObject(json);
			String type = env.optString("type", "");
			if (type.isEmpty()) {
				Log.w(TAG, "dropped event without 'type'");
				return null;
			}
			if (!env.has("instance_id") || !env.has("seq") || !env.has("ts_ms")) {
				Log.w(TAG, "dropped " + type + ": envelope is missing instance_id/seq/ts_ms");
				return null;
			}
			if (!(env.opt("payload") instanceof JSONObject)) {
				Log.w(TAG, "dropped " + type + ": payload is missing or not a json object");
				return null;
			}
			return env;
		} catch (Throwable t) {
			Log.e(TAG, "dropped malformed event json", t);
			return null;
		}
	}

	/** 实例归属校验 + seq 水位维护；返回 false 表示整条丢弃。 */
	private boolean acceptSequence(JSONObject env) {
		synchronized (instanceLock) {
			if (!accepting) {
				Log.w(TAG, "dropped event before the core instance was registered: " + env.optString("type", "?"));
				return false;
			}

			String eventInstance = env.optString("instance_id", "");
			if (!instanceId.equals(eventInstance)) {
				Log.w(TAG, "dropped event from stale instance '" + eventInstance + "' (current '" + instanceId + "')");
				return false;
			}

			long seq = env.optLong("seq", -1L);
			if (hasSeq && seq > lastSeq + 1) {
				sequenceGapCount++;
				Log.w(TAG, "event seq gap: expected " + (lastSeq + 1) + " got " + seq
					+ " (type=" + env.optString("type", "?") + ")");
			}
			if (seq > lastSeq) {
				lastSeq = seq;
				hasSeq = true;
			}
			return true;
		}
	}
}
