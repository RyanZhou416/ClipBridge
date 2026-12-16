using ClipBridgeShell_CS.Core.Models;

using NativeLog = global::ClipBridge.Native.LogStore;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Wraps the independent <c>cb_log_store</c> UniFFI namespace. The log store has
/// its own <c>logs.db</c> and is deliberately decoupled from Core and its lifecycle.
/// </summary>
public sealed class LogStoreBridge : IDisposable
{
    private readonly NativeLog.LogStoreClient _client;
    private volatile bool _started;
    private volatile bool _available;
    private string? _lastError;
    private int _disposed;

    public LogStoreBridge(string logDir, LogRetention? retention = null)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(logDir);
        LogDir = Path.GetFullPath(logDir);
        try
        {
            _client = new NativeLog.LogStoreClient(
                LogDir,
                ToNative(retention ?? new LogRetention()));
        }
        catch (Exception error)
        {
            throw MapError(error);
        }
    }

    public string LogDir
    {
        get;
    }

    public bool IsStarted => _started;

    public bool IsAvailable => _available;

    public string? LastError => Volatile.Read(ref _lastError);

    /// <summary>
    /// Non-blocking enqueue. Works both before <see cref="Start"/> (bounded
    /// pre-start buffer) and while running.
    /// </summary>
    public bool Push(LogRecord record)
    {
        if (record is null || Volatile.Read(ref _disposed) != 0)
        {
            return false;
        }

        try
        {
            return _client.Push(ToNative(record));
        }
        catch (Exception error)
        {
            SetFailure(error);
            return false;
        }
    }

    /// <summary>
    /// Non-blocking batch enqueue; returns the number of retained records.
    /// </summary>
    public uint PushBatch(IReadOnlyList<LogRecord> records)
    {
        if (records is null || records.Count == 0 || Volatile.Read(ref _disposed) != 0)
        {
            return 0;
        }

        try
        {
            var nativeRecords = new NativeLog.StoreLogRecord[records.Count];
            for (var index = 0; index < records.Count; index++)
            {
                nativeRecords[index] = ToNative(records[index]);
            }

            return _client.PushBatch(nativeRecords);
        }
        catch (Exception error)
        {
            SetFailure(error);
            return 0;
        }
    }

    /// <summary>
    /// Opens <c>logs.db</c> and starts the single flush thread.
    /// </summary>
    public void Start()
    {
        ThrowIfDisposed();
        try
        {
            _client.Start();
            _started = true;
            _available = true;
            Volatile.Write(ref _lastError, null);
        }
        catch (Exception error)
        {
            SetFailure(error);
            throw MapError(error);
        }
    }

    /// <summary>
    /// Start variant that never throws; failures are exposed through
    /// <see cref="LastError"/> and <see cref="IsAvailable"/>.
    /// </summary>
    public bool TryStart()
    {
        try
        {
            Start();
            return true;
        }
        catch (Exception)
        {
            return false;
        }
    }

    public LogPage Query(LogQuery query)
    {
        ArgumentNullException.ThrowIfNull(query);
        ThrowIfDisposed();
        try
        {
            return ToPublic(_client.Query(ToNative(query)));
        }
        catch (Exception error)
        {
            var mapped = MapError(error);
            RecordFailure(error, mapped);
            throw mapped;
        }
    }

    public LogStats Stats()
    {
        ThrowIfDisposed();
        try
        {
            return ToPublic(_client.Stats());
        }
        catch (Exception error)
        {
            var mapped = MapError(error);
            RecordFailure(error, mapped);
            throw mapped;
        }
    }

    public ulong DeleteIds(IReadOnlyList<long> logIds)
    {
        ArgumentNullException.ThrowIfNull(logIds);
        ThrowIfDisposed();
        try
        {
            var ids = new long[logIds.Count];
            for (var index = 0; index < logIds.Count; index++)
            {
                ids[index] = logIds[index];
            }

            return _client.DeleteIds(ids);
        }
        catch (Exception error)
        {
            var mapped = MapError(error);
            RecordFailure(error, mapped);
            throw mapped;
        }
    }

    public ulong PruneBefore(long tsMs)
    {
        ThrowIfDisposed();
        try
        {
            return _client.PruneBefore(tsMs);
        }
        catch (Exception error)
        {
            var mapped = MapError(error);
            RecordFailure(error, mapped);
            throw mapped;
        }
    }

    /// <summary>
    /// Drains the ring, flushes the last batch, and joins the writer thread;
    /// idempotent.
    /// </summary>
    public void FlushAndShutdown()
    {
        if (Volatile.Read(ref _disposed) != 0)
        {
            return;
        }

        try
        {
            _client.FlushAndShutdown();
            _started = false;
            _available = false;
        }
        catch (Exception error)
        {
            SetFailure(error);
            throw MapError(error);
        }
    }

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0)
        {
            return;
        }

        try
        {
            _client.FlushAndShutdown();
        }
        catch (Exception)
        {
            // Exit path: flush remains best effort.
        }

        _started = false;
        _available = false;
        try
        {
            _client.Dispose();
        }
        catch (Exception)
        {
            // Exit path: releasing the native client remains best effort.
        }

        GC.SuppressFinalize(this);
    }

    private void ThrowIfDisposed() =>
        ObjectDisposedException.ThrowIf(Volatile.Read(ref _disposed) != 0, this);

    private void SetFailure(Exception error)
    {
        _available = false;
        Volatile.Write(ref _lastError, $"{error.GetType().Name}: {error.Message}");
    }

    private void RecordFailure(Exception error, LogStoreBridgeException mapped)
    {
        if (mapped.Code is LogStoreErrorCode.Io or LogStoreErrorCode.Db)
        {
            SetFailure(error);
        }
    }

    private static LogStoreBridgeException MapError(Exception error)
    {
        if (error is LogStoreBridgeException bridgeError)
        {
            return bridgeError;
        }

        if (error is NativeLog.LogStoreException storeError)
        {
            var code = storeError switch
            {
                NativeLog.LogStoreException.InvalidArgument _ => LogStoreErrorCode.InvalidArgument,
                NativeLog.LogStoreException.Io _ => LogStoreErrorCode.Io,
                NativeLog.LogStoreException.Db _ => LogStoreErrorCode.Db,
                NativeLog.LogStoreException.AlreadyShutDown _ => LogStoreErrorCode.AlreadyShutdown,
                _ => LogStoreErrorCode.Db,
            };
            return new LogStoreBridgeException(code, storeError.Message);
        }

        return new LogStoreBridgeException(LogStoreErrorCode.Db, error.Message);
    }

    private static NativeLog.StoreLogRecord ToNative(LogRecord record) => new(
        record.TsMs,
        ToNative(record.Level),
        ToNative(record.Source),
        record.Module,
        record.TraceId,
        record.ProfileId,
        record.Message,
        record.FieldsJson);

    private static NativeLog.StoreLogLevel ToNative(LogLevel level) => level switch
    {
        LogLevel.Trace => NativeLog.StoreLogLevel.Trace,
        LogLevel.Debug => NativeLog.StoreLogLevel.Debug,
        LogLevel.Info => NativeLog.StoreLogLevel.Info,
        LogLevel.Warn => NativeLog.StoreLogLevel.Warn,
        LogLevel.Error => NativeLog.StoreLogLevel.Error,
        _ => NativeLog.StoreLogLevel.Info,
    };

    private static NativeLog.StoreLogSource ToNative(LogSource source) => source switch
    {
        LogSource.Core => NativeLog.StoreLogSource.Core,
        LogSource.HostILogger => NativeLog.StoreLogSource.HostILogger,
        LogSource.OsLog => NativeLog.StoreLogSource.OsLog,
        LogSource.Bootstrap => NativeLog.StoreLogSource.Bootstrap,
        LogSource.LogStore => NativeLog.StoreLogSource.LogStore,
        _ => NativeLog.StoreLogSource.Core,
    };

    private static NativeLog.LogQuery ToNative(LogQuery query) => new(
        query.AfterId,
        query.BeforeId,
        query.MinLevel is { } minLevel ? ToNative(minLevel) : null,
        query.Source is { } source ? ToNative(source) : null,
        query.ModulePrefix,
        query.TraceId,
        query.ProfileId,
        query.StartMs,
        query.EndMs,
        query.Keyword,
        query.Limit);

    private static NativeLog.LogRetention ToNative(LogRetention retention) =>
        new(retention.MaxRows, retention.MaxAgeDays);

    private static LogLevel ToPublic(NativeLog.StoreLogLevel level) => level switch
    {
        NativeLog.StoreLogLevel.Trace => LogLevel.Trace,
        NativeLog.StoreLogLevel.Debug => LogLevel.Debug,
        NativeLog.StoreLogLevel.Info => LogLevel.Info,
        NativeLog.StoreLogLevel.Warn => LogLevel.Warn,
        NativeLog.StoreLogLevel.Error => LogLevel.Error,
        _ => LogLevel.Info,
    };

    private static LogSource ToPublic(NativeLog.StoreLogSource source) => source switch
    {
        NativeLog.StoreLogSource.Core => LogSource.Core,
        NativeLog.StoreLogSource.HostILogger => LogSource.HostILogger,
        NativeLog.StoreLogSource.OsLog => LogSource.OsLog,
        NativeLog.StoreLogSource.Bootstrap => LogSource.Bootstrap,
        NativeLog.StoreLogSource.LogStore => LogSource.LogStore,
        _ => LogSource.Core,
    };

    private static StoredLogEntry ToPublic(NativeLog.StoredLogEntry entry) => new(
        entry.LogId,
        entry.TsMs,
        ToPublic(entry.Level),
        ToPublic(entry.Source),
        entry.Module,
        entry.TraceId,
        entry.ProfileId,
        entry.Message,
        entry.FieldsJson);

    private static LogPage ToPublic(NativeLog.LogPage page)
    {
        var entries = new StoredLogEntry[page.Entries.Length];
        for (var index = 0; index < page.Entries.Length; index++)
        {
            entries[index] = ToPublic(page.Entries[index]);
        }

        return new LogPage(entries, page.NextAfterId, page.HasMore);
    }

    private static LogStats ToPublic(NativeLog.LogStats stats) => new(
        stats.TotalRows,
        stats.DbBytes,
        stats.DroppedTotal,
        stats.FlushFailures);
}
