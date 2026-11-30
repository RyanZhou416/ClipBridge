using System.Text.Json.Serialization;
using ClipBridgeShell_CS.Core.Models.Events; // 为了引用 ItemMetaPayload

namespace ClipBridgeShell_CS.Core.Models;

/// <summary>
/// 对应 Core 的查询参数 JSON
/// （头文件：<c>{after_seq?:u64, before_seq?:u64, limit:u32}</c>）。
/// </summary>
/// <remarks>
/// <c>after_seq</c> 与 <c>before_seq</c> **互斥**（同时给非 0 值 → FFI 返回 INVALID_MESSAGE），
/// 一次请求只能选一个方向：增量（向前）/ 历史浏览（向后）/ 首拉（都不给）。
/// </remarks>
public class HistoryQuery
{
    [JsonPropertyName("limit")]
    public int Limit { get; set; } = 20;

    /// <summary>
    /// 增量水位（<c>change_seq</c> 变更序）：**上一次查询返回的 <see cref="HistoryPage.NextSeq"/>**。
    /// </summary>
    /// <remarks>
    /// 只用于“拉新条目”（增量刷新，返回升序页）。§4.5.6 增量游标契约：<c>after_seq</c> 必须用上次
    /// 返回的 <c>next_seq</c>；事件信封里的 <c>seq</c> 只是“有新数据”的唤醒信号，**不能**当游标用
    /// （两者不同源：<c>seq</c> 是事件泵计数器）。
    /// v6 起该水位是 <c>change_seq</c>（append-only 变更日志），**能发现删除**：<c>deleted</c> 可能含已不在
    /// 本机 history 里的 item（保留策略硬删后仍有变更记录）；只保证 TTL 窗口（默认 7 天）内的变更。
    /// 与 <see cref="BeforeSeq"/> **互斥**（后者基于 <c>history_id</c>，两个序列不可混用）；
    /// <c>null</c> / <c>0</c> 表示未指定（首拉，返回最新一页倒序）。
    /// JSON 线格式是 <c>u64</c>：外壳用 <see cref="long"/> 承载，只应传非负值
    /// （FFI 对超出 SQLite INTEGER 的值返回 INVALID_MESSAGE，不做静默截断）。
    /// </remarks>
    [JsonPropertyName("after_seq")]
    public long? AfterSeq
    {
        get; set;
    }

    /// <summary>
    /// 历史浏览水位（<c>history.history_id</c>）：**上一次查询返回的 <see cref="HistoryPage.PrevSeq"/>**。
    /// </summary>
    /// <remarks>
    /// 只用于“加载更旧的一页”（倒序页，列表尾部追加），绝不同时携带 <see cref="AfterSeq"/>。
    /// <c>null</c> / <c>0</c> 表示未指定（首次拉取最新一页）。
    /// JSON 线格式是 <c>u64</c>：外壳用 <see cref="long"/> 承载，只应传非负值。
    /// </remarks>
    [JsonPropertyName("before_seq")]
    public long? BeforeSeq
    {
        get; set;
    }

    // 过滤条件容器
    [JsonPropertyName("filter")]
    public HistoryFilter? Filter
    {
        get; set;
    }
}

public class HistoryFilter
{
    [JsonPropertyName("filter_text")]
    public string? FilterText
    {
        get; set;
    }

    [JsonPropertyName("kind")]
    public string? Kind
    {
        get; set;
    } // "text", "image", "file"

    [JsonPropertyName("device_id")]
    public string? DeviceId
    {
        get; set;
    }

    // 时间范围等其他条件可按需扩展
}

/// <summary>
/// 对应 Core 返回的分页结果 JSON
/// （头文件：<c>{items:[ItemMeta], deleted:[item_id], next_seq:u64, prev_seq:u64|null, has_more:bool}</c>）。
/// </summary>
public class HistoryPage
{
    [JsonPropertyName("items")]
    public List<ItemMetaPayload> Items { get; set; } = new();

    /// <summary>
    /// 下一次查询的 <c>after_seq</c>（= <c>change_seq</c> 增量水位；v6 起不是 <c>history_id</c>）。
    /// </summary>
    /// <remarks>
    /// §4.5.6 增量游标契约：下一次请求的 <c>after_seq</c> 必须取本字段；事件信封的 <c>seq</c>
    /// 只是“有新数据”的唤醒信号，不能拿来当游标。首拉/浏览时它是账号的 <c>MAX(history_id)</c>
    /// （浏览页不会把它推低）。
    /// </remarks>
    [JsonPropertyName("next_seq")]
    public long NextSeq
    {
        get; set;
    }

    /// <summary>
    /// 下一次“加载更旧”的 <c>before_seq</c>（= 本页最小 <c>history_id</c>）。
    /// </summary>
    /// <remarks>
    /// FFI 恒返回该字段（number|null），**不要用“字段缺失”当终止信号**：<c>null</c> 表示该方向
    /// 没有下一页（增量方向也恒为 null），是否到底以 <see cref="HasMore"/> 为准。
    /// </remarks>
    [JsonPropertyName("prev_seq")]
    public long? PrevSeq
    {
        get; set;
    }

    /// <summary>
    /// FFI 的 <c>has_more</c>：**该方向**是否还有下一页（浏览 = 还有更旧，增量 = 还有更新）。
    /// 分页终止条件必须用它（<c>next_seq</c>/<c>prev_seq</c> 只表达水位，不表达“是否到底”）。
    /// </summary>
    [JsonPropertyName("has_more")]
    public bool HasMore
    {
        get; set;
    }
}
