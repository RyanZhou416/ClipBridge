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
        Assert.AreEqual(0.0, snapshot.CacheBytesSeries.PolylinePoints[0].X, 0.001);
        Assert.AreEqual(1.0, snapshot.CacheBytesSeries.PolylinePoints[7].X, 0.001);
        foreach (var pt in snapshot.ActivitySeries.PolylinePoints)
        {
            Assert.IsTrue(pt.Y >= 0.10 && pt.Y <= 0.92, $"Normalized Y out of bounds: {pt.Y}");
        }
    }

    private static NativeCore.HistoryItem MakeHistory(string id, long createdAtMs, ulong totalBytes) =>
        new(
            id,
            "space-1",
            NativeCore.ItemKind.Text,
            "origin-1",
            createdAtMs,
            totalBytes,
            "preview",
            null,
            false,
            Array.Empty<NativeCore.RepresentationInfo>(),
            createdAtMs);
}
