using System.Diagnostics.CodeAnalysis;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace ClipBridgeShell_CS.Core.Models.Events;

/// <summary>
/// 固定信封的强类型解析（核心文档 4.5.6）。
/// 规则：外层必须是 <c>{instance_id, seq, ts_ms, type, payload}</c>；<c>type</c> 精确匹配
/// <see cref="CoreEventTypes"/>；<c>payload</c> 必须是对象。任何不满足的事件都解析失败，
/// 由调用方整条丢弃并记录原因——**不做大小写归一化，也不做多形状兼容**。
/// </summary>
public static class CoreEventParser
{
    internal static readonly JsonSerializerOptions JsonOptions = new()
    {
        // 信封与载荷字段名都是 snake_case 契约，大小写必须逐字一致。
        PropertyNameCaseInsensitive = false,
        NumberHandling = JsonNumberHandling.AllowReadingFromString,
    };

    /// <summary>
    /// 解析一条事件 JSON。失败时返回 <c>false</c> 并给出可诊断的原因。
    /// </summary>
    public static bool TryParse(string? json, out CoreEvent? coreEvent, out string? error)
    {
        coreEvent = null;
        error = null;

        if (string.IsNullOrWhiteSpace(json))
        {
            error = "empty event json";
            return false;
        }

        CoreEventEnvelope? envelope;
        try
        {
            envelope = JsonSerializer.Deserialize<CoreEventEnvelope>(json, JsonOptions);
        }
        catch (JsonException ex)
        {
            error = $"invalid event json: {ex.Message}";
            return false;
        }

        if (envelope is null)
        {
            error = "event envelope is null";
            return false;
        }

        if (string.IsNullOrEmpty(envelope.Type))
        {
            error = "event envelope is missing 'type'";
            return false;
        }

        if (!CoreEventTypes.TryParse(envelope.Type, out var type))
        {
            error = $"unknown event type '{envelope.Type}'";
            return false;
        }

        switch (type)
        {
            case CoreEventType.CorePhase:
                if (!TryPayload(envelope.Payload, out CorePhasePayload? phase))
                {
                    return FailPayload(envelope, out error);
                }

                coreEvent = new CorePhaseEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = phase,
                };
                return true;

            case CoreEventType.PeerOnline:
                if (!TryPayload(envelope.Payload, out PeerOnlinePayload? online))
                {
                    return FailPayload(envelope, out error);
                }

                coreEvent = new PeerOnlineEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = online,
                };
                return true;

            case CoreEventType.PeerOffline:
                if (!TryPayload(envelope.Payload, out PeerOfflinePayload? offline))
                {
                    return FailPayload(envelope, out error);
                }

                coreEvent = new PeerOfflineEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = offline,
                };
                return true;

            case CoreEventType.PeerChanged:
                if (!TryPayload(envelope.Payload, out PeerChangedPayload? changed))
                {
                    return FailPayload(envelope, out error);
                }

                coreEvent = new PeerChangedEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = changed,
                };
                return true;

            case CoreEventType.PeerRequiresAttention:
                if (!TryPayload(envelope.Payload, out PeerRequiresAttentionPayload? attention))
                {
                    return FailPayload(envelope, out error);
                }

                coreEvent = new PeerRequiresAttentionEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = attention,
                };
                return true;

            // F1（网络自愈）：逐次可见的“第几次重建”与最终放弃条件。
            // 两者都是**关键**通道事件，缺一不可：省略任何一条都会让外壳把
            // “正在恢复”/“需要处置”当成 unknown event type 丢掉。
            case CoreEventType.NetRecovering:
                if (!TryPayload(envelope.Payload, out NetRecoveringPayload? recovering))
                {
                    return FailPayload(envelope, out error);
                }

                coreEvent = new NetRecoveringEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = recovering,
                };
                return true;

            case CoreEventType.NetUnrecoverable:
                if (!TryPayload(envelope.Payload, out NetUnrecoverablePayload? unrecoverable))
                {
                    return FailPayload(envelope, out error);
                }

                coreEvent = new NetUnrecoverableEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = unrecoverable,
                };
                return true;

            case CoreEventType.ItemMetaAdded:
                if (!TryPayload(envelope.Payload, out ItemMetaAddedPayload? added))
                {
                    return FailPayload(envelope, out error);
                }

                if (added.Meta is null || string.IsNullOrEmpty(added.Meta.ItemId))
                {
                    error = "ITEM_META_ADDED payload.meta.item_id is required";
                    return false;
                }

                coreEvent = new ItemMetaAddedEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = added,
                };
                return true;

            case CoreEventType.ItemDeleted:
                if (!TryPayload(envelope.Payload, out ItemDeletedPayload? deleted))
                {
                    return FailPayload(envelope, out error);
                }

                if (string.IsNullOrEmpty(deleted.ItemId))
                {
                    error = "ITEM_DELETED payload.item_id is required";
                    return false;
                }

                coreEvent = new ItemDeletedEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = deleted,
                };
                return true;

            case CoreEventType.IngestRejected:
                if (!TryPayload(envelope.Payload, out IngestRejectedPayload? rejected))
                {
                    return FailPayload(envelope, out error);
                }

                coreEvent = new IngestRejectedEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = rejected,
                };
                return true;

            case CoreEventType.ContentCached:
                if (!TryPayload(envelope.Payload, out ContentCachedPayload? cached))
                {
                    return FailPayload(envelope, out error);
                }

                if (string.IsNullOrEmpty(cached.TransferId))
                {
                    error = "CONTENT_CACHED payload.transfer_id is required";
                    return false;
                }

                coreEvent = new ContentCachedEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = cached,
                };
                return true;

            case CoreEventType.TransferFailed:
                if (!TryPayload(envelope.Payload, out TransferFailedPayload? failed))
                {
                    return FailPayload(envelope, out error);
                }

                if (string.IsNullOrEmpty(failed.TransferId))
                {
                    error = "TRANSFER_FAILED payload.transfer_id is required";
                    return false;
                }

                coreEvent = new TransferFailedEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = failed,
                };
                return true;

            case CoreEventType.TransferCancelled:
                if (!TryPayload(envelope.Payload, out TransferCancelledPayload? cancelled))
                {
                    return FailPayload(envelope, out error);
                }

                if (string.IsNullOrEmpty(cancelled.TransferId))
                {
                    error = "TRANSFER_CANCELLED payload.transfer_id is required";
                    return false;
                }

                coreEvent = new TransferCancelledEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = cancelled,
                };
                return true;

            case CoreEventType.TransferProgress:
                if (!TryPayload(envelope.Payload, out TransferProgressPayload? progress))
                {
                    return FailPayload(envelope, out error);
                }

                if (string.IsNullOrEmpty(progress.TransferId))
                {
                    error = "TRANSFER_PROGRESS payload.transfer_id is required";
                    return false;
                }

                coreEvent = new TransferProgressEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = progress,
                };
                return true;

            case CoreEventType.CoreError:
                if (!TryPayload(envelope.Payload, out CoreErrorPayload? coreError))
                {
                    return FailPayload(envelope, out error);
                }

                coreEvent = new CoreErrorEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = coreError,
                };
                return true;

            case CoreEventType.Backpressure:
                if (!TryPayload(envelope.Payload, out BackpressurePayload? backpressure))
                {
                    return FailPayload(envelope, out error);
                }

                coreEvent = new BackpressureEvent
                {
                    InstanceId = envelope.InstanceId,
                    Seq = envelope.Seq,
                    TsMs = envelope.TsMs,
                    Payload = backpressure,
                };
                return true;

            default:
                error = $"unhandled event type '{envelope.Type}'";
                return false;
        }
    }

    private static bool FailPayload(CoreEventEnvelope envelope, out string? error)
    {
        error = $"{envelope.Type} payload is missing or not a json object";
        return false;
    }

    private static bool TryPayload<T>(JsonElement payload, [NotNullWhen(true)] out T? value)
        where T : class
    {
        value = null;
        if (payload.ValueKind != JsonValueKind.Object)
        {
            return false;
        }

        try
        {
            var parsed = payload.Deserialize<T>(JsonOptions);
            if (parsed is null)
            {
                return false;
            }

            value = parsed;
            return true;
        }
        catch (JsonException)
        {
            return false;
        }
    }
}
