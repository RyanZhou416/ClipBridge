using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Outcome of a clipboard write attempt (busy/timeout failures are retryable).
/// <see cref="ElapsedMs"/> is the Core fetch/write preparation latency used by
/// the QuickPaste 800 ms auto-paste safety threshold.
/// </summary>
public sealed record ClipboardWriteResult(bool Succeeded, string? ErrorMessage, long ElapsedMs = 0)
{
    public static ClipboardWriteResult Ok(long elapsedMs = 0) => new(true, null, elapsedMs);

    public static ClipboardWriteResult Fail(string message) => new(false, message);
}

/// <summary>
/// The single system-clipboard adapter in the shell: listener, privacy-marker
/// filter, echo suppression, and the one shared write path used by Home, History
/// and QuickPaste. No other class may call the Windows clipboard APIs.
/// </summary>
public sealed partial class ClipboardAdapter : IDisposable
{
    private const int WriteRetryBudgetMs = 2000;
    private const int CaptureDebounceMs = 40;

    private readonly CoreLifecycleHost _host;
    private readonly PolicyStore _policyStore;
    private readonly ClipboardEchoGuard _echoGuard;
    private readonly ClipboardIngestionService _ingestion;
    private readonly BoundedOperationRunner _boundedRunner;
    private readonly ClipboardSnapshotReader _reader = new();
    private readonly SemaphoreSlim _captureGate = new(1, 1);
    private readonly object _holdGate = new();
    private readonly List<PendingSoftLimitIngest> _pendingSoftLimits = new();

    private Win32ClipboardInterop.WndProcDelegate? _wndProc;
    private IntPtr _ownerHwnd;
    private IntPtr _previousWndProc;
    private int _started;
    private int _captureScheduled;
    private int _privacyDropped;
    private int _echoSuppressed;
    private int _capturesSucceeded;
    private int _writesSucceeded;
    private int _disposed;
    private uint _lastSeenSequence;
    private uint _lastProcessedSequence;
    private uint _lastManagedWriteSequence;
    private ExportHold? _activeExportHold;

    public ClipboardAdapter(
        CoreLifecycleHost host,
        PolicyStore policyStore,
        ClipboardEchoGuard echoGuard,
        ClipboardIngestionService ingestion,
        BoundedOperationRunner? boundedRunner = null)
    {
        _host = host ?? throw new ArgumentNullException(nameof(host));
        _policyStore = policyStore ?? throw new ArgumentNullException(nameof(policyStore));
        _echoGuard = echoGuard ?? throw new ArgumentNullException(nameof(echoGuard));
        _ingestion = ingestion ?? throw new ArgumentNullException(nameof(ingestion));
        _boundedRunner = boundedRunner ?? new BoundedOperationRunner();
    }

    /// <summary>Raised (on a background thread) when an ingest exceeded the soft limit.</summary>
    public event EventHandler<PendingSoftLimitIngest>? SoftLimitPending;

    /// <summary>Number of clipboard changes discarded by Windows privacy markers.</summary>
    public int PrivacyDroppedCount => Volatile.Read(ref _privacyDropped);

    /// <summary>Number of clipboard updates suppressed as ClipBridge's own writes.</summary>
    public int EchoSuppressedCount => Volatile.Read(ref _echoSuppressed);

    /// <summary>Number of clipboard captures completed and ingested.</summary>
    public int CapturesSucceededCount => Volatile.Read(ref _capturesSucceeded);

    /// <summary>Number of clipboard writes completed.</summary>
    public int WritesSucceededCount => Volatile.Read(ref _writesSucceeded);

    /// <summary>
    /// Checks the Windows clipboard privacy markers. Presence of
    /// <c>ExcludeClipboardContentFromMonitorProcessing</c> or <c>Clipboard Viewer Ignore</c>
    /// (case-insensitive), or <c>CanIncludeInClipboardHistory</c> = 0, drops the snapshot.
    /// </summary>
    public static bool HasPrivacyMarker(
        IReadOnlyCollection<string> formatNames,
        uint? canIncludeInHistoryValue)
    {
        ArgumentNullException.ThrowIfNull(formatNames);
        if (canIncludeInHistoryValue == 0) return true;
        foreach (var name in formatNames)
        {
            if (string.Equals(name, "ExcludeClipboardContentFromMonitorProcessing", StringComparison.OrdinalIgnoreCase)
                || string.Equals(name, "Clipboard Viewer Ignore", StringComparison.OrdinalIgnoreCase))
            {
                return true;
            }
        }

        return false;
    }

    public void Start(IntPtr ownerHwnd)
    {
        if (Volatile.Read(ref _disposed) != 0 || ownerHwnd == IntPtr.Zero) return;
        if (Volatile.Read(ref _started) != 0) return;
        _ownerHwnd = ownerHwnd;
        _wndProc ??= OnWindowMessage;
        var previous = Win32ClipboardInterop.InstallSubclass(ownerHwnd, _wndProc!, out _previousWndProc);
        if (previous == IntPtr.Zero) return;
        if (!Win32ClipboardInterop.AddListener(ownerHwnd))
        {
            Win32ClipboardInterop.RestoreSubclass(ownerHwnd, previous);
            _previousWndProc = IntPtr.Zero;
            _ownerHwnd = IntPtr.Zero;
            return;
        }

        _lastSeenSequence = Win32ClipboardInterop.SequenceNumber();
        Volatile.Write(ref _started, 1);
    }

    public void Stop()
    {
        var wasStarted = Interlocked.Exchange(ref _started, 0) != 0;
        var owner = _ownerHwnd;
        var previous = _previousWndProc;
        _previousWndProc = IntPtr.Zero;
        _ownerHwnd = IntPtr.Zero;
        if (wasStarted && owner != IntPtr.Zero)
        {
            _ = Win32ClipboardInterop.RemoveListener(owner);
            Win32ClipboardInterop.RestoreSubclass(owner, previous);
        }

        ReleaseExportHold();
        CancelPendingSoftLimits();
    }

    /// <summary>Confirms a soft-limit ingest (UI action) and returns the ingest result.</summary>
    public async Task<IngestSnapshotResult> ConfirmSoftLimitAsync(
        PendingSoftLimitIngest pending,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(pending);
        var result = await _ingestion.ConfirmSoftLimitAsync(pending, cancellationToken).ConfigureAwait(false);
        lock (_pendingSoftLimits) _pendingSoftLimits.Remove(pending);
        return result;
    }

    /// <summary>Cancels a soft-limit ingest (UI action) and releases its ingest leases.</summary>
    public void CancelSoftLimit(PendingSoftLimitIngest pending)
    {
        ArgumentNullException.ThrowIfNull(pending);
        lock (_pendingSoftLimits) _pendingSoftLimits.Remove(pending);
        _ingestion.CancelPendingSoftLimit(pending);
    }

    /// <summary>
    /// The single shared write path for Home / History / QuickPaste. Prepares the
    /// Core representation (lazy fetch included), then writes all formats in one
    /// clipboard transaction with a ≤2 s backoff retry.
    /// </summary>
    public async Task<ClipboardWriteResult> ApplyItemToClipboardAsync(
        NativeCore.HistoryItem item,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(item);
        PreparedClipboardPayload payload;
        try
        {
            payload = await _ingestion.PrepareClipboardWriteAsync(item, ct: cancellationToken).ConfigureAwait(false);
        }
        catch (OperationCanceledException)
        {
            throw;
        }
        catch (Exception error)
        {
            return ClipboardWriteResult.Fail(Describe(error));
        }

        try
        {
            var writeBudget = new OperationBudget(
                TimeSpan.FromMilliseconds(WriteRetryBudgetMs + 500),
                TimeSpan.FromMilliseconds(200),
                TimeSpan.FromSeconds(10));
            var bounded = await _boundedRunner.ExecuteAsync(
                ct => Task.Run(() => WriteWithRetry(() => TryWritePreparedTransaction(payload), ct), CancellationToken.None),
                writeBudget,
                cancellationToken).ConfigureAwait(false);
            if (!bounded.Succeeded || !bounded.Value.Success)
            {
                ReleaseExportLease(payload.ExportLease);
                return ClipboardWriteResult.Fail("The clipboard is busy or the item format could not be written. Try again.");
            }

            Interlocked.Increment(ref _writesSucceeded);
            OnManagedWriteSucceeded(payload, bounded.Value.Sequence);
            return ClipboardWriteResult.Ok(payload.ElapsedMs);
        }
        catch (OperationCanceledException)
        {
            ReleaseExportLease(payload.ExportLease);
            throw;
        }
        catch (Exception error)
        {
            ReleaseExportLease(payload.ExportLease);
            return ClipboardWriteResult.Fail(Describe(error));
        }
    }

    /// <summary>Internal text write (logs, diagnostics, tickets): no Core item, no echo.</summary>
    public async Task<ClipboardWriteResult> WriteInternalTextAsync(
        string text,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(text);
        try
        {
            var writeBudget = new OperationBudget(
                TimeSpan.FromMilliseconds(WriteRetryBudgetMs + 500),
                TimeSpan.FromMilliseconds(200),
                TimeSpan.FromSeconds(10));
            var bounded = await _boundedRunner.ExecuteAsync(
                ct => Task.Run(() => WriteWithRetry(() => TryWriteInternalTransaction(text), ct), CancellationToken.None),
                writeBudget,
                cancellationToken).ConfigureAwait(false);
            if (!bounded.Succeeded || !bounded.Value.Success)
            {
                return ClipboardWriteResult.Fail("The clipboard is busy. Close the app using it and try again.");
            }

            Interlocked.Increment(ref _writesSucceeded);
            OnInternalWriteSucceeded();
            return ClipboardWriteResult.Ok();
        }
        catch (OperationCanceledException)
        {
            throw;
        }
        catch (Exception error)
        {
            return ClipboardWriteResult.Fail(Describe(error));
        }
    }

    /// <summary>Reads clipboard text for ticket import without registering a capture.</summary>
    public string? TryReadTextWithoutCapture()
    {
        var owner = _ownerHwnd;
        var deadline = Environment.TickCount64 + 250;
        while (true)
        {
            if (Win32ClipboardInterop.Open(owner))
            {
                try
                {
                    return Win32ClipboardInterop.IsAvailable(Win32ClipboardInterop.CfUnicodeText)
                        ? Win32ClipboardInterop.ReadUnicodeText()
                        : null;
                }
                finally
                {
                    Win32ClipboardInterop.Close();
                }
            }

            if (Environment.TickCount64 >= deadline) return null;
            Thread.Sleep(15);
        }
    }

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0) return;
        Stop();
        GC.SuppressFinalize(this);
    }

    private static string Describe(Exception error) => error is NativeCore.CoreException
        ? $"Clipboard error: {error.Message}"
        : $"Clipboard error ({error.GetType().Name}).";

    private sealed record ExportHold(string ExportId, uint Sequence);
}
