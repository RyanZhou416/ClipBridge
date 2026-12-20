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
