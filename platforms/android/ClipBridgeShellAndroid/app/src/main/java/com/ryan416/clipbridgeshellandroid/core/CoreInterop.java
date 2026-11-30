package com.ryan416.clipbridgeshellandroid.core;

import android.util.Log;

import org.json.JSONObject;

/**
 * Core C ABI 的 Java 侧薄封装（envelope 解析 + 世代句柄透传）。
 *
 * <p>契约（§4.8.4 / §4.8.6 / §4.8.7）：</p>
 * <ul>
 *   <li>{@code cb_handle} 是 <b>uint64 世代索引</b>（{@code (index << 32) | generation}），
 *       不是指针：这里只用 {@code long} 承载 64 bit，绝不做指针语义；0 = 无效句柄。</li>
 *   <li>{@code cb_init} 成功返回
 *       {@code {"ok":true,"data":{"handle":"<u64 十进制字符串>","instance_id":"uuid","event_seq":0}}}；
 *       {@code instance_id} 交给上层（变化即清空本地事件投影）。</li>
 *   <li>{@code cb_shutdown} 幂等、按 envelope 解析（成功/失败都读 {@code ok}）。</li>
 *   <li>所有入口的同步返回只表达“入口层”结果；业务结果走固定信封事件。</li>
 * </ul>
 */
public class CoreInterop {
	private static final String TAG = "CB.Interop";

	static {
		// 先 load Rust 的 core-ffi，再 load JNI shim
		System.loadLibrary("core_ffi_android");
		System.loadLibrary("cb_jni");
	}

	/** 事件回调：json 是固定信封 {@code {instance_id,seq,ts_ms,type,payload}}，只在回调期间有效。 */
	public interface CoreEventListener {
		void onCoreEvent(String json);
	}

	/**
	 * Core 同步返回的入口层错误码（§4.7.1 的 FFI 子集；旧的 {@code *_FAILED}/{@code PANIC}/{@code CORE_SHUTDOWN} 已删除）。
	 */
	public static final class ErrorCode {
		/** 句柄为 0 / 世代失效 / 已关停：不得重试。 */
		public static final String CORE_SHUTTING_DOWN = "CORE_SHUTTING_DOWN";
		/** 入口层参数非法（JSON 语法/缺字段/未知枚举值）。 */
		public static final String INVALID_MESSAGE = "INVALID_MESSAGE";
		/** 能力未就绪（§4.7.1 稳定码表的一员；after_seq 接线后 FFI 已无发出点，映射表仍需认识它）。 */
		public static final String PROTOCOL_MISMATCH = "PROTOCOL_MISMATCH";
		/** 条目不存在。 */
		public static final String ITEM_NOT_FOUND = "ITEM_NOT_FOUND";
		/** 未分类内部错误（含被捕获的 panic）。 */
		public static final String INTERNAL_ERROR = "INTERNAL_ERROR";
		/** 解析失败的兜底值。 */
		public static final String UNKNOWN = "UNKNOWN";

		private ErrorCode() {
		}
	}

	/**
	 * {@code cb_ingest_local_copy} 的同步应答（命令语义）：只表达“是否接受 + request_id”，
	 * 业务结果（ITEM_META_ADDED / INGEST_REJECTED）走事件，调用方不得用返回值推进去重状态。
	 */
	public static final class IngestAck {
		public final boolean accepted;
		public final String requestId;
		public final String errorCode;
		public final String message;

		private IngestAck(boolean accepted, String requestId, String errorCode, String message) {
			this.accepted = accepted;
			this.requestId = requestId;
			this.errorCode = errorCode;
			this.message = message;
		}

		static IngestAck ok(String requestId) {
			return new IngestAck(true, requestId, null, null);
		}

		static IngestAck reject(String errorCode, String message) {
			return new IngestAck(false, null, errorCode == null ? ErrorCode.UNKNOWN : errorCode, message);
		}

		public boolean isShuttingDown() {
			return ErrorCode.CORE_SHUTTING_DOWN.equals(errorCode);
		}
	}

	// 世代句柄（u64）：沿用历史字段名 handlePtr，但它**不再是指针**，只承载 64 bit 索引；
	// 0 = 无效/未初始化（CB_HANDLE_INVALID）。
	private long handlePtr = 0;
	// 本次 Core 实例标识与事件水位（来自 cb_init 的 data）。
	private String instanceId = "";
	private long eventSeq = 0;
	// 最近一次 init 失败的 code/message（供 ForegroundService/logcat 定位；成功时清空）
	private String lastInitErrorCode = "";
	private String lastInitErrorMessage = "";

	public synchronized String init(String cfgJson, CoreEventListener listener) {
		String env = nativeInit(cfgJson, listener);
		lastInitErrorCode = "";
		lastInitErrorMessage = "";
		resetIdentity();

		try {
			JSONObject root = new JSONObject(env);
			if (!root.optBoolean("ok", false)) {
				// 初始化失败必须显式暴露：保留错误码与信息，句柄保持 0
				JSONObject error = root.optJSONObject("error");
				String code = error != null ? error.optString("code", ErrorCode.UNKNOWN) : ErrorCode.UNKNOWN;
				String message = error != null ? error.optString("message", env) : env;
				lastInitErrorCode = code;
				lastInitErrorMessage = message;
				Log.e(TAG, "core init failed: code=" + code + " message=" + message);
				return env;
			}

			JSONObject data = root.optJSONObject("data");
			if (data == null) {
				throw new IllegalStateException("ok envelope without data object");
			}

			long parsed = parseHandle(data.opt("handle"));
			if (parsed == 0) {
				throw new IllegalStateException("ok envelope without usable handle");
			}

			this.handlePtr = parsed;
			this.instanceId = data.optString("instance_id", "");
			this.eventSeq = data.optLong("event_seq", 0L);

			Log.i(TAG, "core initialized: handle=" + Long.toUnsignedString(parsed)
				+ " instance_id=" + (instanceId.isEmpty() ? "(none)" : instanceId)
				+ " event_seq=" + eventSeq);
		} catch (Exception e) {
			// 解析失败同样是硬失败：句柄必须保持 0，避免后续调用落到错误状态
			handlePtr = 0;
			instanceId = "";
			eventSeq = 0;
			if (lastInitErrorCode.isEmpty()) {
				lastInitErrorCode = ErrorCode.INVALID_MESSAGE;
				lastInitErrorMessage = String.valueOf(e);
			}
			Log.e(TAG, "Failed to parse init envelope: " + env, e);
		}
		return env;
	}

	/**
	 * 解析 {@code data.handle}：目标态是十进制字符串（u64 超出 JSON 安全整数范围）；
	 * JSON 数字形态仅在过渡期出现，两者都按无符号 64 位解析，**绝不**当指针。
	 */
	private static long parseHandle(Object rawHandle) {
		if (rawHandle == null || rawHandle == JSONObject.NULL) {
			return 0L;
		}
		if (rawHandle instanceof String) {
			String text = ((String) rawHandle).trim();
			return text.isEmpty() ? 0L : Long.parseUnsignedLong(text);
		}
		if (rawHandle instanceof Number) {
			return Long.parseUnsignedLong(String.valueOf(rawHandle));
		}
		return 0L;
	}

	private void resetIdentity() {
		handlePtr = 0;
		instanceId = "";
		eventSeq = 0;
	}

	public synchronized String getLastInitErrorCode() {
		return lastInitErrorCode;
	}

	public synchronized String getLastInitErrorMessage() {
		return lastInitErrorMessage;
	}

	/** 本次 Core 实例标识；空串表示尚未初始化。 */
	public synchronized String getInstanceId() {
		return instanceId;
	}

	/** 本次 init 返回的事件水位（已转发给外壳的事件条数起点）。 */
	public synchronized long getEventSeq() {
		return eventSeq;
	}

	/**
	 * 幂等关闭：句柄为 0 时直接返回成功空 envelope（不调 FFI、不抛异常）；
	 * 否则调用 {@code cb_shutdown} 并**按 envelope 解析 ok**（成功/失败都不抛）。
	 */
	public synchronized String shutdown() {
		if (handlePtr == 0) {
			return "{\"ok\":true,\"data\":{}}";
		}

		// 预先赋值，避免 try/finally 的“明确赋值”分析在异常路径上产生歧义
		String env = "{\"ok\":false,\"error\":{\"code\":\"" + ErrorCode.INTERNAL_ERROR
			+ "\",\"message\":\"shutdown threw\"}}";
		try {
			env = nativeShutdown(handlePtr);
		} finally {
			resetIdentity();
		}

		try {
			JSONObject root = new JSONObject(env);
			if (root.optBoolean("ok", false)) {
				Log.i(TAG, "core shutdown ok");
			} else {
				JSONObject error = root.optJSONObject("error");
				String code = error != null ? error.optString("code", ErrorCode.UNKNOWN) : ErrorCode.UNKNOWN;
				String message = error != null ? error.optString("message", env) : env;
				Log.w(TAG, "core shutdown returned ok=false: code=" + code + " message=" + message);
			}
		} catch (Exception e) {
			Log.w(TAG, "core shutdown envelope parse failed: " + env, e);
		}

		return env;
	}

	public synchronized long getHandlePtr() {
		return handlePtr;
	}

	public synchronized boolean isReady() {
		return handlePtr != 0;
	}

	/**
	 * 本地采集命令（§4.5.1）：只拿 request_id，结果等
	 * {@code ITEM_META_ADDED(origin=local)} / {@code INGEST_REJECTED{request_id}}。
	 */
	public synchronized IngestAck ingestLocalCopy(String snapshotJson) {
		if (handlePtr == 0) {
			return IngestAck.reject(ErrorCode.CORE_SHUTTING_DOWN, "core not initialized");
		}

		String env = nativeIngestLocalCopy(handlePtr, snapshotJson);
		try {
			JSONObject root = new JSONObject(env);
			if (!root.optBoolean("ok", false)) {
				JSONObject error = root.optJSONObject("error");
				String code = error != null ? error.optString("code", ErrorCode.UNKNOWN) : ErrorCode.UNKNOWN;
				String message = error != null ? error.optString("message", env) : env;
				return IngestAck.reject(code, message);
			}

			JSONObject data = root.optJSONObject("data");
			String requestId = data != null ? data.optString("request_id", "") : "";
			return IngestAck.ok(requestId.isEmpty() ? null : requestId);
		} catch (Exception e) {
			return IngestAck.reject(ErrorCode.INTERNAL_ERROR, "invalid ingest envelope: " + e);
		}
	}

	/** 查询设备列表；目标态签名 {@code cb_list_peers(handle, query_json)}。 */
	public synchronized String listPeers() {
		return listPeers("{}");
	}

	/**
	 * @param queryJson {@code {"after_seq":N}}；缺省（"{}"）等价 after_seq=0（首拉）。
	 *                  返回 data 为 {@code {peers:[PeerStatus], next_seq:u64}}。
	 */
	public synchronized String listPeers(String queryJson) {
		if (handlePtr == 0) throw new IllegalStateException("core not initialized");
		return nativeListPeers(handlePtr, queryJson == null ? "{}" : queryJson);
	}

	public synchronized String getStatus() {
		if (handlePtr == 0) throw new IllegalStateException("core not initialized");
		return nativeGetStatus(handlePtr);
	}

	public synchronized String ensureContentCached(String reqJson) {
		if (handlePtr == 0) throw new IllegalStateException("core not initialized");
		return nativeEnsureContentCached(handlePtr, reqJson);
	}

	public synchronized String cancelTransfer(String transferIdJson) {
		if (handlePtr == 0) throw new IllegalStateException("core not initialized");
		return nativeCancelTransfer(handlePtr, transferIdJson);
	}

	public synchronized String listHistory(String queryJson) {
		if (handlePtr == 0) throw new IllegalStateException("core not initialized");
		return nativeListHistory(handlePtr, queryJson);
	}

	public synchronized String getItemMeta(String itemIdJson) {
		if (handlePtr == 0) throw new IllegalStateException("core not initialized");
		return nativeGetItemMeta(handlePtr, itemIdJson);
	}

	// --- native methods（句柄一律用 jlong 承载 u64 数值；不是指针） ---
	private static native String nativeInit(String cfgJson, CoreEventListener listener);

	private static native String nativeShutdown(long handlePtr);

	private static native String nativeIngestLocalCopy(long handlePtr, String snapshotJson);

	private static native String nativeListPeers(long handlePtr, String queryJson);

	private static native String nativeGetStatus(long handlePtr);

	private static native String nativeEnsureContentCached(long handlePtr, String reqJson);

	private static native String nativeCancelTransfer(long handlePtr, String transferIdJson);

	private static native String nativeListHistory(long handlePtr, String queryJson);

	private static native String nativeGetItemMeta(long handlePtr, String itemIdJson);
}
