using System.Text.Json;
using System.Text.Json.Serialization;

using ClipBridgeShell_CS.Core.ViewLogic;

namespace ClipBridgeShell_CS.Core.Services;

public sealed record AggregatedTelemetryBucket(
    long BucketStartMs,
    int SampleCount,
    long ProcessPrivateBytesSum,
    long ProcessWorkingSetBytesSum,
    long ManagedHeapBytesSum,
    double CpuUsagePercentSum,
    long HandleCountSum,
    long GdiObjectCountSum,
    long UserObjectCountSum,
    bool CoreAvailable,
    long CoreBlobCacheBytesMax,
    long CoreSubsystemsBytesMax,
    int CoreSubsystemCountMax,
    long CoreBlobIngestsMax,
    long CoreDedupHitsMax,
    long CoreDedupBytesSavedMax,
    long BoundedTotalCallsMax,
    double BoundedP95MsMax,
    long BoundedMaxMsMax)
{
    public TelemetrySamplePoint ToRepresentativeSample()
    {
        var n = Math.Max(1, SampleCount);
        return new TelemetrySamplePoint(
            TimestampMs: BucketStartMs,
            ProcessPrivateBytes: ProcessPrivateBytesSum / n,
            ProcessWorkingSetBytes: ProcessWorkingSetBytesSum / n,
            ManagedHeapBytes: ManagedHeapBytesSum / n,
            CpuUsagePercent: Math.Round(CpuUsagePercentSum / n, 2),
            HandleCount: (int)(HandleCountSum / n),
            GdiObjectCount: (int)(GdiObjectCountSum / n),
            UserObjectCount: (int)(UserObjectCountSum / n),
            GcGen0: 0,
            GcGen1: 0,
            GcGen2: 0,
            CoreAvailable: CoreAvailable,
            CoreBlobCacheBytes: CoreBlobCacheBytesMax,
            CoreSubsystemsBytes: CoreSubsystemsBytesMax,
            CoreSubsystemCount: CoreSubsystemCountMax,
            CoreUptimeMs: 0,
            CoreBlobIngests: CoreBlobIngestsMax,
            CoreDedupHits: CoreDedupHitsMax,
            CoreDedupBytesSaved: CoreDedupBytesSavedMax,
            CoreBlobReads: 0,
            CoreClipboardIngests: 0,
            CoreGcRuns: 0,
            CoreGcBytesFreed: 0,
            BoundedTotalCalls: BoundedTotalCallsMax,
            BoundedSlowCalls: 0,
            BoundedTimeouts: 0,
            BoundedFailures: 0,
            BoundedP95Ms: BoundedP95MsMax,
            BoundedMaxMs: BoundedMaxMsMax,
            ClipboardCaptures: 0,
            ClipboardWrites: 0,
            PrivacyDropped: 0,
            EchoSuppressed: 0);
    }

    public static AggregatedTelemetryBucket Create(long bucketStartMs, TelemetrySamplePoint s) =>
        new(
            bucketStartMs,
            1,
            s.ProcessPrivateBytes,
            s.ProcessWorkingSetBytes,
            s.ManagedHeapBytes,
            s.CpuUsagePercent,
            s.HandleCount,
            s.GdiObjectCount,
            s.UserObjectCount,
            s.CoreAvailable,
            s.CoreBlobCacheBytes,
            s.CoreSubsystemsBytes,
            s.CoreSubsystemCount,
            s.CoreBlobIngests,
            s.CoreDedupHits,
            s.CoreDedupBytesSaved,
            s.BoundedTotalCalls,
            s.BoundedP95Ms,
            s.BoundedMaxMs);

    public AggregatedTelemetryBucket Merge(TelemetrySamplePoint s) =>
        this with
        {
            SampleCount = SampleCount + 1,
            ProcessPrivateBytesSum = ProcessPrivateBytesSum + s.ProcessPrivateBytes,
            ProcessWorkingSetBytesSum = ProcessWorkingSetBytesSum + s.ProcessWorkingSetBytes,
            ManagedHeapBytesSum = ManagedHeapBytesSum + s.ManagedHeapBytes,
            CpuUsagePercentSum = CpuUsagePercentSum + s.CpuUsagePercent,
            HandleCountSum = HandleCountSum + s.HandleCount,
            GdiObjectCountSum = GdiObjectCountSum + s.GdiObjectCount,
            UserObjectCountSum = UserObjectCountSum + s.UserObjectCount,
            CoreAvailable = CoreAvailable || s.CoreAvailable,
            CoreBlobCacheBytesMax = Math.Max(CoreBlobCacheBytesMax, s.CoreBlobCacheBytes),
            CoreSubsystemsBytesMax = Math.Max(CoreSubsystemsBytesMax, s.CoreSubsystemsBytes),
            CoreSubsystemCountMax = Math.Max(CoreSubsystemCountMax, s.CoreSubsystemCount),
            CoreBlobIngestsMax = Math.Max(CoreBlobIngestsMax, s.CoreBlobIngests),
            CoreDedupHitsMax = Math.Max(CoreDedupHitsMax, s.CoreDedupHits),
            CoreDedupBytesSavedMax = Math.Max(CoreDedupBytesSavedMax, s.CoreDedupBytesSaved),
            BoundedTotalCallsMax = Math.Max(BoundedTotalCallsMax, s.BoundedTotalCalls),
            BoundedP95MsMax = Math.Max(BoundedP95MsMax, s.BoundedP95Ms),
            BoundedMaxMsMax = Math.Max(BoundedMaxMsMax, s.BoundedMaxMs),
        };
}

public sealed record TelemetryHistoryEnvelope(
    int SchemaVersion,
    List<TelemetrySamplePoint> RawSamples,
    List<AggregatedTelemetryBucket> MinuteBuckets,
    List<AggregatedTelemetryBucket> HourBuckets,
    List<TelemetryEventMarker> Events);

public sealed record TelemetryWindowQueryResult(
    IReadOnlyList<TelemetrySamplePoint?> Samples,
    IReadOnlyList<TelemetryEventMarker> Events,
    long WindowMs);

[JsonSourceGenerationOptions(
    WriteIndented = false,
    PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase)]
[JsonSerializable(typeof(TelemetryHistoryEnvelope))]
internal sealed partial class TelemetryHistoryJsonContext : JsonSerializerContext
{
}

/// <summary>
/// Clean-room tiered Zero-PII telemetry history store (raw 15m -> 1m buckets 24h ->
/// 1h buckets 7d) with event markers, real gap detection across restarts/sleep, and
/// atomic file persistence. Zero NuGet dependencies, AOT/Trim clean.
/// </summary>
public sealed class TelemetryHistoryStore
{
    public const int SchemaVersion = 1;
    public const int MaxRawSamples = 450;
    public const int MaxMinuteBuckets = 1440;
    public const int MaxHourBuckets = 168;
    public const int MaxEvents = 200;
    private const long MinuteMs = 60_000L;
    private const long HourMs = 3_600_000L;

    private readonly object _gate = new();
    private readonly List<TelemetrySamplePoint> _raw = new(MaxRawSamples);
    private readonly List<AggregatedTelemetryBucket> _minutes = new(128);
    private readonly List<AggregatedTelemetryBucket> _hours = new(48);
    private readonly List<TelemetryEventMarker> _events = new(64);

    public void AppendSample(TelemetrySamplePoint sample)
    {
        lock (_gate)
        {
            _raw.Add(sample);
            while (_raw.Count > MaxRawSamples)
            {
                _raw.RemoveAt(0);
            }

            MergeBucket(_minutes, (sample.TimestampMs / MinuteMs) * MinuteMs, sample, MaxMinuteBuckets);
            MergeBucket(_hours, (sample.TimestampMs / HourMs) * HourMs, sample, MaxHourBuckets);
        }
    }

    public void AppendEvent(long timestampMs, string kind, string label, ChartReferenceSeverity severity = ChartReferenceSeverity.Neutral)
    {
        if (string.IsNullOrWhiteSpace(kind) || string.IsNullOrWhiteSpace(label))
        {
            return;
        }

        lock (_gate)
        {
            _events.Add(new TelemetryEventMarker(timestampMs, kind, label, severity));
            while (_events.Count > MaxEvents)
            {
                _events.RemoveAt(0);
            }
        }
    }

    public IReadOnlyList<TelemetrySamplePoint> GetRawSnapshot()
    {
        lock (_gate)
        {
            return _raw.ToArray();
        }
    }

    public TelemetryWindowQueryResult QueryWindow(DashboardTimeWindow window, long nowUnixMs)
    {
        var windowMs = DashboardChartSeries.GetWindowMs(window);
        var cutoff = nowUnixMs - windowMs;
        List<TelemetrySamplePoint> selected;
        List<TelemetryEventMarker> events;
        long gapThresholdMs;

        lock (_gate)
        {
            events = _events.Where(e => e.TimestampMs >= cutoff && e.TimestampMs <= nowUnixMs + 5000).ToList();

            switch (window)
            {
                case DashboardTimeWindow.FifteenMinutes:
                    selected = _raw.Where(s => s.TimestampMs >= cutoff).ToList();
                    gapThresholdMs = 30_000L;
                    break;
                case DashboardTimeWindow.OneHour:
                    selected = _minutes.Where(b => b.BucketStartMs >= cutoff)
                        .Select(b => b.ToRepresentativeSample())
                        .ToList();
                    if (selected.Count < 3)
                    {
                        selected = _raw.Where(s => s.TimestampMs >= cutoff).ToList();
                        gapThresholdMs = 30_000L;
                    }
                    else
                    {
                        gapThresholdMs = 3 * MinuteMs;
                    }

                    break;
                case DashboardTimeWindow.TwentyFourHours:
                    selected = _minutes.Where(b => b.BucketStartMs >= cutoff)
                        .Select(b => b.ToRepresentativeSample())
                        .ToList();
                    if (selected.Count < 3)
                    {
                        selected = _raw.Where(s => s.TimestampMs >= cutoff).ToList();
                        gapThresholdMs = 30_000L;
                    }
                    else
                    {
                        gapThresholdMs = 5 * MinuteMs;
                    }

                    break;
                default:
                    selected = _hours.Where(b => b.BucketStartMs >= cutoff)
                        .Select(b => b.ToRepresentativeSample())
                        .ToList();
                    if (selected.Count < 3)
                    {
                        selected = _minutes.Where(b => b.BucketStartMs >= cutoff)
                            .Select(b => b.ToRepresentativeSample())
                            .ToList();
                        gapThresholdMs = 5 * MinuteMs;
                    }
                    else
                    {
                        gapThresholdMs = 3 * HourMs;
                    }

                    if (selected.Count < 3)
                    {
                        selected = _raw.Where(s => s.TimestampMs >= cutoff).ToList();
                        gapThresholdMs = 30_000L;
                    }

                    break;
            }
        }

        if (selected.Count == 0)
        {
            return new TelemetryWindowQueryResult(Array.Empty<TelemetrySamplePoint?>(), events, windowMs);
        }

        var gapped = new List<TelemetrySamplePoint?>(selected.Count + 8);
        for (var i = 0; i < selected.Count; i++)
        {
            if (i > 0 && selected[i].TimestampMs - selected[i - 1].TimestampMs > gapThresholdMs)
            {
                gapped.Add(null);
            }

            gapped.Add(selected[i]);
        }

        var actualSpan = selected.Count >= 2
            ? Math.Max(4_000L, selected[^1].TimestampMs - selected[0].TimestampMs)
            : Math.Min(windowMs, 4_000L);
        return new TelemetryWindowQueryResult(gapped, events, actualSpan);
    }

    public void LoadFromFile(string path)
    {
        if (string.IsNullOrWhiteSpace(path) || !File.Exists(path))
        {
            return;
        }

        try
        {
            var json = File.ReadAllText(path);
            var env = JsonSerializer.Deserialize(json, TelemetryHistoryJsonContext.Default.TelemetryHistoryEnvelope);
            if (env is null || env.SchemaVersion != SchemaVersion)
            {
                return;
            }

            lock (_gate)
            {
                _raw.Clear();
                _minutes.Clear();
                _hours.Clear();
                _events.Clear();
                if (env.RawSamples is not null) _raw.AddRange(env.RawSamples.TakeLast(MaxRawSamples));
                if (env.MinuteBuckets is not null) _minutes.AddRange(env.MinuteBuckets.TakeLast(MaxMinuteBuckets));
                if (env.HourBuckets is not null) _hours.AddRange(env.HourBuckets.TakeLast(MaxHourBuckets));
                if (env.Events is not null) _events.AddRange(env.Events.TakeLast(MaxEvents));
            }
        }
        catch (Exception)
        {
        }
    }

    public async Task SaveToFileAsync(string path, CancellationToken cancellationToken = default)
    {
        if (string.IsNullOrWhiteSpace(path))
        {
            return;
        }

        TelemetryHistoryEnvelope snapshot;
        lock (_gate)
        {
            snapshot = new TelemetryHistoryEnvelope(
                SchemaVersion,
                new List<TelemetrySamplePoint>(_raw),
                new List<AggregatedTelemetryBucket>(_minutes),
                new List<AggregatedTelemetryBucket>(_hours),
                new List<TelemetryEventMarker>(_events));
        }

        var json = JsonSerializer.Serialize(snapshot, TelemetryHistoryJsonContext.Default.TelemetryHistoryEnvelope);
        await AtomicFileWriter.WriteAllTextAtomicAsync(path, json, cancellationToken: cancellationToken).ConfigureAwait(false);
    }

    private static void MergeBucket(
        List<AggregatedTelemetryBucket> list,
        long bucketStartMs,
        TelemetrySamplePoint sample,
        int maxCount)
    {
        if (list.Count > 0 && list[^1].BucketStartMs == bucketStartMs)
        {
            list[^1] = list[^1].Merge(sample);
        }
        else
        {
            list.Add(AggregatedTelemetryBucket.Create(bucketStartMs, sample));
            while (list.Count > maxCount)
            {
                list.RemoveAt(0);
            }
        }
    }
}
