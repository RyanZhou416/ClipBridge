using System.Text.Json;
using System.Text.Json.Serialization;

namespace ClipBridgeShell_CS.Core.Models.Events;

/// <summary>
/// 事件信封：Core 事件的**唯一**外层形态（见核心文档 4.5.6）。
/// <code>
/// { "instance_id": "uuid", "seq": 1234, "ts_ms": 1730000000000,
///   "type": "ITEM_META_ADDED", "payload": { } }
/// </code>
/// 不再兼容“字段平铺”或“payload 就是业务对象”的旧形态；缺失 <see cref="Type"/> 即视为非法事件。
/// </summary>
public sealed class CoreEventEnvelope
{
    /// <summary>本次 Core 实例标识；变化即代表 Core 重建（账号切换/重启）。</summary>
    [JsonPropertyName("instance_id")]
    public string InstanceId { get; set; } = string.Empty;

    /// <summary>该 instance 内单调递增的事件序号，用于检测缺口与增量拉取。</summary>
    [JsonPropertyName("seq")]
    public long Seq
    {
        get; set;
    }

    /// <summary>事件产生时刻（Unix epoch 毫秒）。</summary>
    [JsonPropertyName("ts_ms")]
    public long TsMs
    {
        get; set;
    }

    /// <summary>事件类型字符串，取值见 <see cref="CoreEventTypes"/>；区分大小写。</summary>
    [JsonPropertyName("type")]
    public string Type { get; set; } = string.Empty;

    /// <summary>枚举变体载荷；具体类型由 <see cref="Type"/> 唯一决定。</summary>
    [JsonPropertyName("payload")]
    public JsonElement Payload
    {
        get; set;
    }
}

/// <summary>
/// 事件类型（核心文档 4.5.6 事件目录）。用枚举替代散落的字符串比较，
/// 未知类型归入 <see cref="Unknown"/> 并整条丢弃，不再做大小写归一化。
/// </summary>
public enum CoreEventType
{
    Unknown = 0,
    CorePhase,
    PeerOnline,
    PeerOffline,
    PeerChanged,
    PeerRequiresAttention,
    /// <summary>网络自愈：端点死亡后正在重建 Transport（F1）。</summary>
    NetRecovering,
    /// <summary>网络自愈：连续重建失败达上限，已放弃自动重建，等用户处置（F1）。</summary>
    NetUnrecoverable,
    ItemMetaAdded,
    ItemDeleted,
    IngestRejected,
    ContentCached,
    TransferFailed,
    TransferCancelled,
    TransferProgress,
    CoreError,
    Backpressure,
}

/// <summary>
/// 事件类型字符串与 <see cref="CoreEventType"/> 的**精确**映射（Ordinal，区分大小写）。
/// </summary>
public static class CoreEventTypes
{
    public const string CorePhase = "CORE_PHASE";
    public const string PeerOnline = "PEER_ONLINE";
    public const string PeerOffline = "PEER_OFFLINE";
    public const string PeerChanged = "PEER_CHANGED";
    public const string PeerRequiresAttention = "PEER_REQUIRES_ATTENTION";
    /// <summary>网络自愈：`{ attempt, reason }`（核心文档 4.5.6，F1）。</summary>
    public const string NetRecovering = "NET_RECOVERING";
    /// <summary>网络自愈：`{ attempts, reason }`（核心文档 4.5.6，F1）。</summary>
    public const string NetUnrecoverable = "NET_UNRECOVERABLE";
    public const string ItemMetaAdded = "ITEM_META_ADDED";
    public const string ItemDeleted = "ITEM_DELETED";
    public const string IngestRejected = "INGEST_REJECTED";
    public const string ContentCached = "CONTENT_CACHED";
    public const string TransferFailed = "TRANSFER_FAILED";
    public const string TransferCancelled = "TRANSFER_CANCELLED";
    public const string TransferProgress = "TRANSFER_PROGRESS";
    public const string CoreError = "CORE_ERROR";
    public const string Backpressure = "BACKPRESSURE";

    /// <summary>精确匹配（不加 ToUpperInvariant、不做别名兼容）。</summary>
    public static bool TryParse(string? type, out CoreEventType parsed)
    {
        switch (type)
        {
            case CorePhase:
                parsed = CoreEventType.CorePhase;
                return true;
            case PeerOnline:
                parsed = CoreEventType.PeerOnline;
                return true;
            case PeerOffline:
                parsed = CoreEventType.PeerOffline;
                return true;
            case PeerChanged:
                parsed = CoreEventType.PeerChanged;
                return true;
            case PeerRequiresAttention:
                parsed = CoreEventType.PeerRequiresAttention;
                return true;
            case NetRecovering:
                parsed = CoreEventType.NetRecovering;
                return true;
            case NetUnrecoverable:
                parsed = CoreEventType.NetUnrecoverable;
                return true;
            case ItemMetaAdded:
                parsed = CoreEventType.ItemMetaAdded;
                return true;
            case ItemDeleted:
                parsed = CoreEventType.ItemDeleted;
                return true;
            case IngestRejected:
                parsed = CoreEventType.IngestRejected;
                return true;
            case ContentCached:
                parsed = CoreEventType.ContentCached;
                return true;
            case TransferFailed:
                parsed = CoreEventType.TransferFailed;
                return true;
            case TransferCancelled:
                parsed = CoreEventType.TransferCancelled;
                return true;
            case TransferProgress:
                parsed = CoreEventType.TransferProgress;
                return true;
            case CoreError:
                parsed = CoreEventType.CoreError;
                return true;
            case Backpressure:
                parsed = CoreEventType.Backpressure;
                return true;
            default:
                parsed = CoreEventType.Unknown;
                return false;
        }
    }
}

/// <summary>
/// 强类型事件基类：信封字段 + 由变体决定的 <see cref="Type"/>。
/// 事件泵只对派生类型做 switch（判别式），不再解析裸 JSON。
/// </summary>
public abstract class CoreEvent
{
    public string InstanceId { get; init; } = string.Empty;

    public long Seq
    {
        get; init;
    }

    public long TsMs
    {
        get; init;
    }

    public abstract CoreEventType Type
    {
        get;
    }
}

public sealed class CorePhaseEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.CorePhase;

    public required CorePhasePayload Payload
    {
        get; init;
    }
}

public sealed class PeerOnlineEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.PeerOnline;

    public required PeerOnlinePayload Payload
    {
        get; init;
    }
}

public sealed class PeerOfflineEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.PeerOffline;

    public required PeerOfflinePayload Payload
    {
        get; init;
    }
}

public sealed class PeerChangedEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.PeerChanged;

    public required PeerChangedPayload Payload
    {
        get; init;
    }
}

public sealed class PeerRequiresAttentionEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.PeerRequiresAttention;

    public required PeerRequiresAttentionPayload Payload
    {
        get; init;
    }
}

public sealed class NetRecoveringEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.NetRecovering;

    public required NetRecoveringPayload Payload
    {
        get; init;
    }
}

public sealed class NetUnrecoverableEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.NetUnrecoverable;

    public required NetUnrecoverablePayload Payload
    {
        get; init;
    }
}

public sealed class ItemMetaAddedEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.ItemMetaAdded;

    public required ItemMetaAddedPayload Payload
    {
        get; init;
    }
}

public sealed class ItemDeletedEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.ItemDeleted;

    public required ItemDeletedPayload Payload
    {
        get; init;
    }
}

public sealed class IngestRejectedEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.IngestRejected;

    public required IngestRejectedPayload Payload
    {
        get; init;
    }
}

public sealed class ContentCachedEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.ContentCached;

    public required ContentCachedPayload Payload
    {
        get; init;
    }
}

public sealed class TransferFailedEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.TransferFailed;

    public required TransferFailedPayload Payload
    {
        get; init;
    }
}

public sealed class TransferCancelledEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.TransferCancelled;

    public required TransferCancelledPayload Payload
    {
        get; init;
    }
}

public sealed class TransferProgressEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.TransferProgress;

    public required TransferProgressPayload Payload
    {
        get; init;
    }
}

public sealed class CoreErrorEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.CoreError;

    public required CoreErrorPayload Payload
    {
        get; init;
    }
}

public sealed class BackpressureEvent : CoreEvent
{
    public override CoreEventType Type => CoreEventType.Backpressure;

    public required BackpressurePayload Payload
    {
        get; init;
    }
}
