using System.Threading.Channels;
using ClipBridgeShell_CS.Core.Models.Events;
using ClipBridgeShell_CS.Stores;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// 事件泵：Core 回调线程（cb-event-pump）→ 无锁队列 → 单消费者强类型分发。
///
/// <para>契约（核心文档 4.5.6 / 4.8.5）：</para>
/// <list type="bullet">
///   <item>事件外层固定为 <c>{instance_id, seq, ts_ms, type, payload}</c>，由
///         <see cref="CoreEventParser"/> 反序列化为 <see cref="CoreEvent"/>；</item>
///   <item>事件类型精确匹配，**不做大小写归一化**，每个类型只有一种载荷形状；</item>
///   <item><c>instance_id</c> 变化即代表 Core 重建：清空全部本地投影并重置 seq 水位；</item>
///   <item>日志不走事件：核心文档 4.5.6 约束 1 已取消“日志写入事件”，外壳也不得伪造。</item>
/// </list>
/// </summary>
public class EventPumpService
{
    private readonly HistoryStore _historyStore;
    private readonly PeerStore _peerStore;
    private readonly TransferStore _transferStore;
    private readonly ContentFetchAwaiter _awaiter;
    private readonly IngestLedger _ingestLedger;

    // 无锁队列：生产者是 Core FFI 回调，消费者是 ProcessEventsAsync
    private readonly Channel<string> _channel;
    private readonly CancellationTokenSource _cts = new();

    // 实例/水位状态：SetCoreInstance 在初始化线程写，分发在线程池读。
    private readonly object _instanceGate = new();
    private string _instanceId = string.Empty;
    private long _lastSeq;
    private bool _hasSeq;
    private bool _accepting;
    private long _sequenceGapCount;

    /// <summary>已解析的强类型事件（供 ViewModel 订阅；在事件泵线程上触发）。</summary>
    public event Action<CoreEvent>? EventReceived;

    /// <summary>事件缺口（seq 不连续）计数，用于诊断。</summary>
    public long SequenceGapCount
    {
        get
        {
            lock (_instanceGate)
            {
                return _sequenceGapCount;
            }
        }
    }

    public EventPumpService(
        HistoryStore historyStore,
        PeerStore peerStore,
        TransferStore transferStore,
        ContentFetchAwaiter awaiter,
        IngestLedger? ingestLedger = null)
    {
        _historyStore = historyStore;
        _peerStore = peerStore;
        _transferStore = transferStore;
        _awaiter = awaiter;
        _ingestLedger = ingestLedger ?? new IngestLedger();
        // 创建无界通道（v1 简单处理，避免丢消息）
        _channel = Channel.CreateUnbounded<string>();

        // 启动后台消费者线程
        _ = Task.Run(ProcessEventsAsync);
    }

    /// <summary>当前 Core 实例标识（来自 cb_init 的 instance_id）。</summary>
    public string InstanceId
    {
        get
        {
            lock (_instanceGate)
            {
                return _instanceId;
            }
        }
    }

    /// <summary>已消费到的最大事件 seq（该 instance 内）。</summary>
    public long LastSeq
    {
        get
        {
            lock (_instanceGate)
            {
                return _lastSeq;
            }
        }
    }

    /// <summary>
    /// <c>cb_init</c> 成功后由 <see cref="CoreHostService"/> 调用：接管本次实例标识与事件水位。
    /// <paramref name="resetProjections"/> 为 true（首次运行或 instance_id 变化）时清空全部本地投影，
    /// 并丢弃旧实例遗留的 ingest 账本与内容等待者（核心文档 4.8.1）。
    /// </summary>
    public void SetCoreInstance(string? instanceId, long eventSeq, bool resetProjections)
    {
        var normalized = instanceId ?? string.Empty;

        bool instanceChanged;
        lock (_instanceGate)
        {
            instanceChanged = !string.Equals(_instanceId, normalized, StringComparison.Ordinal);
            _instanceId = normalized;
            _lastSeq = eventSeq;
            _hasSeq = eventSeq > 0;
            _accepting = true;
            _sequenceGapCount = 0;
        }

        if (!resetProjections && !instanceChanged)
        {
            return;
        }

        _historyStore.Clear();
        _peerStore.Clear();
        _transferStore.Clear();
        _ingestLedger.Clear();
        _awaiter.Reset("core instance was replaced (instance_id changed); pending content fetches are dropped");

        System.Diagnostics.Debug.WriteLine(
            $"[EventPump] projections cleared for core instance '{normalized}' (event_seq={eventSeq})");
    }

    /// <summary>Core 关停：之后到达的旧实例事件全部丢弃。</summary>
    public void ClearCoreInstance()
    {
        lock (_instanceGate)
        {
            _instanceId = string.Empty;
            _lastSeq = 0;
            _hasSeq = false;
            _accepting = false;
        }
    }

    /// <summary>
    /// 供 CoreHostService 的 FFI 回调调用。
    /// </summary>
    public void Enqueue(string jsonEvent)
    {
        _channel.Writer.TryWrite(jsonEvent);
    }

    private async Task ProcessEventsAsync()
    {
        var reader = _channel.Reader;
        try
        {
            while (await reader.WaitToReadAsync(_cts.Token))
            {
                while (reader.TryRead(out var json))
                {
                    try
                    {
                        ParseAndDispatch(json);
                    }
                    catch (Exception ex)
                    {
                        // 记录日志，但不崩溃
                        System.Diagnostics.Debug.WriteLine($"[EventPump] Parse Error: {ex.Message}");
                    }
                }
            }
        }
        catch (OperationCanceledException) { }
    }

    private void ParseAndDispatch(string json)
    {
        if (!CoreEventParser.TryParse(json, out var coreEvent, out var error) || coreEvent is null)
        {
            System.Diagnostics.Debug.WriteLine($"[EventPump] Dropped malformed event: {error}");
            return;
        }

        if (!AcceptSequence(coreEvent))
        {
            return;
        }

        try
        {
            Dispatch(coreEvent);
        }
        catch (Exception ex)
        {
            // 单个事件的投影失败不得阻断事件泵（后续事件仍然要推进 seq/投影）。
            System.Diagnostics.Debug.WriteLine($"[EventPump] Dispatch failed for {coreEvent.Type}: {ex}");
        }

        // 订阅者（ViewModel）抛异常同样不能阻断事件泵。
        try
        {
            EventReceived?.Invoke(coreEvent);
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"[EventPump] Subscriber failed: {ex}");
        }
    }

    /// <summary>
    /// 校验事件是否属于当前实例，并维护 seq 水位。返回 false 表示事件应整条丢弃。
    /// </summary>
    private bool AcceptSequence(CoreEvent coreEvent)
    {
        lock (_instanceGate)
        {
            if (!_accepting)
            {
                // 初始化尚未接管实例标识，或 Core 已关停：此期间没有任何投影可以对齐，直接丢弃。
                System.Diagnostics.Debug.WriteLine(
                    $"[EventPump] Dropped {coreEvent.Type} before the core instance was registered.");
                return false;
            }

            if (!string.Equals(coreEvent.InstanceId, _instanceId, StringComparison.Ordinal))
            {
                System.Diagnostics.Debug.WriteLine(
                    $"[EventPump] Dropped event from stale instance '{coreEvent.InstanceId}' (current '{_instanceId}').");
                return false;
            }

            if (_hasSeq && coreEvent.Seq > _lastSeq + 1)
            {
                _sequenceGapCount++;
                System.Diagnostics.Debug.WriteLine(
                    $"[EventPump] Event sequence gap: expected {_lastSeq + 1}, got {coreEvent.Seq} (type={coreEvent.Type}).");
            }

            if (coreEvent.Seq > _lastSeq)
            {
                _lastSeq = coreEvent.Seq;
                _hasSeq = true;
            }

            return true;
        }
    }

    private void Dispatch(CoreEvent coreEvent)
    {
        switch (coreEvent)
        {
            case ItemMetaAddedEvent added:
                OnItemMetaAdded(added.Payload);
                break;

            case ItemDeletedEvent deleted:
                _historyStore.RemoveByItemId(deleted.Payload.ItemId);
                break;

            case IngestRejectedEvent rejected:
                // ingest 全异步后的失败出口：丢弃 pending，且不推进去重（同一内容下次仍会重试）。
                if (!_ingestLedger.Reject(rejected.Payload.RequestId))
                {
                    System.Diagnostics.Debug.WriteLine(
                        $"[EventPump] INGEST_REJECTED for unknown request_id={rejected.Payload.RequestId ?? "(none)"}: {rejected.Payload.Code}");
                }

                break;

            case PeerOnlineEvent online:
                _peerStore.Upsert(new PeerMetaPayload
                {
                    DeviceId = online.Payload.DeviceId,
                    Name = string.IsNullOrWhiteSpace(online.Payload.Name) ? "Unknown" : online.Payload.Name!,
                    IsOnline = true,
                    ConnectionState = "Online",
                });
                break;

            case PeerOfflineEvent offline:
                _peerStore.MarkOffline(offline.Payload.DeviceId);
                break;

            case PeerChangedEvent changed:
                _peerStore.ApplyPolicy(
                    changed.Payload.DeviceId,
                    changed.Payload.ShareToPeer,
                    changed.Payload.AcceptFromPeer);
                break;

            case PeerRequiresAttentionEvent attention:
                // 熔断提示属于设备页展示态，不在 v1 的本地投影里落库；只记录原因。
                System.Diagnostics.Debug.WriteLine(
                    $"[EventPump] PEER_REQUIRES_ATTENTION {attention.Payload.DeviceId}: {attention.Payload.Reason}");
                break;

            case NetRecoveringEvent recovering:
                // F1：网络平面正在重建（逐次可见）。本地投影无需改动：
                // 用户可见提示由 NetworkNotificationService 订阅同一事件后发出。
                System.Diagnostics.Debug.WriteLine(
                    $"[EventPump] NET_RECOVERING attempt={recovering.Payload.Attempt}: {recovering.Payload.Reason}");
                break;

            case NetUnrecoverableEvent unrecoverable:
                // F1：已放弃自动重建（Core 保持 Degraded）。同样只记录；
                // 系统通知/应用内 Toast 由 NetworkNotificationService 负责。
                System.Diagnostics.Debug.WriteLine(
                    $"[EventPump] NET_UNRECOVERABLE attempts={unrecoverable.Payload.Attempts}: {unrecoverable.Payload.Reason}");
                break;

            case ContentCachedEvent cached:
                OnContentCached(cached.Payload);
                break;

            case TransferProgressEvent progress:
                _transferStore.Upsert(new TransferUpdatePayload
                {
                    TransferId = progress.Payload.TransferId,
                    State = "downloading",
                    BytesDone = progress.Payload.BytesDone,
                    BytesTotal = progress.Payload.BytesTotal,
                });
                break;

            case TransferCancelledEvent cancelled:
                _transferStore.Upsert(new TransferUpdatePayload
                {
                    TransferId = cancelled.Payload.TransferId,
                    State = "cancelled",
                });
                break;

            case TransferFailedEvent failed:
                OnTransferFailed(failed.Payload);
                break;

            case CorePhaseEvent phase:
                System.Diagnostics.Debug.WriteLine(
                    $"[EventPump] CORE_PHASE {phase.Payload.Phase}{(phase.Payload.Step is null ? string.Empty : $" / {phase.Payload.Step}")}");
                break;

            case CoreErrorEvent coreError:
                System.Diagnostics.Debug.WriteLine(
                    $"[EventPump] CORE_ERROR {coreError.Payload.Code} scope={coreError.Payload.Scope} retryable={coreError.Payload.Retryable} affects_session={coreError.Payload.AffectsSession}: {coreError.Payload.Message}");
                break;

            case BackpressureEvent backpressure:
                System.Diagnostics.Debug.WriteLine(
                    $"[EventPump] BACKPRESSURE target={backpressure.Payload.Target} dropped={backpressure.Payload.Dropped} reason={backpressure.Payload.Reason}");
                break;
        }
    }

    private void OnItemMetaAdded(ItemMetaAddedPayload payload)
    {
        _historyStore.Upsert(payload.Meta);

        if (payload.IsLocalOrigin)
        {
            // ITEM_META_ADDED(origin=local) 是 ingest 的唯一成功出口：此时才推进连续去重状态。
            _ingestLedger.CommitNext();
        }
    }

    private void OnContentCached(ContentCachedPayload payload)
    {
        // 缓存成功即传输成功终态：即使 awaiter 已被 Resolve，也要把 TransferStore 的
        // 对应行落到 completed（终态不回退），否则 ActiveTransfersCount 永不下降、
        // UI 会一直显示 "Downloading 100%"。
        var itemId = string.IsNullOrWhiteSpace(payload.LocalRef.ItemId)
            ? (string.IsNullOrWhiteSpace(payload.ItemId) ? null : payload.ItemId)
            : payload.LocalRef.ItemId;

        _transferStore.Complete(payload.TransferId, itemId);

        _awaiter.Resolve(payload.TransferId, new LocalContentRef
        {
            TransferId = payload.TransferId,
            ItemId = itemId,
            TextUtf8 = payload.LocalRef.TextUtf8,
            LocalPath = payload.LocalRef.LocalPath,
            Mime = string.IsNullOrWhiteSpace(payload.LocalRef.Mime) ? null : payload.LocalRef.Mime,
        });
    }

    private void OnTransferFailed(TransferFailedPayload payload)
    {
        // 先落库为终态失败行，再通知 awaiter（两者都要）。
        _transferStore.Upsert(new TransferUpdatePayload
        {
            TransferId = payload.TransferId,
            State = "failed",
            Code = payload.Code,
            Message = payload.Message,
        });

        var message = string.IsNullOrWhiteSpace(payload.Message)
            ? (string.IsNullOrWhiteSpace(payload.Code) ? "TRANSFER_FAILED" : payload.Code)
            : $"TRANSFER_FAILED: {payload.Code} {payload.Message}";

        _awaiter.Fail(payload.TransferId, new InvalidOperationException(message));
    }

    public void Shutdown()
    {
        _cts.Cancel();
    }
}
