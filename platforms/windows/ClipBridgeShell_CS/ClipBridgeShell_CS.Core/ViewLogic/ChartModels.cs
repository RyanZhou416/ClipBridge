using System.Globalization;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace ClipBridgeShell_CS.Core.ViewLogic;

public enum ChartSeriesRenderMode
{
    SmoothArea,
    SmoothLine,
    DashedLine,
    StepLine,
    StackedBar,
    GroupedBar,
}

public enum ChartAxisSide
{
    Left,
    Right,
}

public enum ChartReferenceSeverity
{
    Neutral,
    Warning,
    Danger,
}

public sealed record ChartReferenceLine(
    double Value,
    string Label,
    ChartAxisSide Axis = ChartAxisSide.Left,
    ChartReferenceSeverity Severity = ChartReferenceSeverity.Neutral);

public sealed record ChartEventMarker(
    double NormalizedX,
    string Label,
    ChartReferenceSeverity Severity = ChartReferenceSeverity.Neutral);

public sealed record TelemetryEventMarker(
    long TimestampMs,
    string Kind,
    string Label,
    ChartReferenceSeverity Severity = ChartReferenceSeverity.Neutral);

public readonly record struct ChartSeriesStats(
    double Min,
    double Avg,
    double P50,
    double P95,
    double Max,
    double Latest,
    double? DeltaPercent,
    int ValidSampleCount);

public sealed record ChartSeriesTrack(
    string Id,
    string Label,
    string ColorKey,
    ChartSeriesRenderMode RenderMode,
    ChartAxisSide Axis,
    ChartValueKind ValueKind,
    IReadOnlyList<double?> RawValues,
    ChartSeriesStats Stats);

public sealed record MultiSeriesChartModel(
    IReadOnlyList<ChartSeriesTrack> Tracks,
    IReadOnlyList<ChartReferenceLine> ReferenceLines,
    long WindowMs,
    string SyncGroup,
    ChartValueKind LeftUnit,
    ChartValueKind? RightUnit = null,
    double LeftMinCeiling = 0,
    double? RightMinCeiling = null,
    IReadOnlyList<ChartEventMarker>? EventMarkers = null);

public sealed record BreakdownSlice(
    string Id,
    string Label,
    double Value,
    string FormattedValue,
    double SharePercent,
    string ColorKey);

public sealed record DistributionBreakdown(
    string TotalLabel,
    IReadOnlyList<BreakdownSlice> Slices);

/// <summary>
/// Rich live telemetry snapshot sampled by the app-level singleton sampler
/// (Zero-PII: strictly numeric process, OS object, GC, clipboard pipeline, and Rust Core ledger metrics).
/// </summary>
public readonly record struct TelemetrySamplePoint(
    long TimestampMs,
    long ProcessPrivateBytes,
    long ProcessWorkingSetBytes,
    long ManagedHeapBytes,
    double CpuUsagePercent,
    int HandleCount,
    int GdiObjectCount,
    int UserObjectCount,
    int GcGen0,
    int GcGen1,
    int GcGen2,
    bool CoreAvailable,
    long CoreBlobCacheBytes,
    long CoreSubsystemsBytes,
    int CoreSubsystemCount,
    long CoreUptimeMs,
    long CoreBlobIngests,
    long CoreDedupHits,
    long CoreDedupBytesSaved,
    long CoreBlobReads,
    long CoreClipboardIngests,
    long CoreGcRuns,
    long CoreGcBytesFreed,
    long BoundedTotalCalls,
    long BoundedSlowCalls,
    long BoundedTimeouts,
    long BoundedFailures,
    double BoundedP95Ms,
    long BoundedMaxMs,
    int ClipboardCaptures,
    int ClipboardWrites,
    int PrivacyDropped,
    int EchoSuppressed);

public sealed record DashboardTelemetryBoard(
    DashboardTimeWindow TimeWindow,
    MultiSeriesChartModel CacheQuotaChart,
    MultiSeriesChartModel ActivityMixChart,
    MultiSeriesChartModel TransferFlowChart,
    MultiSeriesChartModel MemoryLedgerChart,
    MultiSeriesChartModel CpuAndObjectsChart,
    MultiSeriesChartModel PipelineLatencyChart,
    DistributionBreakdown ContentTypeBytesBreakdown,
    DistributionBreakdown ItemSizeHistogramBreakdown,
    double CacheQuotaPercent,
    string CacheQuotaLabel,
    double TransferSuccessPercent,
    double DedupHitRatePercent);

/// <summary>
/// Zero-PII JSON and CSV exporters for live telemetry snapshots and board analytics.
/// </summary>
public static class TelemetryExportFormatter
{
    public static string ToJson(
        IReadOnlyList<TelemetrySamplePoint> samples,
        DashboardTelemetryBoard board)
    {
        ArgumentNullException.ThrowIfNull(samples);
        ArgumentNullException.ThrowIfNull(board);

        var sampleArr = new JsonArray();
        foreach (var s in samples)
        {
            sampleArr.Add(new JsonObject
            {
                ["timestampMs"] = s.TimestampMs,
                ["processPrivateBytes"] = s.ProcessPrivateBytes,
                ["processWorkingSetBytes"] = s.ProcessWorkingSetBytes,
                ["managedHeapBytes"] = s.ManagedHeapBytes,
                ["cpuUsagePercent"] = Math.Round(s.CpuUsagePercent, 2),
                ["handleCount"] = s.HandleCount,
                ["gdiObjects"] = s.GdiObjectCount,
                ["userObjects"] = s.UserObjectCount,
                ["gcGen0"] = s.GcGen0,
                ["gcGen1"] = s.GcGen1,
                ["gcGen2"] = s.GcGen2,
                ["coreAvailable"] = s.CoreAvailable,
                ["coreBlobCacheBytes"] = s.CoreBlobCacheBytes,
                ["coreSubsystemsBytes"] = s.CoreSubsystemsBytes,
                ["coreDedupHits"] = s.CoreDedupHits,
                ["coreDedupBytesSaved"] = s.CoreDedupBytesSaved,
                ["coreBlobReads"] = s.CoreBlobReads,
                ["coreClipboardIngests"] = s.CoreClipboardIngests,
                ["boundedTotalCalls"] = s.BoundedTotalCalls,
                ["boundedTimeouts"] = s.BoundedTimeouts,
                ["boundedP95Ms"] = Math.Round(s.BoundedP95Ms, 2),
                ["boundedMaxMs"] = s.BoundedMaxMs,
                ["privacyDropped"] = s.PrivacyDropped,
                ["echoSuppressed"] = s.EchoSuppressed,
            });
        }

        var root = new JsonObject
        {
            ["schemaVersion"] = 1,
            ["exportedAtUtc"] = DateTimeOffset.UtcNow.ToString("O", CultureInfo.InvariantCulture),
            ["zeroPii"] = true,
            ["timeWindow"] = board.TimeWindow.ToString(),
            ["summary"] = new JsonObject
            {
                ["cacheQuotaPercent"] = Math.Round(board.CacheQuotaPercent, 2),
                ["cacheQuotaLabel"] = board.CacheQuotaLabel,
                ["transferSuccessPercent"] = Math.Round(board.TransferSuccessPercent, 2),
                ["dedupHitRatePercent"] = Math.Round(board.DedupHitRatePercent, 2),
            },
            ["samples"] = sampleArr,
        };

        return root.ToJsonString(new JsonSerializerOptions { WriteIndented = true });
    }

    public static string ToCsv(IReadOnlyList<TelemetrySamplePoint> samples)
    {
        ArgumentNullException.ThrowIfNull(samples);
        var sb = new StringBuilder();
        sb.AppendLine("timestamp_ms,private_bytes,working_set_bytes,managed_heap_bytes,cpu_pct,handles,gdi,user,core_cache_bytes,core_sub_bytes,core_dedup_hits,bounded_calls,bounded_p95_ms,bounded_max_ms,privacy_dropped,echo_suppressed");
        foreach (var s in samples)
        {
            sb.AppendLine(string.Create(
                CultureInfo.InvariantCulture,
                $"{s.TimestampMs},{s.ProcessPrivateBytes},{s.ProcessWorkingSetBytes},{s.ManagedHeapBytes},{s.CpuUsagePercent:0.##},{s.HandleCount},{s.GdiObjectCount},{s.UserObjectCount},{s.CoreBlobCacheBytes},{s.CoreSubsystemsBytes},{s.CoreDedupHits},{s.BoundedTotalCalls},{s.BoundedP95Ms:0.##},{s.BoundedMaxMs},{s.PrivacyDropped},{s.EchoSuppressed}"));
        }

        return sb.ToString();
    }
}
