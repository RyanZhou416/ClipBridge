using ClipBridgeShell_CS.Core.ViewLogic;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class ViewLogicTests
{
    [TestMethod]
    public void DisplayFormatters_FormatsSasBytesPeersAndImageExtensions()
    {
        Assert.AreEqual("123 456", DisplayFormatters.FormatSas(" 123456 "));
        Assert.AreEqual("ABC", DisplayFormatters.FormatSas("ABC"));
        Assert.AreEqual("0 B", DisplayFormatters.FormatBytes(0));
        Assert.AreEqual("1.5 KB", DisplayFormatters.FormatBytes(1536));
        Assert.AreEqual("2 MB", DisplayFormatters.FormatBytes(2 * 1024 * 1024));

        var summary = DisplayFormatters.SummarizePeers(new[]
        {
            (IsTrusted: true, ShareTo: true, AcceptFrom: true, IsOnline: true),
            (IsTrusted: true, ShareTo: true, AcceptFrom: false, IsOnline: false),
            (IsTrusted: false, ShareTo: true, AcceptFrom: true, IsOnline: true),
        });
        Assert.AreEqual(2, summary.TrustedCount);
        Assert.AreEqual(2, summary.OutboundAllowedCount);
        Assert.AreEqual(1, summary.InboundAllowedCount);
        Assert.AreEqual(2, summary.OnlineCount);

        Assert.AreEqual(".jpg", DisplayFormatters.ResolveImageExtension("image/jpeg; charset=binary"));
        Assert.AreEqual(".webp", DisplayFormatters.ResolveImageExtension("image/webp"));
        Assert.AreEqual(".png", DisplayFormatters.ResolveImageExtension(null));
    }

    [TestMethod]
    public void DashboardChartSeries_BucketsCumulativeCacheActivityAndTransfers()
    {
        var now = 1_700_000_000_000L;
        var windowMs = 16_000L;
        var history = new[]
        {
            MakeHistory("old", now - 30_000, 1024),
            MakeHistory("h1", now - 12_000, 2048),
            MakeHistory("h2", now - 11_500, 512),
            MakeHistory("h3", now - 500, 4096),
        };
        var transfers = new[]
        {
            new NativeCore.TransferTask(
                "t1",
                "peer-1",
                NativeCore.TransferDirection.Outgoing,
                NativeCore.TransferTaskState.Completed,
                null,
                1,
                1,
                0,
                8192,
                8192,
                0,
                null,
                null,
                now - 2_000,
                now - 1_000,
                null,
                null),
        };

        var snapshot = DashboardChartSeries.Build(history, transfers, now, bucketCount: 8, windowMs: windowMs);

        Assert.AreEqual(8, snapshot.CacheBytesSeries.RawBuckets.Count);
        Assert.AreEqual(8, snapshot.CacheBytesSeries.PolylinePoints.Count);
        Assert.AreEqual(1024.0, snapshot.CacheBytesSeries.RawBuckets[0], 0.001);
        Assert.AreEqual(1024.0 + 2048.0 + 512.0 + 4096.0, snapshot.CacheBytesSeries.RawBuckets[7], 0.001);
        Assert.AreEqual(2.0, snapshot.ActivitySeries.PeakValue, 0.001);
        Assert.AreEqual(8192.0, snapshot.TransferSeries.PeakValue, 0.001);
        Assert.IsTrue(snapshot.CacheBytesSeries.CeilingValue >= snapshot.CacheBytesSeries.PeakValue);
        Assert.IsTrue(snapshot.ActivitySeries.CeilingValue >= snapshot.ActivitySeries.PeakValue);
        Assert.IsTrue(snapshot.TransferSeries.CeilingValue >= snapshot.TransferSeries.PeakValue);
        Assert.IsFalse(string.IsNullOrWhiteSpace(snapshot.CacheBytesSeries.CeilingLabel));
        Assert.AreEqual(0.0, snapshot.CacheBytesSeries.PolylinePoints[0].X, 0.001);
        Assert.AreEqual(1.0, snapshot.CacheBytesSeries.PolylinePoints[7].X, 0.001);
        foreach (var pt in snapshot.ActivitySeries.PolylinePoints)
        {
            Assert.IsTrue(pt.Y >= 0.10 && pt.Y <= 0.92, $"Normalized Y out of bounds: {pt.Y}");
        }
    }

    [TestMethod]
    public void ChartCurveMath_MonotoneHermiteNeverOvershootsAndSplitsGaps()
    {
        var pts = new[]
        {
            new NormalizedPoint(0.0, 0.9),
            new NormalizedPoint(0.25, 0.9),
            new NormalizedPoint(0.5, 0.15),
            new NormalizedPoint(0.75, 0.9),
            new NormalizedPoint(1.0, 0.9),
        };

        var segments = ChartCurveMath.BuildCubicSegments(pts);
        Assert.AreEqual(4, segments.Count);
        foreach (var seg in segments)
        {
            var minY = Math.Min(seg.Start.Y, seg.End.Y);
            var maxY = Math.Max(seg.Start.Y, seg.End.Y);
            Assert.IsTrue(seg.Control1.Y >= minY - 1e-9 && seg.Control1.Y <= maxY + 1e-9, "C1 overshot");
            Assert.IsTrue(seg.Control2.Y >= minY - 1e-9 && seg.Control2.Y <= maxY + 1e-9, "C2 overshot");
        }

        for (var i = 0; i <= 100; i++)
        {
            var x = i / 100.0;
            var y = ChartCurveMath.EvaluateMonotoneAt(pts, x);
            Assert.IsTrue(y >= 0.15 - 1e-9 && y <= 0.9 + 1e-9, $"EvaluateMonotoneAt({x})={y} overshot bounds");
        }

        Assert.AreEqual(0.15, ChartCurveMath.EvaluateMonotoneAt(pts, 0.5), 1e-6);

        var runs = ChartCurveMath.SplitRuns(new double?[] { 1.0, 2.0, null, null, 5.0 });
        Assert.AreEqual(2, runs.Count);
        Assert.AreEqual(2, runs[0].Count);
        Assert.AreEqual(1, runs[1].Count);

        var byteCeil = ChartCurveMath.ComputeByteCeiling(1500);
        Assert.AreEqual(2048.0, byteCeil.Value, 1e-6);
        Assert.AreEqual("2 KB", byteCeil.Label);

        var cntCeil = ChartCurveMath.ComputeCountCeiling(12);
        Assert.AreEqual(20.0, cntCeil.Value, 1e-6);
        Assert.AreEqual("20 / slot", cntCeil.Label);

        Assert.AreEqual("Now", ChartCurveMath.FormatLookbackAgo(0));
        Assert.AreEqual("-45s", ChartCurveMath.FormatLookbackAgo(45));
        Assert.AreEqual("-3.5m", ChartCurveMath.FormatLookbackAgo(210));
        Assert.AreEqual("-60m", ChartCurveMath.FormatLookbackAgo(3600));
        Assert.AreEqual("-1.5h", ChartCurveMath.FormatLookbackAgo(5400));
        Assert.AreEqual("-24h", ChartCurveMath.FormatLookbackAgo(86400));
        Assert.AreEqual("-1.5d", ChartCurveMath.FormatLookbackAgo(129600));
        Assert.AreEqual("-7d", ChartCurveMath.FormatLookbackAgo(7 * 86400));
    }

    [TestMethod]
    public void DashboardChartSeries_ProducesDualSeriesTimeWindowsAndLiveResourceSeries()
    {
        Assert.AreEqual(60L * 60L * 1000L, DashboardChartSeries.GetWindowMs(DashboardTimeWindow.OneHour));
        Assert.AreEqual(24L * 60L * 60L * 1000L, DashboardChartSeries.GetWindowMs(DashboardTimeWindow.TwentyFourHours));
        Assert.AreEqual(7L * 24L * 60L * 60L * 1000L, DashboardChartSeries.GetWindowMs(DashboardTimeWindow.SevenDays));

        var now = 1_700_000_000_000L;
        var history = new[]
        {
            MakeHistory("txt", now - 20_000, 1024, NativeCore.ItemKind.Text),
            MakeHistory("img", now - 10_000, 8192, NativeCore.ItemKind.Image),
        };
        var resources = new[]
        {
            new ResourceSamplePoint(now - 9_000, 200L * 1024 * 1024, 128L * 1024, 1500),
            new ResourceSamplePoint(now - 6_000, 210L * 1024 * 1024, 256L * 1024, 1520),
            new ResourceSamplePoint(now, 220L * 1024 * 1024, 512L * 1024, 1530),
        };

        var snapshot = DashboardChartSeries.Build(
            history,
            Array.Empty<NativeCore.TransferTask>(),
            now,
            bucketCount: DashboardChartSeries.GetBucketCount(DashboardTimeWindow.TwentyFourHours),
            windowMs: DashboardChartSeries.GetWindowMs(DashboardTimeWindow.TwentyFourHours),
            resourceSamples: resources);

        Assert.AreEqual(24, snapshot.CacheBytesSeries.SecondaryRawBuckets!.Count);
        Assert.AreEqual(24, snapshot.ActivitySeries.SecondaryRawBuckets!.Count);
        Assert.AreEqual(1.0, snapshot.ActivitySeries.SecondaryRawBuckets.Sum(), 0.001);
        Assert.AreEqual(3, snapshot.ResourceSeries.RawBuckets.Count);
        Assert.AreEqual(3, snapshot.ResourceSeries.SecondaryRawBuckets!.Count);
        Assert.AreEqual(9_000L, snapshot.ResourceSeries.WindowMs);
        Assert.AreEqual("Process", snapshot.ResourceSeries.PrimarySeriesLabel);
        Assert.AreEqual("Core", snapshot.ResourceSeries.SecondarySeriesLabel);
        Assert.IsTrue(snapshot.ResourceSeries.CeilingValue >= 220.0 * 1024 * 1024);
    }

    [TestMethod]
    public void TelemetryBoardBuilder_ComputesSixChartsDualAxesBreakdownsStatsGapsAndExports()
    {
        var now = 1_700_000_000_000L;
        var history = new[]
        {
            MakeHistory("t1", now - 20_000, 512, NativeCore.ItemKind.Text),
            MakeHistory("r1", now - 15_000, 2048, NativeCore.ItemKind.RichText),
            MakeHistory("i1", now - 10_000, 128 * 1024, NativeCore.ItemKind.Image),
            MakeHistory("f1", now - 5_000, 2 * 1024 * 1024, NativeCore.ItemKind.FileList),
        };
        var transfers = new[]
        {
            new NativeCore.TransferTask("tx1", "p1", NativeCore.TransferDirection.Outgoing, NativeCore.TransferTaskState.Completed, null, 1, 1, 0, 4096, 4096, 0, null, null, now - 8_000, now - 7_000, null, null),
            new NativeCore.TransferTask("tx2", "p2", NativeCore.TransferDirection.Incoming, NativeCore.TransferTaskState.Failed, null, 1, 0, 1, 8192, 1024, 0, null, null, now - 6_000, now - 5_000, null, null),
        };
        var samples = new[]
        {
            new TelemetrySamplePoint(now - 6_000, 200L * 1024 * 1024, 240L * 1024 * 1024, 32L * 1024 * 1024, 2.5, 1800, 210, 120, 10, 2, 1, true, 512 * 1024, 520 * 1024, 9, 60_000, 8, 2, 16_384, 12, 10, 1, 4096, 5, 0, 0, 0, 12.5, 24, 4, 1, 1, 2),
            new TelemetrySamplePoint(now - 3_000, 210L * 1024 * 1024, 250L * 1024 * 1024, 36L * 1024 * 1024, 5.0, 1820, 215, 122, 11, 2, 1, true, 512 * 1024, 530 * 1024, 9, 63_000, 9, 3, 24_576, 15, 11, 1, 4096, 8, 1, 0, 0, 18.0, 40, 6, 2, 1, 3),
            new TelemetrySamplePoint(now, 205L * 1024 * 1024, 245L * 1024 * 1024, 34L * 1024 * 1024, 3.2, 1810, 212, 121, 12, 2, 1, true, 512 * 1024, 525 * 1024, 9, 66_000, 10, 5, 32_768, 18, 12, 1, 4096, 11, 1, 0, 0, 15.0, 40, 8, 3, 2, 4),
        };

        var board = TelemetryBoardBuilder.Build(history, transfers, samples, DashboardTimeWindow.FifteenMinutes, now, cacheMaxBytes: 1024 * 1024);
        Assert.AreEqual(DashboardTimeWindow.FifteenMinutes, board.TimeWindow);
        Assert.AreEqual(2, board.CacheQuotaChart.Tracks.Count);
        Assert.AreEqual(1, board.CacheQuotaChart.ReferenceLines.Count);
        Assert.AreEqual(50.0, board.CacheQuotaPercent, 0.5);
        Assert.AreEqual(3, board.ActivityMixChart.Tracks.Count);
        Assert.AreEqual(ChartSeriesRenderMode.StackedBar, board.ActivityMixChart.Tracks[0].RenderMode);
        Assert.AreEqual(3, board.TransferFlowChart.Tracks.Count);
        Assert.AreEqual(50.0, board.TransferSuccessPercent, 0.01);
        Assert.AreEqual(4, board.MemoryLedgerChart.Tracks.Count);
        Assert.AreEqual(ChartAxisSide.Right, board.MemoryLedgerChart.Tracks[3].Axis);
        Assert.AreEqual(3, board.CpuAndObjectsChart.Tracks.Count);
        Assert.AreEqual(ChartValueKind.Percent, board.CpuAndObjectsChart.LeftUnit);
        Assert.AreEqual(ChartValueKind.Objects, board.CpuAndObjectsChart.RightUnit);
        Assert.AreEqual(3, board.PipelineLatencyChart.Tracks.Count);
        Assert.AreEqual(33.33, board.DedupHitRatePercent, 0.1);
        Assert.AreEqual(4, board.ContentTypeBytesBreakdown.Slices.Count);
        Assert.AreEqual(4, board.ItemSizeHistogramBreakdown.Slices.Count);

        // Gap-aware evaluation returns null strictly inside missing gaps and finite values on runs.
        var gapped = new double?[] { 10.0, 20.0, null, null, 30.0, 40.0 };
        Assert.IsNotNull(ChartCurveMath.EvaluateGapAwareAt(gapped, 50.0, 0.1));
        Assert.IsNull(ChartCurveMath.EvaluateGapAwareAt(gapped, 50.0, 0.5));
        Assert.IsNotNull(ChartCurveMath.EvaluateGapAwareAt(gapped, 50.0, 0.9));
        var stats = ChartCurveMath.ComputeStats(gapped);
        Assert.AreEqual(4, stats.ValidSampleCount);
        Assert.AreEqual(10.0, stats.Min, 0.001);
        Assert.AreEqual(40.0, stats.Max, 0.001);
        Assert.IsTrue(stats.DeltaPercent > 100.0);

        // Zero-PII JSON & CSV export.
        var json = TelemetryExportFormatter.ToJson(samples, board);
        var csv = TelemetryExportFormatter.ToCsv(samples);
        Assert.IsTrue(json.Contains("\"zeroPii\": true", StringComparison.Ordinal));
        Assert.IsTrue(json.Contains("\"dedupHitRatePercent\"", StringComparison.Ordinal));
        Assert.IsTrue(csv.Contains("core_dedup_hits", StringComparison.Ordinal));
    }

    [TestMethod]
    public void WindowPlacementPolicy_RestoresMultiMonitorAndRecentersWhenUnplugged()
    {
        var primary = new RectInt(0, 0, 1920, 1040);
        var secondary = new RectInt(1920, 0, 2560, 1400);

        // Restores cleanly on secondary monitor when still attached.
        var onSecond = WindowPlacementPolicy.ResolveSafeBounds(
            new SavedWindowPlacement(2100, 120, 1280, 760, IsMaximized: false),
            new[] { primary, secondary });
        Assert.IsFalse(onSecond.WasRecentered);
        Assert.AreEqual(2100, onSecond.Bounds.X);
        Assert.AreEqual(120, onSecond.Bounds.Y);

        // When secondary monitor is unplugged, window is safely recentered onto primary.
        var unplugged = WindowPlacementPolicy.ResolveSafeBounds(
            new SavedWindowPlacement(2100, 120, 1280, 760, IsMaximized: false),
            new[] { primary });
        Assert.IsTrue(unplugged.WasRecentered);
        Assert.IsTrue(unplugged.Bounds.X >= primary.X && unplugged.Bounds.Right <= primary.Right);
        Assert.IsTrue(unplugged.Bounds.Y >= primary.Y && unplugged.Bounds.Bottom <= primary.Bottom);

        // Oversized saved window is clamped into work area.
        var clamped = WindowPlacementPolicy.ResolveSafeBounds(
            new SavedWindowPlacement(100, 100, 3000, 2000, IsMaximized: true),
            new[] { primary });
        Assert.AreEqual(1920, clamped.Bounds.Width);
        Assert.AreEqual(1040, clamped.Bounds.Height);
        Assert.IsTrue(clamped.IsMaximized);
    }

    [TestMethod]
    public void HotkeyPolicy_BlocksReservedShortcutsNormalizesAndFormatsVirtualKeys()
    {
        var reserved = HotkeyPolicy.Validate("ctrl + v");
        Assert.IsFalse(reserved.IsValid);
        Assert.AreEqual("reserved", reserved.ReasonCode);

        var winV = HotkeyPolicy.Validate("Win+V");
        Assert.IsFalse(winV.IsValid);
        Assert.AreEqual("reserved", winV.ReasonCode);

        var bare = HotkeyPolicy.Validate("V");
        Assert.IsFalse(bare.IsValid);
        Assert.AreEqual("no_modifier", bare.ReasonCode);

        var ok = HotkeyPolicy.Validate("ctrl + shift + v");
        Assert.IsTrue(ok.IsValid);
        Assert.AreEqual("Ctrl+Shift+V", ok.NormalizedHotkey);

        Assert.AreEqual("Alt+V", HotkeyPolicy.TryFormatVirtualKey(false, true, false, false, 0x56));
        Assert.AreEqual("Ctrl+Alt+F9", HotkeyPolicy.TryFormatVirtualKey(true, true, false, false, 0x78));
        Assert.IsNull(HotkeyPolicy.TryFormatVirtualKey(false, false, false, false, 0x56));
    }

    private static NativeCore.HistoryItem MakeHistory(
        string id,
        long createdAtMs,
        ulong totalBytes,
        NativeCore.ItemKind kind = NativeCore.ItemKind.Text) =>
        new(
            id,
            "space-1",
            kind,
            "origin-1",
            createdAtMs,
            totalBytes,
            "preview",
            null,
            false,
            Array.Empty<NativeCore.RepresentationInfo>(),
            createdAtMs);
}
