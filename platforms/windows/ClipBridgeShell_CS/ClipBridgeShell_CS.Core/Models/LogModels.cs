namespace ClipBridgeShell_CS.Core.Models;

/// <summary>
/// Unified five-level severity shared by the Core log callback and the independent
/// log store.
/// </summary>
public enum LogLevel
{
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

/// <summary>
/// Origin of a log record; all sources share the log store's bounded ring.
/// </summary>
public enum LogSource
{
    Core,
    HostILogger,
    OsLog,
    Bootstrap,
    LogStore,
}

/// <summary>
/// Structured log record understood by the log store and the Core callback bridge.
/// </summary>
public sealed record LogRecord(
    long TsMs,
    LogLevel Level,
    LogSource Source,
    string Module,
    string? TraceId,
    string? ProfileId,
    string Message,
    string? FieldsJson);

/// <summary>
/// Filter and keyset-pagination query. <see cref="Limit"/> is clamped to 1..2000.
/// </summary>
public sealed record LogQuery(
    long? AfterId = null,
    long? BeforeId = null,
    LogLevel? MinLevel = null,
    LogSource? Source = null,
    string? ModulePrefix = null,
    string? TraceId = null,
    string? ProfileId = null,
    long? StartMs = null,
    long? EndMs = null,
    string? Keyword = null,
    uint Limit = 100);

public sealed record LogPage(StoredLogEntry[] Entries, long? NextAfterId, bool HasMore);

public sealed record StoredLogEntry(
    long LogId,
    long TsMs,
    LogLevel Level,
    LogSource Source,
    string Module,
    string? TraceId,
    string? ProfileId,
    string Message,
    string? FieldsJson);

public sealed record LogStats(ulong TotalRows, ulong DbBytes, ulong DroppedTotal, ulong FlushFailures);

public sealed record LogRetention(ulong? MaxRows = null, uint? MaxAgeDays = 30);

public enum LogStoreErrorCode
{
    InvalidArgument,
    Io,
    Db,
    AlreadyShutdown,
}

/// <summary>
/// Typed error surfaced by the <c>LogStoreBridge</c> wrapper.
/// </summary>
public sealed class LogStoreBridgeException : Exception
{
    public LogStoreBridgeException(LogStoreErrorCode code, string message)
        : base(message)
    {
        Code = code;
    }

    public LogStoreErrorCode Code
    {
        get;
    }
}
