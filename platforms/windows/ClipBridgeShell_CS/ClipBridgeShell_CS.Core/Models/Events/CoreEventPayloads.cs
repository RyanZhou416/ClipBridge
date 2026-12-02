using System.Text.Json.Serialization;

namespace ClipBridgeShell_CS.Core.Models.Events;

/// <summary>
/// 各事件的 payload 载荷（核心文档 4.5.6 事件目录，字段名与 Core JSON 逐字一致）。
/// 每个事件类型对应唯一载荷类型，禁止“多形状兼容”。
/// </summary>

/// <summary>CORE_PHASE { phase, step? }</summary>
public sealed class CorePhasePayload
{
    [JsonPropertyName("phase")]
    public string Phase { get; set; } = string.Empty;

    [JsonPropertyName("step")]
    public string? Step
    {
        get; set;
    }
}

/// <summary>PEER_ONLINE { device_id, name?, addr? }</summary>
public sealed class PeerOnlinePayload
{
    [JsonPropertyName("device_id")]
    public string DeviceId { get; set; } = string.Empty;

    [JsonPropertyName("name")]
    public string? Name
    {
        get; set;
    }

    [JsonPropertyName("addr")]
    public string? Addr
    {
        get; set;
    }
}

/// <summary>PEER_OFFLINE { device_id, reason }</summary>
public sealed class PeerOfflinePayload
{
    [JsonPropertyName("device_id")]
    public string DeviceId { get; set; } = string.Empty;

    [JsonPropertyName("reason")]
    public string? Reason
    {
        get; set;
    }
}

/// <summary>PEER_CHANGED { device_id, share_to_peer, accept_from_peer }</summary>
public sealed class PeerChangedPayload
{
    [JsonPropertyName("device_id")]
    public string DeviceId { get; set; } = string.Empty;

    [JsonPropertyName("share_to_peer")]
    public bool ShareToPeer
    {
        get; set;
    }

    [JsonPropertyName("accept_from_peer")]
    public bool AcceptFromPeer
    {
        get; set;
    }
}

/// <summary>PEER_REQUIRES_ATTENTION { device_id, reason }</summary>
public sealed class PeerRequiresAttentionPayload
{
    [JsonPropertyName("device_id")]
    public string DeviceId { get; set; } = string.Empty;

    [JsonPropertyName("reason")]
    public string? Reason
    {
        get; set;
    }
}

/// <summary>NET_RECOVERING { attempt, reason }（F1：端点死亡后正在重建 Transport）。</summary>
public sealed class NetRecoveringPayload
{
    /// <summary>第几次重建尝试（从 1 起；不是总失败次数）。</summary>
    [JsonPropertyName("attempt")]
    public long Attempt
    {
        get; set;
    }

    /// <summary>端点死亡原因（Core 侧稳定文本，可直接展示/记日志）。</summary>
    [JsonPropertyName("reason")]
    public string? Reason
    {
        get; set;
    }
}

/// <summary>NET_UNRECOVERABLE { attempts, reason }（F1：已放弃自动重建，Core 保持 Degraded）。</summary>
public sealed class NetUnrecoverablePayload
{
    /// <summary>放弃时的连续失败次数（= 重建上限）。</summary>
    [JsonPropertyName("attempts")]
    public long Attempts
    {
        get; set;
    }

    [JsonPropertyName("reason")]
    public string? Reason
    {
        get; set;
    }
}

/// <summary>ITEM_META_ADDED { meta, origin, policy? }；origin = local | remote。</summary>
public sealed class ItemMetaAddedPayload
{
    [JsonPropertyName("meta")]
    public ItemMetaPayload Meta { get; set; } = new();

    [JsonPropertyName("origin")]
    public string Origin { get; set; } = string.Empty;

    public bool IsLocalOrigin => string.Equals(Origin, "local", StringComparison.Ordinal);
}

/// <summary>ITEM_DELETED { item_id, origin }</summary>
public sealed class ItemDeletedPayload
{
    [JsonPropertyName("item_id")]
    public string ItemId { get; set; } = string.Empty;

    [JsonPropertyName("origin")]
    public string? Origin
    {
        get; set;
    }
}

/// <summary>INGEST_REJECTED { request_id, code, message? }：ingest 全异步后的失败出口。</summary>
public sealed class IngestRejectedPayload
{
    [JsonPropertyName("request_id")]
    public string? RequestId
    {
        get; set;
    }

    [JsonPropertyName("code")]
    public string Code { get; set; } = string.Empty;

    [JsonPropertyName("message")]
    public string? Message
    {
        get; set;
    }
}

/// <summary>TRANSFER_FAILED { transfer_id, code, message? }</summary>
public sealed class TransferFailedPayload
{
    [JsonPropertyName("transfer_id")]
    public string TransferId { get; set; } = string.Empty;

    [JsonPropertyName("code")]
    public string? Code
    {
        get; set;
    }

    [JsonPropertyName("message")]
    public string? Message
    {
        get; set;
    }
}

/// <summary>TRANSFER_CANCELLED { transfer_id }</summary>
public sealed class TransferCancelledPayload
{
    [JsonPropertyName("transfer_id")]
    public string TransferId { get; set; } = string.Empty;
}

/// <summary>TRANSFER_PROGRESS { transfer_id, bytes_done, bytes_total }（采样产生，可合并）。</summary>
public sealed class TransferProgressPayload
{
    [JsonPropertyName("transfer_id")]
    public string TransferId { get; set; } = string.Empty;

    [JsonPropertyName("bytes_done")]
    public long BytesDone
    {
        get; set;
    }

    [JsonPropertyName("bytes_total")]
    public long BytesTotal
    {
        get; set;
    }
}

/// <summary>CORE_ERROR { code, scope, retryable, affects_session, message? }</summary>
public sealed class CoreErrorPayload
{
    [JsonPropertyName("code")]
    public string Code { get; set; } = string.Empty;

    [JsonPropertyName("scope")]
    public string? Scope
    {
        get; set;
    }

    [JsonPropertyName("retryable")]
    public bool Retryable
    {
        get; set;
    }

    [JsonPropertyName("affects_session")]
    public bool AffectsSession
    {
        get; set;
    }

    [JsonPropertyName("message")]
    public string? Message
    {
        get; set;
    }
}

/// <summary>BACKPRESSURE { target, dropped, reason }</summary>
public sealed class BackpressurePayload
{
    [JsonPropertyName("target")]
    public string? Target
    {
        get; set;
    }

    [JsonPropertyName("dropped")]
    public long Dropped
    {
        get; set;
    }

    [JsonPropertyName("reason")]
    public string? Reason
    {
        get; set;
    }
}
