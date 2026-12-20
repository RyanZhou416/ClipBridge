using System.Globalization;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.ViewLogic;

/// <summary>
/// Pure, zero-NuGet analytics builder producing the 6 multi-series telemetry charts
/// and 2 distribution breakdowns for ClipBridge's interactive telemetry workbench.
/// </summary>
public static class TelemetryBoardBuilder
{
    public static DashboardTelemetryBoard Build(
        IReadOnlyList<NativeCore.HistoryItem> history,
        IReadOnlyList<NativeCore.TransferTask> transfers,
        IReadOnlyList<TelemetrySamplePoint> samples,
        DashboardTimeWindow window,
        long nowUnixMs,
        ulong cacheMaxBytes = 0,
        IReadOnlyList<TelemetrySamplePoint?>? tieredWindowSamples = null,
        IReadOnlyList<TelemetryEventMarker>? eventMarkers = null)
    {
        ArgumentNullException.ThrowIfNull(history);
        ArgumentNullException.ThrowIfNull(transfers);
        ArgumentNullException.ThrowIfNull(samples);

        var windowMs = DashboardChartSeries.GetWindowMs(window);
        var bucketCount = DashboardChartSeries.GetBucketCount(window);
        var windowStart = nowUnixMs - windowMs;
        var stepMs = (double)windowMs / bucketCount;

        var cacheDelta = new double[bucketCount];
        var textCounts = new double[bucketCount];
        var imageCounts = new double[bucketCount];
        var fileCounts = new double[bucketCount];

        double baselineCache = 0;
        ulong textBytes = 0;
        ulong richBytes = 0;
        ulong imageBytes = 0;
        ulong fileBytes = 0;
        var sizeTiny = 0;
        var sizeSmall = 0;
        var sizeMedium = 0;
        var sizeLarge = 0;

        foreach (var item in history)
        {
            var bytes = item.TotalBytes;
            switch (item.Kind)
            {
                case NativeCore.ItemKind.RichText:
                    richBytes += bytes;
                    break;
                case NativeCore.ItemKind.Image:
                    imageBytes += bytes;
                    break;
                case NativeCore.ItemKind.FileList:
                    fileBytes += bytes;
                    break;
                default:
                    textBytes += bytes;
                    break;
            }

            if (bytes < 1024)
            {
                sizeTiny++;
            }
            else if (bytes < 64 * 1024)
            {
                sizeSmall++;
            }
            else if (bytes < 1024 * 1024)
            {
                sizeMedium++;
            }
            else
            {
                sizeLarge++;
            }

            if (item.CreatedMs < windowStart)
            {
                baselineCache += bytes;
                continue;
            }

            var idx = Math.Clamp((int)((item.CreatedMs - windowStart) / stepMs), 0, bucketCount - 1);
            cacheDelta[idx] += bytes;
            switch (item.Kind)
            {
                case NativeCore.ItemKind.Image:
                    imageCounts[idx] += 1.0;
                    break;
                case NativeCore.ItemKind.FileList:
                    fileCounts[idx] += 1.0;
                    break;
                default:
                    textCounts[idx] += 1.0;
                    break;
            }
        }

        var cacheCumulative = new double[bucketCount];
        var running = baselineCache;
        for (var i = 0; i < bucketCount; i++)
        {
            running += cacheDelta[i];
            cacheCumulative[i] = running;
        }

        var outgoingBytes = new double[bucketCount];
        var incomingBytes = new double[bucketCount];
        var doneBytes = new double[bucketCount];
        var terminalCount = 0;
        var succeededCount = 0;
        foreach (var task in transfers)
        {
            var ts = task.UpdatedTsMs > 0 ? task.UpdatedTsMs : task.CreatedTsMs;
            var idx = ts < windowStart
                ? 0
                : Math.Clamp((int)((ts - windowStart) / stepMs), 0, bucketCount - 1);
            var total = (double)Math.Max(task.BytesDone, task.BytesTotal);
            if (task.Direction == NativeCore.TransferDirection.Outgoing)
            {
                outgoingBytes[idx] += total;
            }
            else
            {
                incomingBytes[idx] += total;
            }

            doneBytes[idx] += task.BytesDone;
            if (task.State == NativeCore.TransferTaskState.Completed)
            {
                terminalCount++;
                succeededCount++;
            }
            else if (task.State == NativeCore.TransferTaskState.Failed)
            {
                terminalCount++;
            }
        }

        var transferSuccessPct = terminalCount > 0 ? (succeededCount * 100.0) / terminalCount : 100.0;
        var latestSample = samples.Count > 0 ? samples[^1] : default;
        var currentCacheBytes = latestSample.CoreAvailable && latestSample.CoreBlobCacheBytes > 0
            ? (double)latestSample.CoreBlobCacheBytes
            : (cacheCumulative.Length > 0 ? cacheCumulative[^1] : 0.0);
        var quotaPct = cacheMaxBytes > 0 ? Math.Clamp((currentCacheBytes / cacheMaxBytes) * 100.0, 0.0, 999.0) : 0.0;
        var quotaLabel = cacheMaxBytes > 0
            ? string.Create(
                CultureInfo.InvariantCulture,
                $"{DisplayFormatters.FormatBytes((ulong)Math.Round(currentCacheBytes))} / {DisplayFormatters.FormatBytes(cacheMaxBytes)} ({quotaPct:0.#}%)")
            : DisplayFormatters.FormatBytes((ulong)Math.Round(currentCacheBytes));

        var dedupDenom = latestSample.CoreBlobIngests + latestSample.CoreDedupHits;
        var dedupHitRate = dedupDenom > 0 ? (latestSample.CoreDedupHits * 100.0) / dedupDenom : 0.0;

        var cacheRefs = new List<ChartReferenceLine>();
        if (cacheMaxBytes > 0)
        {
            var refSeverity = quotaPct >= 90 ? ChartReferenceSeverity.Danger
                : quotaPct >= 70 ? ChartReferenceSeverity.Warning
                : ChartReferenceSeverity.Neutral;
            if (cacheMaxBytes <= Math.Max(currentCacheBytes * 4.0, 4.0 * 1024 * 1024))
            {
                cacheRefs.Add(new ChartReferenceLine(
                    cacheMaxBytes,
                    $"Quota {DisplayFormatters.FormatBytes(cacheMaxBytes)}",
                    ChartAxisSide.Left,
                    refSeverity));
            }
        }

        var cacheChart = new MultiSeriesChartModel(
            Tracks: new[]
            {
                BuildTrack("cache-total", "Total", "ChartCacheAccentBrush", ChartSeriesRenderMode.SmoothArea, ChartAxisSide.Left, ChartValueKind.Bytes, Box(cacheCumulative)),
                BuildTrack("cache-delta", "Delta", "ChartSecondaryStrokeBrush", ChartSeriesRenderMode.DashedLine, ChartAxisSide.Left, ChartValueKind.Bytes, Box(cacheDelta)),
            },
            ReferenceLines: cacheRefs,
            WindowMs: windowMs,
            SyncGroup: "history",
            LeftUnit: ChartValueKind.Bytes,
            LeftMinCeiling: 4096.0);

        var activityChart = new MultiSeriesChartModel(
            Tracks: new[]
            {
                BuildTrack("act-text", "Text", "ChartActivityAccentBrush", ChartSeriesRenderMode.StackedBar, ChartAxisSide.Left, ChartValueKind.CountPerSlot, Box(textCounts)),
                BuildTrack("act-image", "Image", "ChartCacheAccentBrush", ChartSeriesRenderMode.StackedBar, ChartAxisSide.Left, ChartValueKind.CountPerSlot, Box(imageCounts)),
                BuildTrack("act-files", "Files", "ChartTransferAccentBrush", ChartSeriesRenderMode.StackedBar, ChartAxisSide.Left, ChartValueKind.CountPerSlot, Box(fileCounts)),
            },
            ReferenceLines: Array.Empty<ChartReferenceLine>(),
            WindowMs: windowMs,
            SyncGroup: "history",
            LeftUnit: ChartValueKind.CountPerSlot,
            LeftMinCeiling: 5.0);

        var transferChart = new MultiSeriesChartModel(
            Tracks: new[]
            {
                BuildTrack("tx-out", "Out", "ChartTransferAccentBrush", ChartSeriesRenderMode.SmoothArea, ChartAxisSide.Left, ChartValueKind.Bytes, Box(outgoingBytes)),
                BuildTrack("tx-in", "In", "ChartCacheAccentBrush", ChartSeriesRenderMode.SmoothLine, ChartAxisSide.Left, ChartValueKind.Bytes, Box(incomingBytes)),
                BuildTrack("tx-done", "Done", "ChartActivityAccentBrush", ChartSeriesRenderMode.DashedLine, ChartAxisSide.Left, ChartValueKind.Bytes, Box(doneBytes)),
            },
            ReferenceLines: Array.Empty<ChartReferenceLine>(),
            WindowMs: windowMs,
            SyncGroup: "history",
            LeftUnit: ChartValueKind.Bytes,
            LeftMinCeiling: 4096.0);

        var runtimeSource = tieredWindowSamples is { Count: > 0 }
            ? tieredWindowSamples
            : samples.Select(s => (TelemetrySamplePoint?)s).ToArray();
        var (memoryChart, cpuObjChart, latencyChart) = BuildLiveRuntimeCharts(runtimeSource, eventMarkers);

        var totalBytes = (double)(textBytes + richBytes + imageBytes + fileBytes);
        var contentBreakdown = BuildBreakdown(
            DisplayFormatters.FormatBytes(textBytes + richBytes + imageBytes + fileBytes),
            totalBytes,
            new[]
            {
                ("text", "Text", (double)textBytes, DisplayFormatters.FormatBytes(textBytes), "ChartActivityAccentBrush"),
                ("rich", "Rich", (double)richBytes, DisplayFormatters.FormatBytes(richBytes), "ChartResourceAccentBrush"),
                ("image", "Image", (double)imageBytes, DisplayFormatters.FormatBytes(imageBytes), "ChartCacheAccentBrush"),
                ("files", "Files", (double)fileBytes, DisplayFormatters.FormatBytes(fileBytes), "ChartTransferAccentBrush"),
            });

        var totalItems = sizeTiny + sizeSmall + sizeMedium + sizeLarge;
        var sizeBreakdown = BuildBreakdown(
            $"{totalItems} items",
            totalItems,
            new[]
            {
                ("tiny", "<1 KB", (double)sizeTiny, $"{sizeTiny}", "ChartActivityAccentBrush"),
                ("small", "1–64 KB", (double)sizeSmall, $"{sizeSmall}", "ChartCacheAccentBrush"),
                ("medium", "64 KB–1 MB", (double)sizeMedium, $"{sizeMedium}", "ChartResourceAccentBrush"),
                ("large", ">1 MB", (double)sizeLarge, $"{sizeLarge}", "ChartDangerAccentBrush"),
            });

        return new DashboardTelemetryBoard(
            TimeWindow: window,
            CacheQuotaChart: cacheChart,
            ActivityMixChart: activityChart,
            TransferFlowChart: transferChart,
            MemoryLedgerChart: memoryChart,
            CpuAndObjectsChart: cpuObjChart,
            PipelineLatencyChart: latencyChart,
            ContentTypeBytesBreakdown: contentBreakdown,
            ItemSizeHistogramBreakdown: sizeBreakdown,
            CacheQuotaPercent: quotaPct,
            CacheQuotaLabel: quotaLabel,
            TransferSuccessPercent: transferSuccessPct,
            DedupHitRatePercent: dedupHitRate);
    }

    private static (MultiSeriesChartModel Memory, MultiSeriesChartModel CpuObj, MultiSeriesChartModel Latency)
        BuildLiveRuntimeCharts(
            IReadOnlyList<TelemetrySamplePoint?> samples,
            IReadOnlyList<TelemetryEventMarker>? eventMarkers)
    {
        var nonNullCount = 0;
        TelemetrySamplePoint? firstNonNull = null;
        TelemetrySamplePoint? lastNonNull = null;
        foreach (var item in samples)
        {
            if (item is { } s)
            {
                firstNonNull ??= s;
                lastNonNull = s;
                nonNullCount++;
            }
        }

        var count = Math.Max(2, samples.Count);
        var priv = new double?[count];
        var ws = new double?[count];
        var heap = new double?[count];
        var coreMem = new double?[count];
        var cpu = new double?[count];
        var handles = new double?[count];
        var guiObj = new double?[count];
        var p95Ms = new double?[count];
        var maxMs = new double?[count];
        var opsDelta = new double?[count];

        var spanMs = 60_000L;
        if (nonNullCount == 0)
        {
            for (var i = 0; i < 2; i++)
            {
                priv[i] = 0;
                ws[i] = 0;
                heap[i] = 0;
                coreMem[i] = 0;
                cpu[i] = 0;
                handles[i] = 0;
                guiObj[i] = 0;
                p95Ms[i] = 0;
                maxMs[i] = 0;
                opsDelta[i] = 0;
            }
        }
        else if (nonNullCount == 1 && firstNonNull is { } single)
        {
            spanMs = 4_000L;
            for (var i = 0; i < 2; i++)
            {
                priv[i] = Math.Max(0, single.ProcessPrivateBytes);
                ws[i] = Math.Max(0, single.ProcessWorkingSetBytes);
                heap[i] = Math.Max(0, single.ManagedHeapBytes);
                coreMem[i] = single.CoreAvailable ? Math.Max(0, single.CoreSubsystemsBytes) : null;
                cpu[i] = Math.Clamp(single.CpuUsagePercent, 0, 100);
                handles[i] = Math.Max(0, single.HandleCount);
                guiObj[i] = Math.Max(0, single.GdiObjectCount + single.UserObjectCount);
                p95Ms[i] = Math.Max(0, single.BoundedP95Ms);
                maxMs[i] = Math.Max(0, single.BoundedMaxMs);
                opsDelta[i] = 0;
            }
        }
        else
        {
            spanMs = Math.Max(4_000L, lastNonNull!.Value.TimestampMs - firstNonNull!.Value.TimestampMs);
            long? prevTotalCalls = null;
            for (var i = 0; i < samples.Count; i++)
            {
                if (samples[i] is not { } s)
                {
                    continue;
                }

                priv[i] = Math.Max(0, s.ProcessPrivateBytes);
                ws[i] = Math.Max(0, s.ProcessWorkingSetBytes);
                heap[i] = Math.Max(0, s.ManagedHeapBytes);
                coreMem[i] = s.CoreAvailable ? Math.Max(0, s.CoreSubsystemsBytes) : null;
                cpu[i] = Math.Clamp(s.CpuUsagePercent, 0, 100);
                handles[i] = Math.Max(0, s.HandleCount);
                guiObj[i] = Math.Max(0, s.GdiObjectCount + s.UserObjectCount);
                p95Ms[i] = Math.Max(0, s.BoundedP95Ms);
                maxMs[i] = Math.Max(0, s.BoundedMaxMs);
                opsDelta[i] = prevTotalCalls is null
                    ? 0
                    : Math.Max(0, s.BoundedTotalCalls - prevTotalCalls.Value);
                prevTotalCalls = s.BoundedTotalCalls;
            }
        }

        var projectedMarkers = ProjectMarkers(eventMarkers, firstNonNull?.TimestampMs ?? 0, spanMs);

        var memoryChart = new MultiSeriesChartModel(
            Tracks: new[]
            {
                BuildTrack("mem-priv", "Private", "ChartResourceAccentBrush", ChartSeriesRenderMode.SmoothArea, ChartAxisSide.Left, ChartValueKind.Bytes, priv),
                BuildTrack("mem-ws", "WS", "ChartCacheAccentBrush", ChartSeriesRenderMode.SmoothLine, ChartAxisSide.Left, ChartValueKind.Bytes, ws),
                BuildTrack("mem-heap", "GC Heap", "ChartActivityAccentBrush", ChartSeriesRenderMode.DashedLine, ChartAxisSide.Left, ChartValueKind.Bytes, heap),
                BuildTrack("mem-core", "Core (R)", "ChartTransferAccentBrush", ChartSeriesRenderMode.SmoothLine, ChartAxisSide.Right, ChartValueKind.Bytes, coreMem),
            },
            ReferenceLines: Array.Empty<ChartReferenceLine>(),
            WindowMs: spanMs,
            SyncGroup: "live",
            LeftUnit: ChartValueKind.Bytes,
            RightUnit: ChartValueKind.Bytes,
            LeftMinCeiling: 64.0 * 1024 * 1024,
            RightMinCeiling: 4096.0,
            EventMarkers: projectedMarkers);

        var cpuObjChart = new MultiSeriesChartModel(
            Tracks: new[]
            {
                BuildTrack("cpu-pct", "CPU %", "ChartCpuAccentBrush", ChartSeriesRenderMode.SmoothArea, ChartAxisSide.Left, ChartValueKind.Percent, cpu),
                BuildTrack("os-handles", "Handles (R)", "ChartCacheAccentBrush", ChartSeriesRenderMode.SmoothLine, ChartAxisSide.Right, ChartValueKind.Objects, handles),
                BuildTrack("os-gui", "GDI+USER (R)", "ChartResourceAccentBrush", ChartSeriesRenderMode.DashedLine, ChartAxisSide.Right, ChartValueKind.Objects, guiObj),
            },
            ReferenceLines: new[]
            {
                new ChartReferenceLine(25.0, "25% CPU", ChartAxisSide.Left, ChartReferenceSeverity.Warning),
            },
            WindowMs: spanMs,
            SyncGroup: "live",
            LeftUnit: ChartValueKind.Percent,
            RightUnit: ChartValueKind.Objects,
            LeftMinCeiling: 25.0,
            RightMinCeiling: 500.0,
            EventMarkers: projectedMarkers);

        var latencyChart = new MultiSeriesChartModel(
            Tracks: new[]
            {
                BuildTrack("lat-p95", "P95 ms", "ChartLatencyAccentBrush", ChartSeriesRenderMode.SmoothArea, ChartAxisSide.Left, ChartValueKind.Milliseconds, p95Ms),
                BuildTrack("lat-max", "Max ms", "ChartDangerAccentBrush", ChartSeriesRenderMode.DashedLine, ChartAxisSide.Left, ChartValueKind.Milliseconds, maxMs),
                BuildTrack("lat-ops", "Ops (R)", "ChartActivityAccentBrush", ChartSeriesRenderMode.GroupedBar, ChartAxisSide.Right, ChartValueKind.Objects, opsDelta),
            },
            ReferenceLines: new[]
            {
                new ChartReferenceLine(100.0, "100 ms slow", ChartAxisSide.Left, ChartReferenceSeverity.Warning),
            },
            WindowMs: spanMs,
            SyncGroup: "live",
            LeftUnit: ChartValueKind.Milliseconds,
            RightUnit: ChartValueKind.Objects,
            LeftMinCeiling: 120.0,
            RightMinCeiling: 5.0,
            EventMarkers: projectedMarkers);

        return (memoryChart, cpuObjChart, latencyChart);
    }

    private static IReadOnlyList<ChartEventMarker> ProjectMarkers(
        IReadOnlyList<TelemetryEventMarker>? events,
        long startMs,
        long spanMs)
    {
        if (events is null || events.Count == 0 || startMs <= 0 || spanMs <= 0)
        {
            return Array.Empty<ChartEventMarker>();
        }

        var list = new List<ChartEventMarker>(Math.Min(6, events.Count));
        foreach (var e in events.TakeLast(6))
        {
            var normX = Math.Clamp((double)(e.TimestampMs - startMs) / spanMs, 0.0, 1.0);
            list.Add(new ChartEventMarker(normX, e.Label, e.Severity));
        }

        return list;
    }

    private static ChartSeriesTrack BuildTrack(
        string id,
        string label,
        string colorKey,
        ChartSeriesRenderMode renderMode,
        ChartAxisSide axis,
        ChartValueKind kind,
        IReadOnlyList<double?> values) =>
        new(id, label, colorKey, renderMode, axis, kind, values, ChartCurveMath.ComputeStats(values));

    private static double?[] Box(double[] values)
    {
        var boxed = new double?[values.Length];
        for (var i = 0; i < values.Length; i++)
        {
            boxed[i] = values[i];
        }

        return boxed;
    }

    private static DistributionBreakdown BuildBreakdown(
        string totalLabel,
        double total,
        (string Id, string Label, double Value, string Formatted, string ColorKey)[] items)
    {
        var slices = new List<BreakdownSlice>(items.Length);
        foreach (var item in items)
        {
            var share = total > 0 ? Math.Round((item.Value / total) * 100.0, 1) : 0.0;
            slices.Add(new BreakdownSlice(item.Id, item.Label, item.Value, item.Formatted, share, item.ColorKey));
        }

        return new DistributionBreakdown(totalLabel, slices);
    }
}
