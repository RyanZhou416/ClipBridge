namespace ClipBridgeShell_CS.Core.Models;

/// <summary>
/// Core FFI 同步返回的入口层错误码（核心文档 4.7.1 / 4.8.6）。
///
/// <para>
/// 口径来自 C ABI 实际实现（crates/cb_core_ffi/src/errors.rs）：旧的
/// <c>*_FAILED</c> / <c>PANIC</c> / <c>CORE_SHUTDOWN</c> 已全部消失，保留下面的子集。
/// 外壳只为需要分支判断的码建常量，其余码按字符串透传。
/// </para>
/// </summary>
public static class CoreErrorCodes
{
    /// <summary>句柄为 0 / 世代失效 / 已关停：不得重试、不得继续调用 FFI。</summary>
    public const string CoreShuttingDown = "CORE_SHUTTING_DOWN";

    /// <summary>入口层参数非法（JSON 语法/缺字段/未知枚举值）。属于调用方 bug，不重试。</summary>
    public const string InvalidMessage = "INVALID_MESSAGE";

    /// <summary>能力尚未就绪（例如 after_seq 增量查询、clear_core_db）。UI 应容错而非当致命错误。</summary>
    public const string ProtocolMismatch = "PROTOCOL_MISMATCH";

    /// <summary>条目不存在（cb_get_item_meta）。</summary>
    public const string ItemNotFound = "ITEM_NOT_FOUND";

    /// <summary>未分类内部错误（含被捕获的 panic）。</summary>
    public const string InternalError = "INTERNAL_ERROR";

    /// <summary>解析/传输层未能给出错误码时的兜底值。</summary>
    public const string Unknown = "UNKNOWN";

    /// <summary>
    /// 句柄失效类错误：外壳遇到后必须停止使用该句柄（不重试、不推进任何本地状态）。
    /// </summary>
    public static bool IsShuttingDown(string? code)
        => string.Equals(code, CoreShuttingDown, StringComparison.Ordinal);

    /// <summary>
    /// 能力未就绪类错误：调用方应降级/提示“暂不支持”，不得当成致命错误弹崩溃。
    /// </summary>
    public static bool IsUnsupported(string? code)
        => string.Equals(code, ProtocolMismatch, StringComparison.Ordinal);
}

/// <summary>
/// <c>cb_ingest_local_copy</c> 的同步应答（核心文档 4.5.1 命令语义）：
/// Core 只表达“是否接受本次命令”，业务结果（ITEM_META_ADDED / INGEST_REJECTED）走事件。
/// </summary>
public sealed class IngestAck
{
    /// <summary>Core 是否接受本次命令（envelope 的 <c>ok</c>）。</summary>
    public bool Accepted
    {
        get; init;
    }

    /// <summary>命令返回的 <c>request_id</c>，用于与 INGEST_REJECTED 事件对应。</summary>
    public string? RequestId
    {
        get; init;
    }

    /// <summary>入口层错误码；<see cref="Accepted"/> 为 true 时为空。</summary>
    public string? ErrorCode
    {
        get; init;
    }

    /// <summary>入口层错误消息。</summary>
    public string? Message
    {
        get; init;
    }

    /// <summary>Core 是否因句柄失效而拒绝（外壳不得重试）。</summary>
    public bool IsShuttingDown => CoreErrorCodes.IsShuttingDown(ErrorCode);

    public static IngestAck Ok(string? requestId) => new()
    {
        Accepted = true,
        RequestId = string.IsNullOrWhiteSpace(requestId) ? null : requestId,
    };

    public static IngestAck Reject(string? errorCode, string? message = null) => new()
    {
        Accepted = false,
        ErrorCode = string.IsNullOrWhiteSpace(errorCode) ? CoreErrorCodes.Unknown : errorCode,
        Message = message,
    };
}
