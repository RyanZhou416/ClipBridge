using NativeCore = global::ClipBridge.Native.Core;
using NativeLog = global::ClipBridge.Native.LogStore;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Thin wrapper over the independent <c>cb_log_store</c> UniFFI namespace. The
/// wrapper owns only the client lifetime and health flags; records, queries, pages,
/// stats and errors are the generated public types. The store has its own
/// <c>logs.db</c> and is deliberately decoupled from Core and its lifecycle.
/// </summary>
public sealed class LogStoreBridge : IDisposable
{
    private const uint DefaultMaxAgeDays = 30;

    private readonly NativeLog.LogStoreClient _client;
    private volatile bool _started;
    private volatile bool _available;
    private string? _lastError;
    private int _disposed;

    public LogStoreBridge(string logDir, NativeLog.LogRetention? retention = null)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(logDir);
        LogDir = Path.GetFullPath(logDir);
        NativeLog.LogStoreClient client;
        try
        {
            client = new NativeLog.LogStoreClient(
                LogDir,
                retention ?? new NativeLog.LogRetention(MaxRows: null, MaxAgeDays: DefaultMaxAgeDays));
        }
        catch (Exception error)
        {
            Volatile.Write(ref _lastError, Describe(error));
            throw;
        }

        _client = client;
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
    public bool Push(NativeLog.StoreLogRecord record)
    {
        if (record is null || Volatile.Read(ref _disposed) != 0)
        {
            return false;
        }

        try
        {
            return _client.Push(record);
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
    public uint PushBatch(NativeLog.StoreLogRecord[] records)
    {
        if (records is null || records.Length == 0 || Volatile.Read(ref _disposed) != 0)
        {
            return 0;
        }

        try
        {
            return _client.PushBatch(records);
        }
        catch (Exception error)
        {
            SetFailure(error);
            return 0;
        }
    }

    /// <summary>
    /// Forwards the Core log callback's batch to the store. The two UniFFI namespaces
    /// declare the same record fields with their own enums, so this overload is the
    /// single conversion point between them.
    /// </summary>
    public uint PushBatch(NativeCore.LogRecord[] records)
    {
        if (records is null || records.Length == 0 || Volatile.Read(ref _disposed) != 0)
        {
            return 0;
        }

        var storeRecords = new NativeLog.StoreLogRecord[records.Length];
        for (var index = 0; index < records.Length; index++)
        {
            storeRecords[index] = ToStoreRecord(records[index]);
        }

        return PushBatch(storeRecords);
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
            throw;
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

    public NativeLog.LogPage Query(NativeLog.LogQuery query)
    {
        ArgumentNullException.ThrowIfNull(query);
        ThrowIfDisposed();
        try
        {
            return _client.Query(query);
        }
        catch (Exception error)
        {
            RecordFailure(error);
            throw;
        }
    }

    public NativeLog.LogStats Stats()
    {
        ThrowIfDisposed();
        try
        {
            return _client.Stats();
        }
        catch (Exception error)
        {
            RecordFailure(error);
            throw;
        }
    }

    public ulong DeleteIds(long[] logIds)
    {
        ArgumentNullException.ThrowIfNull(logIds);
        ThrowIfDisposed();
        try
        {
            return _client.DeleteIds(logIds);
        }
        catch (Exception error)
        {
            RecordFailure(error);
            throw;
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
            RecordFailure(error);
            throw;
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
            throw;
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
        Volatile.Write(ref _lastError, Describe(error));
    }

    private void RecordFailure(Exception error)
    {
        if (error is NativeLog.LogStoreException.Io or NativeLog.LogStoreException.Db)
        {
            SetFailure(error);
        }
    }

    private static string Describe(Exception error) => $"{error.GetType().Name}: {error.Message}";

    private static NativeLog.StoreLogRecord ToStoreRecord(NativeCore.LogRecord record) => new(
        record.TsMs,
        ToStoreLevel(record.Level),
        ToStoreSource(record.Source),
        record.Module,
        record.TraceId,
        record.ProfileId,
        record.Message,
        record.FieldsJson);

    private static NativeLog.StoreLogLevel ToStoreLevel(NativeCore.LogLevel level) => level switch
    {
        NativeCore.LogLevel.Trace => NativeLog.StoreLogLevel.Trace,
        NativeCore.LogLevel.Debug => NativeLog.StoreLogLevel.Debug,
        NativeCore.LogLevel.Info => NativeLog.StoreLogLevel.Info,
        NativeCore.LogLevel.Warn => NativeLog.StoreLogLevel.Warn,
        NativeCore.LogLevel.Error => NativeLog.StoreLogLevel.Error,
        _ => NativeLog.StoreLogLevel.Info,
    };

    private static NativeLog.StoreLogSource ToStoreSource(NativeCore.LogSource source) => source switch
    {
        NativeCore.LogSource.Core => NativeLog.StoreLogSource.Core,
        NativeCore.LogSource.HostILogger => NativeLog.StoreLogSource.HostILogger,
        NativeCore.LogSource.OsLog => NativeLog.StoreLogSource.OsLog,
        NativeCore.LogSource.Bootstrap => NativeLog.StoreLogSource.Bootstrap,
        NativeCore.LogSource.LogStore => NativeLog.StoreLogSource.LogStore,
        _ => NativeLog.StoreLogSource.Core,
    };
}
