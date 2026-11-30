package com.ryan416.clipbridgeshellandroid.clipboard;

import android.util.Log;

import java.util.Iterator;
import java.util.LinkedList;

/**
 * ingest 去重的单写者账本（§4.5.1 / §4.5.6）。
 *
 * <p>
 * {@code cb_ingest_local_copy} 是**命令**：同步只返回 {@code request_id}，业务结果是随后到达的
 * {@code ITEM_META_ADDED(origin=local)} 或 {@code INGEST_REJECTED{request_id}} 事件。
 * 因此去重状态**不得**在命令返回时推进，只能在事件到达时推进：
 * </p>
 * <ul>
 *   <li>命令被接受 → {@link #registerPending} 记录 (request_id, text) 到 FIFO；</li>
 *   <li>{@code ITEM_META_ADDED(origin=local)} → {@link #commitNext} 把最早一条 pending 落为已提交，
 *       {@link #getLastCommittedText} 随之推进；</li>
 *   <li>{@code INGEST_REJECTED} → {@link #reject} 丢弃对应 pending，去重状态保持不变
 *       （同一内容下次仍会重试）。</li>
 * </ul>
 *
 * <p>
 * 事件可能先于命令应答到达：此时 {@link #commitNext}/{@link #reject} 记一次“未匹配”，
 * 由下一次 {@link #registerPending} 立即消费，避免 FIFO 错位一拍。
 * </p>
 */
public class IngestTracker {
	private static final String TAG = "CB.IngestTracker";

	private static final class Pending {
		final String requestId;
		final String text;

		Pending(String requestId, String text) {
			this.requestId = requestId;
			this.text = text;
		}
	}

	private final LinkedList<Pending> pending = new LinkedList<>();
	private String lastCommittedText = null;
	private int unmatchedCommits = 0;
	private int unmatchedRejects = 0;

	/** 最近一次被 Core 确认落库的文本（连续去重的唯一依据）。 */
	public synchronized String getLastCommittedText() {
		return lastCommittedText;
	}

	/** 尚未由事件结算的 ingest 命令数（诊断用）。 */
	public synchronized int getPendingCount() {
		return pending.size();
	}

	/** 登记一条已被 Core 接受、但结果事件尚未到达的 ingest 命令。 */
	public synchronized void registerPending(String requestId, String text) {
		if (text == null || text.isEmpty()) {
			// 没有文本就没有去重语义；仍然消费一次“未匹配”计数以免后续错位。
			if (unmatchedCommits > 0) {
				unmatchedCommits--;
			} else if (unmatchedRejects > 0) {
				unmatchedRejects--;
			}
			return;
		}

		// 事件可能先于命令应答到达：先到的事件已经把“这一次”结算掉了。
		if (unmatchedRejects > 0) {
			unmatchedRejects--;
			Log.d(TAG, "pending dropped: INGEST_REJECTED arrived before the command ack");
			return;
		}
		if (unmatchedCommits > 0) {
			unmatchedCommits--;
			lastCommittedText = text;
			Log.d(TAG, "committed by early ITEM_META_ADDED (command ack arrived later)");
			return;
		}

		pending.addLast(new Pending(requestId, text));
	}

	/**
	 * {@code ITEM_META_ADDED(origin=local)}：把最早一条 pending 落为已提交。
	 *
	 * @return 被提交的文本；没有 pending 时返回 null 并记一次未匹配。
	 */
	public synchronized String commitNext() {
		Pending head = pending.pollFirst();
		if (head == null) {
			unmatchedCommits++;
			return null;
		}
		lastCommittedText = head.text;
		return head.text;
	}

	/**
	 * {@code INGEST_REJECTED{request_id}}：丢弃对应 pending，且**不**推进去重状态。
	 *
	 * @return 是否匹配到 pending
	 */
	public synchronized boolean reject(String requestId) {
		if (requestId == null || requestId.isEmpty()) {
			// 事件没带 request_id：按 FIFO 丢弃最早一条，保持与提交路径同序。
			if (!pending.isEmpty()) {
				pending.pollFirst();
				return true;
			}
			unmatchedRejects++;
			return false;
		}

		Iterator<Pending> it = pending.iterator();
		while (it.hasNext()) {
			Pending p = it.next();
			if (requestId.equals(p.requestId)) {
				it.remove();
				return true;
			}
		}

		unmatchedRejects++;
		return false;
	}

	/** 外壳自己写入系统剪贴板后调用：把该文本登记为“已提交”，防止回环再 ingest。 */
	public synchronized void suppress(String text) {
		lastCommittedText = text;
	}

	/** Core 实例变化/关停：旧实例的 pending 永远不会被结算，必须整体丢弃。 */
	public synchronized void clear() {
		pending.clear();
		lastCommittedText = null;
		unmatchedCommits = 0;
		unmatchedRejects = 0;
	}
}
