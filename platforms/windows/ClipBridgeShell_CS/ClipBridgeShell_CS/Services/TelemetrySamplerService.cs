using System.Diagnostics;
using System.Runtime.InteropServices;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.ViewLogic;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// App-level singleton live telemetry sampler maintaining a persistent ring
/// buffer (180 samples) across page navigations. Collects Zero-PII process
/// memory/CPU/handles/GDI/USER/GC counters, clipboard pipeline latencies,
/// and all 9 Rust Core operational subsystems.
/// </summary>
public sealed partial class TelemetrySamplerService : IDisposable
{
    public const int MaxSamples = 180;
    private const int ActiveIntervalMs = 2000;
    private const int BackgroundIntervalMs = 15000;
    private const int PersistEverySamples = 15;
    private const uint GrGdiObjects = 0;
    private const uint GrUserObjects = 1;

    private readonly CoreLifecycleHost _core;
    private readonly BoundedOperationRunner _boundedRunner;
    private readonly ClipboardAdapter _clipboard;
    private readonly string _historyFilePath;
    private readonly TelemetryHistoryStore _historyStore = new();
    private readonly object _gate = new();
    private Timer? _timer;
    private TimeSpan _lastCpuTime;
    private long _lastCpuWallMs;
    private bool _hasCpuBaseline;
    private bool _isPaused;
    private bool _backgroundMode;
    private int _samplesSincePersist;
    private long _lastObservedSlowCalls;
    private long _lastObservedGcRuns;
    private bool _disposed;

    public TelemetrySamplerService(
        CoreLifecycleHost core,
        BoundedOperationRunner boundedRunner,
        ClipboardAdapter clipboard,
        AppPaths paths)
    {
        _core = core ?? throw new ArgumentNullException(nameof(core));
        _boundedRunner = boundedRunner ?? throw new ArgumentNullException(nameof(boundedRunner));
        _clipboard = clipboard ?? throw new ArgumentNullException(nameof(clipboard));
        _historyFilePath = Path.Combine((paths ?? throw new ArgumentNullException(nameof(paths))).AppDataDir, "telemetry-history.json");
    }

    public event EventHandler<TelemetrySamplePoint>? SampleCaptured;

    public bool IsPaused
    {
        get
        {
            lock (_gate) { return _isPaused; }
        }
        set
        {
            lock (_gate) { _isPaused = value; }
        }
    }

    public void Start(int intervalMs = 2000)
    {
        _historyStore.LoadFromFile(_historyFilePath);
        lock (_gate)
        {
            if (_disposed || _timer is not null)
            {
                return;
            }

            var period = Math.Max(500, intervalMs);
            _timer = new Timer(OnTimerTick, null, period, period);
        }

        SampleNow();
    }

    public void SetBackgroundMode(bool background)
    {
        lock (_gate)
        {
            if (_disposed || _backgroundMode == background)
            {
                return;
            }

            _backgroundMode = background;
            var period = background ? BackgroundIntervalMs : ActiveIntervalMs;
            _timer?.Change(period, period);
        }

        if (!background && !IsPaused)
        {
            SampleNow();
        }
    }

    public void RecordEvent(string kind, string label, ChartReferenceSeverity severity = ChartReferenceSeverity.Neutral) =>
        _historyStore.AppendEvent(DateTimeOffset.UtcNow.ToUnixTimeMilliseconds(), kind, label, severity);

    public TelemetryWindowQueryResult QueryWindow(DashboardTimeWindow window, long nowUnixMs) =>
        _historyStore.QueryWindow(window, nowUnixMs);

    public TelemetrySamplePoint SampleNow()
    {
        var point = CapturePoint();
        var shouldPersist = false;
        lock (_gate)
        {
            if (_disposed)
            {
                return point;
            }

            _historyStore.AppendSample(point);
            if (point.BoundedSlowCalls > _lastObservedSlowCalls)
            {
                _lastObservedSlowCalls = point.BoundedSlowCalls;
                _historyStore.AppendEvent(point.TimestampMs, "SlowClipboard", $"Slow clipboard ({point.BoundedMaxMs} ms)", ChartReferenceSeverity.Warning);
            }

            if (point.CoreGcRuns > _lastObservedGcRuns)
            {
                _lastObservedGcRuns = point.CoreGcRuns;
                _historyStore.AppendEvent(point.TimestampMs, "GcRun", "Core GC", ChartReferenceSeverity.Neutral);
            }

            _samplesSincePersist++;
            if (_samplesSincePersist >= PersistEverySamples)
            {
                _samplesSincePersist = 0;
                shouldPersist = true;
            }
        }

        if (shouldPersist)
        {
            _ = PersistSafeAsync();
        }

        SampleCaptured?.Invoke(this, point);
        return point;
    }

    public IReadOnlyList<TelemetrySamplePoint> GetSamplesSnapshot() => _historyStore.GetRawSnapshot();

    public void Dispose()
    {
        Timer? timer;
        lock (_gate)
        {
            if (_disposed)
            {
                return;
            }

            _disposed = true;
            timer = _timer;
            _timer = null;
        }

        timer?.Dispose();
        try { _historyStore.SaveToFileAsync(_historyFilePath).GetAwaiter().GetResult(); }
        catch (Exception) { }
    }

    private async Task PersistSafeAsync()
    {
        try { await _historyStore.SaveToFileAsync(_historyFilePath).ConfigureAwait(false); }
        catch (Exception) { }
    }

    private void OnTimerTick(object? state)
    {
        if (IsPaused)
        {
            return;
        }

        try
        {
            SampleNow();
        }
        catch (Exception)
        {
        }
    }

    private TelemetrySamplePoint CapturePoint()
    {
        var nowMs = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        long privBytes = 0;
        long wsBytes = 0;
        var handleCount = 0;
        var gdiCount = 0;
        var userCount = 0;
        double cpuPct = 0;

        try
        {
            using var proc = Process.GetCurrentProcess();
            proc.Refresh();
            privBytes = Math.Max(0, proc.PrivateMemorySize64);
            wsBytes = Math.Max(0, proc.WorkingSet64);
            handleCount = Math.Max(0, proc.HandleCount);
            var procHandle = proc.Handle;
            gdiCount = (int)GetGuiResources(procHandle, GrGdiObjects);
            userCount = (int)GetGuiResources(procHandle, GrUserObjects);

            var cpuNow = proc.TotalProcessorTime;
            lock (_gate)
            {
                if (_hasCpuBaseline && nowMs > _lastCpuWallMs)
                {
                    var wallMs = (double)(nowMs - _lastCpuWallMs);
                    var cpuDeltaMs = (cpuNow - _lastCpuTime).TotalMilliseconds;
                    var cores = Math.Max(1, Environment.ProcessorCount);
                    cpuPct = Math.Clamp((cpuDeltaMs / (wallMs * cores)) * 100.0, 0.0, 100.0);
                }

                _lastCpuTime = cpuNow;
                _lastCpuWallMs = nowMs;
                _hasCpuBaseline = true;
            }
        }
        catch (Exception)
        {
        }

        var managedHeap = Math.Max(0L, GC.GetTotalMemory(forceFullCollection: false));
        var gen0 = GC.CollectionCount(0);
        var gen1 = GC.CollectionCount(1);
        var gen2 = GC.CollectionCount(2);

        var coreAvailable = false;
        long coreCacheBytes = 0;
        long coreSubBytes = 0;
        var coreSubCount = 0;
        long coreUptimeMs = 0;
        long blobIngests = 0;
        long dedupHits = 0;
        long dedupBytesSaved = 0;
        long blobReads = 0;
        long clipIngests = 0;
        long gcRuns = 0;
        long gcBytesFreed = 0;

        if (_core.State == CoreState.Ready)
        {
            try
            {
                var diag = _core.GetDiagnosticsSnapshot();
                coreAvailable = true;
                coreUptimeMs = (long)diag.UptimeMs;
                foreach (var sub in diag.Subsystems)
                {
                    coreSubCount++;
                    switch (sub.Name)
                    {
                        case "blob_cache":
                            coreCacheBytes = (long)sub.Bytes;
                            coreSubBytes += (long)sub.Bytes;
                            blobIngests = (long)sub.Count;
                            break;
                        case "blob_dedup_saved":
                            dedupHits = (long)sub.Count;
                            dedupBytesSaved = (long)sub.Bytes;
                            break;
                        case "blob_reads":
                            blobReads = (long)sub.Count;
                            break;
                        case "clipboard_ingests":
                            clipIngests = (long)sub.Count;
                            break;
                        case "gc_reclaimed":
                            gcRuns = (long)sub.Count;
                            gcBytesFreed = (long)sub.Bytes;
                            break;
                        default:
                            coreSubBytes += (long)sub.Bytes;
                            break;
                    }
                }
            }
            catch (Exception)
            {
            }
        }

        var bounded = _boundedRunner.GetSnapshot();
        return new TelemetrySamplePoint(
            TimestampMs: nowMs,
            ProcessPrivateBytes: privBytes,
            ProcessWorkingSetBytes: wsBytes,
            ManagedHeapBytes: managedHeap,
            CpuUsagePercent: Math.Round(cpuPct, 2),
            HandleCount: handleCount,
            GdiObjectCount: gdiCount,
            UserObjectCount: userCount,
            GcGen0: gen0,
            GcGen1: gen1,
            GcGen2: gen2,
            CoreAvailable: coreAvailable,
            CoreBlobCacheBytes: coreCacheBytes,
            CoreSubsystemsBytes: coreSubBytes,
            CoreSubsystemCount: coreSubCount,
            CoreUptimeMs: coreUptimeMs,
            CoreBlobIngests: blobIngests,
            CoreDedupHits: dedupHits,
            CoreDedupBytesSaved: dedupBytesSaved,
            CoreBlobReads: blobReads,
            CoreClipboardIngests: clipIngests,
            CoreGcRuns: gcRuns,
            CoreGcBytesFreed: gcBytesFreed,
            BoundedTotalCalls: bounded.TotalCalls,
            BoundedSlowCalls: bounded.SlowCalls,
            BoundedTimeouts: bounded.Timeouts,
            BoundedFailures: bounded.Failures,
            BoundedP95Ms: bounded.P95ElapsedMs,
            BoundedMaxMs: bounded.MaxElapsedMs,
            ClipboardCaptures: _clipboard.CapturesSucceededCount,
            ClipboardWrites: _clipboard.WritesSucceededCount,
            PrivacyDropped: _clipboard.PrivacyDroppedCount,
            EchoSuppressed: _clipboard.EchoSuppressedCount);
    }

    [LibraryImport("user32.dll")]
    private static partial uint GetGuiResources(IntPtr hProcess, uint uiFlags);
}
