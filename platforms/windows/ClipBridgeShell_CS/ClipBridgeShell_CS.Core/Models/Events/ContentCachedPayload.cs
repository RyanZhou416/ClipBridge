using System.Text.Json.Serialization;

namespace ClipBridgeShell_CS.Core.Models.Events;

/// <summary>
/// CONTENT_CACHED { request_id, transfer_id, local_ref }（核心文档 4.5.6 / 4.6.4）。
/// </summary>
public class ContentCachedPayload
{
    [JsonPropertyName("request_id")]
    public string? RequestId
    {
        get; set;
    }

    [JsonPropertyName("transfer_id")]
    public string TransferId { get; set; } = string.Empty;

    [JsonPropertyName("item_id")]
    public string ItemId { get; set; } = string.Empty;

    [JsonPropertyName("file_id")]
    public string? FileId
    {
        get; set;
    }

    [JsonPropertyName("local_ref")]
    public LocalContentRef LocalRef { get; set; } = new();
}
