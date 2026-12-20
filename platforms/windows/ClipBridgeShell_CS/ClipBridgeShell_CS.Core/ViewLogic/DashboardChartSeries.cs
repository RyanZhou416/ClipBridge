using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.ViewLogic;

public readonly record struct NormalizedPoint(double X, double Y);

public enum ChartValueKind
{
    Bytes,
    BytesPerSec,
    CountPerSlot,
    Percent,
    Milliseconds,
    Objects,
}

public enum DashboardTimeWindow
{
    FifteenMinutes,
    OneHour,
    TwentyFourHours,
    SevenDays,
}

public readonly record struct ResourceSamplePoint(
    long TimestampMs,
    long ProcessPrivateBytes,
    long CoreSubsystemsBytes,
    int HandleCount);

public sealed record ChartSeriesSnapshot(
    IReadOnlyList<double> RawBuckets,
    IReadOnlyList<NormalizedPoint> PolylinePoints,
    double PeakValue,
    string PeakLabel,
    double CeilingValue = 0,
    string CeilingLabel = "",
    double LatestValue = 0,
    string LatestLabel = "",
    long WindowMs = 60L * 60L * 1000L,
    ChartValueKind ValueKind = ChartValueKind.Bytes,
    IReadOnlyList<double>? SecondaryRawBuckets = null,
    IReadOnlyList<NormalizedPoint>? SecondaryPolylinePoints = null,
    string PrimarySeriesLabel = "",
    string SecondarySeriesLabel = "",
    string SecondaryLatestLabel = "")
{
    public string FormatValue(double rawValue) => ChartCurveMath.FormatUnitValue(rawValue, ValueKind);
}

public sealed record DashboardChartsSnapshot(
    ChartSeriesSnapshot CacheBytesSeries,
    ChartSeriesSnapshot ActivitySeries,
    ChartSeriesSnapshot TransferSeries,
    ChartSeriesSnapshot ResourceSeries);

/// <summary>
/// Pure time-bucketing and coordinate projection for the 4 HomePage dual-series
/// telemetry charts (cache footprint, clipboard activity, transfer throughput/bytes,
/// and live process/Core resource memory).
/// Keeps geometry math out of WinUI code-behind so every edge case is unit-tested.
/// </summary>
public static class DashboardChartSeries
{
    public const int DefaultBuckets = 16;

    public static long GetWindowMs(DashboardTimeWindow window) => window switch
    {
        DashboardTimeWindow.FifteenMinutes => 15L * 60L * 1000L,
        DashboardTimeWindow.TwentyFourHours => 24L * 60L * 60L * 1000L,
        DashboardTimeWindow.SevenDays => 7L * 24L * 60L * 60L * 1000L,
        _ => 60L * 60L * 1000L,
    };

    public static int GetBucketCount(DashboardTimeWindow window) => window switch
    {
        DashboardTimeWindow.FifteenMinutes => 15,
        DashboardTimeWindow.TwentyFourHours => 24,
        DashboardTimeWindow.SevenDays => 28,
        _ => 20,
    };

    public static DashboardChartsSnapshot Build(
        IReadOnlyList<NativeCore.HistoryItem> history,
        IReadOnlyList<NativeCore.TransferTask> transfers,
        long nowUnixMs,
        int bucketCount = DefaultBuckets,
        long windowMs = 60L * 60L * 1000L,
        IReadOnlyList<ResourceSamplePoint>? resourceSamples = null)
    {
        ArgumentNullException.ThrowIfNull(history);
        ArgumentNullException.ThrowIfNull(transfers);
        if (bucketCount < 2)
        {
            throw new ArgumentOutOfRangeException(nameof(bucketCount), "Bucket count must be >= 2.");
        }

        if (windowMs <= 0)
        {
            throw new ArgumentOutOfRangeException(nameof(windowMs), "Window must be positive.");
        }

        var activityBuckets = new double[bucketCount];
        var richActivityBuckets = new double[bucketCount];
        var cacheDeltaBuckets = new double[bucketCount];
        var transferBuckets = new double[bucketCount];
        var transferDoneBuckets = new double[bucketCount];
        var windowStart = nowUnixMs - windowMs;
        var stepMs = (double)windowMs / bucketCount;

        double baselineCache = 0;
        foreach (var item in history)
        {
            var bytes = (double)item.TotalBytes;
            if (item.CreatedMs < windowStart)
            {
                baselineCache += bytes;
                continue;
            }

            var idx = Math.Clamp((int)((item.CreatedMs - windowStart) / stepMs), 0, bucketCount - 1);
            activityBuckets[idx] += 1.0;
            if (item.Kind != NativeCore.ItemKind.Text)
            {
                richActivityBuckets[idx] += 1.0;
            }

            cacheDeltaBuckets[idx] += bytes;
        }

        var cacheBuckets = new double[bucketCount];
        var running = baselineCache;
        for (var i = 0; i < bucketCount; i++)
        {
            running += cacheDeltaBuckets[i];
            cacheBuckets[i] = running;
        }

        foreach (var task in transfers)
        {
            var ts = task.UpdatedTsMs > 0 ? task.UpdatedTsMs : task.CreatedTsMs;
            var idx = ts < windowStart
                ? 0
                : Math.Clamp((int)((ts - windowStart) / stepMs), 0, bucketCount - 1);
            transferBuckets[idx] += (double)Math.Max(task.BytesDone, task.BytesTotal);
            transferDoneBuckets[idx] += (double)task.BytesDone;
        }

        var cachePeak = cacheBuckets.Max();
        var activityPeak = activityBuckets.Max();
        var transferPeak = transferBuckets.Max();

        var cacheCeiling = ChartCurveMath.ComputeByteCeiling(cachePeak);
        var activityCeiling = ChartCurveMath.ComputeCountCeiling(activityPeak);
        var transferCeiling = ChartCurveMath.ComputeByteCeiling(transferPeak);

        var cacheLatest = cacheBuckets[^1];
        var activityLatest = activityBuckets[^1];
        var transferLatest = transferBuckets[^1];
        var cacheDeltaLatest = cacheDeltaBuckets[^1];
        var richActivityLatest = richActivityBuckets[^1];
        var transferDoneLatest = transferDoneBuckets[^1];

        var resourceSeries = BuildResourceSeries(resourceSamples);

        return new DashboardChartsSnapshot(
            CacheBytesSeries: new ChartSeriesSnapshot(
                cacheBuckets,
                NormalizeToUnitBox(cacheBuckets, cacheCeiling.Value),
                cachePeak,
                DisplayFormatters.FormatBytes((ulong)Math.Max(0, Math.Round(cachePeak))),
                cacheCeiling.Value,
                cacheCeiling.Label,
                cacheLatest,
                DisplayFormatters.FormatBytes((ulong)Math.Max(0, Math.Round(cacheLatest))),
                windowMs,
                ChartValueKind.Bytes,
                cacheDeltaBuckets,
                NormalizeToUnitBox(cacheDeltaBuckets, cacheCeiling.Value),
                "Total",
                "Delta",
                DisplayFormatters.FormatBytes((ulong)Math.Max(0, Math.Round(cacheDeltaLatest)))),
            ActivitySeries: new ChartSeriesSnapshot(
                activityBuckets,
                NormalizeToUnitBox(activityBuckets, activityCeiling.Value),
                activityPeak,
                $"{(int)Math.Round(activityPeak)} / slot",
                activityCeiling.Value,
                activityCeiling.Label,
                activityLatest,
                $"{(int)Math.Round(activityLatest)} / slot",
                windowMs,
                ChartValueKind.CountPerSlot,
                richActivityBuckets,
                NormalizeToUnitBox(richActivityBuckets, activityCeiling.Value),
                "All",
                "Rich",
                $"{(int)Math.Round(richActivityLatest)} / slot"),
            TransferSeries: new ChartSeriesSnapshot(
                transferBuckets,
                NormalizeToUnitBox(transferBuckets, transferCeiling.Value),
                transferPeak,
                DisplayFormatters.FormatBytes((ulong)Math.Max(0, Math.Round(transferPeak))),
                transferCeiling.Value,
                transferCeiling.Label,
                transferLatest,
                DisplayFormatters.FormatBytes((ulong)Math.Max(0, Math.Round(transferLatest))),
                windowMs,
                ChartValueKind.Bytes,
                transferDoneBuckets,
                NormalizeToUnitBox(transferDoneBuckets, transferCeiling.Value),
                "Total",
                "Done",
                DisplayFormatters.FormatBytes((ulong)Math.Max(0, Math.Round(transferDoneLatest)))),
            ResourceSeries: resourceSeries);
    }

    /// <summary>
    /// Projects live Zero-PII process private memory (primary) and Rust Core
    /// subsystem footprint (secondary) into a smooth telemetry chart series.
    /// </summary>
    public static ChartSeriesSnapshot BuildResourceSeries(IReadOnlyList<ResourceSamplePoint>? samples)
    {
        if (samples is null || samples.Count == 0)
        {
            var zeros = new double[] { 0.0, 0.0 };
            var zeroCeil = ChartCurveMath.ComputeByteCeiling(0, minBytes: 64.0 * 1024.0 * 1024.0);
            return new ChartSeriesSnapshot(
                zeros,
                NormalizeToUnitBox(zeros, zeroCeil.Value),
                0.0,
                "0 B",
                zeroCeil.Value,
                zeroCeil.Label,
                0.0,
                "0 B",
                60_000L,
                ChartValueKind.Bytes,
                zeros,
                NormalizeToUnitBox(zeros, zeroCeil.Value),
                "Process",
                "Core",
                "0 B");
        }

        double[] processValues;
        double[] coreValues;
        long spanMs;
        if (samples.Count == 1)
        {
            var p = Math.Max(0.0, samples[0].ProcessPrivateBytes);
            var c = Math.Max(0.0, samples[0].CoreSubsystemsBytes);
            processValues = new[] { p, p };
            coreValues = new[] { c, c };
            spanMs = 3_000L;
        }
        else
        {
            processValues = new double[samples.Count];
            coreValues = new double[samples.Count];
            for (var i = 0; i < samples.Count; i++)
            {
                processValues[i] = Math.Max(0.0, samples[i].ProcessPrivateBytes);
                coreValues[i] = Math.Max(0.0, samples[i].CoreSubsystemsBytes);
            }

            spanMs = Math.Max(3_000L, samples[^1].TimestampMs - samples[0].TimestampMs);
        }

        var peak = Math.Max(processValues.Max(), coreValues.Max());
        var ceiling = ChartCurveMath.ComputeByteCeiling(peak, minBytes: 64.0 * 1024.0 * 1024.0);
        var latestProc = processValues[^1];
        var latestCore = coreValues[^1];

        return new ChartSeriesSnapshot(
            processValues,
            NormalizeToUnitBox(processValues, ceiling.Value),
            peak,
            DisplayFormatters.FormatBytes((ulong)Math.Max(0, Math.Round(peak))),
            ceiling.Value,
            ceiling.Label,
            latestProc,
            DisplayFormatters.FormatBytes((ulong)Math.Max(0, Math.Round(latestProc))),
            spanMs,
            ChartValueKind.Bytes,
            coreValues,
            NormalizeToUnitBox(coreValues, ceiling.Value),
            "Process",
            "Core",
            DisplayFormatters.FormatBytes((ulong)Math.Max(0, Math.Round(latestCore))));
    }

    /// <summary>
    /// Projects bucket values into normalized [0,1]x[0,1] canvas coordinates where
    /// Y=0 is the top and Y=1 is the bottom baseline.
    /// </summary>
    public static IReadOnlyList<NormalizedPoint> NormalizeToUnitBox(IReadOnlyList<double> values, double? explicitCeiling = null)
    {
        ArgumentNullException.ThrowIfNull(values);
        if (values.Count == 0)
        {
            return Array.Empty<NormalizedPoint>();
        }

        if (values.Count == 1)
        {
            return new[] { new NormalizedPoint(0.0, 0.85), new NormalizedPoint(1.0, 0.85) };
        }

        var max = explicitCeiling is > 0 ? explicitCeiling.Value : values.Max();
        var points = new NormalizedPoint[values.Count];
        for (var i = 0; i < values.Count; i++)
        {
            var x = (double)i / (values.Count - 1);
            var ratio = max > 0 ? Math.Clamp(values[i] / max, 0.0, 1.0) : 0.0;
            // Reserve 12% top headroom and 10% bottom padding so flat zero lines remain visible.
            var y = 0.90 - (ratio * 0.78);
            points[i] = new NormalizedPoint(Math.Round(x, 4), Math.Round(y, 4));
        }

        return points;
    }
}
