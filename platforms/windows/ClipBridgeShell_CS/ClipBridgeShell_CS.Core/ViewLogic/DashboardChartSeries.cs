using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.ViewLogic;

public readonly record struct NormalizedPoint(double X, double Y);

public enum ChartValueKind
{
    Bytes,
    CountPerSlot,
}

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
    ChartValueKind ValueKind = ChartValueKind.Bytes)
{
    public string FormatValue(double rawValue)
    {
        var clamped = Math.Max(0.0, rawValue);
        return ValueKind == ChartValueKind.Bytes
            ? DisplayFormatters.FormatBytes((ulong)Math.Round(clamped))
            : $"{(int)Math.Round(clamped)} / slot";
    }
}

public sealed record DashboardChartsSnapshot(
    ChartSeriesSnapshot CacheBytesSeries,
    ChartSeriesSnapshot ActivitySeries,
    ChartSeriesSnapshot TransferSeries);

/// <summary>
/// Pure time-bucketing and coordinate projection for the 3 HomePage telemetry
/// sparklines (cache footprint, clipboard activity, and transfer throughput/bytes).
/// Keeps geometry math out of WinUI code-behind so every edge case is unit-tested.
/// </summary>
public static class DashboardChartSeries
{
    public const int DefaultBuckets = 16;

    public static DashboardChartsSnapshot Build(
        IReadOnlyList<NativeCore.HistoryItem> history,
        IReadOnlyList<NativeCore.TransferTask> transfers,
        long nowUnixMs,
        int bucketCount = DefaultBuckets,
        long windowMs = 60L * 60L * 1000L)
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
        var cacheDeltaBuckets = new double[bucketCount];
        var transferBuckets = new double[bucketCount];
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
                ChartValueKind.Bytes),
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
                ChartValueKind.CountPerSlot),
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
                ChartValueKind.Bytes));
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
