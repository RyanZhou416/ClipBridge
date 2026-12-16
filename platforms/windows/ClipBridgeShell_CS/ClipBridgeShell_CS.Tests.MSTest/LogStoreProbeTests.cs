using ClipBridgeShell_CS.Core.Services;

using NativeLog = global::ClipBridge.Native.LogStore;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class LogStoreProbeTests
{
    [TestMethod]
    public void DualNamespace_BootstrapPushStartQueryStatsDeleteAndShutdown()
    {
        using var temp = new TempDirectory();
        var logDir = Path.Combine(temp.Root, "app_data", "logs");
        using var bridge = new LogStoreBridge(
            logDir,
            new NativeLog.LogRetention(MaxRows: null, MaxAgeDays: 30u));
        var now = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();

        Assert.IsFalse(bridge.IsStarted, "the log store must not be open before Start");

        var bootstrap = new NativeLog.StoreLogRecord(
            now,
            NativeLog.StoreLogLevel.Info,
            NativeLog.StoreLogSource.Bootstrap,
            "shell.bootstrap",
            null,
            null,
            "bootstrap-ready",
            null);
        Assert.IsTrue(bridge.Push(bootstrap), "a pre-start push must be retained by the ring");

        bridge.Start();
        Assert.IsTrue(bridge.IsStarted, "Start must mark the store started");
        Assert.IsTrue(bridge.IsAvailable, "Start must mark the store available");
        Assert.IsTrue(
            File.Exists(Path.Combine(logDir, "logs.db")),
            "Start must create the independent logs.db");

        var batch = new[]
        {
            new NativeLog.StoreLogRecord(now + 1, NativeLog.StoreLogLevel.Info, NativeLog.StoreLogSource.Core, "cb_core::probe", null, "profile-1", "alpha needle", null),
            new NativeLog.StoreLogRecord(now + 2, NativeLog.StoreLogLevel.Warn, NativeLog.StoreLogSource.Core, "cb_core::probe", null, "profile-1", "beta", null),
            new NativeLog.StoreLogRecord(now + 3, NativeLog.StoreLogLevel.Error, NativeLog.StoreLogSource.Core, "cb_core::store", null, "profile-1", "gamma", null),
            new NativeLog.StoreLogRecord(now + 4, NativeLog.StoreLogLevel.Debug, NativeLog.StoreLogSource.HostILogger, "shell::probe", null, null, "delta", null),
            new NativeLog.StoreLogRecord(now + 5, NativeLog.StoreLogLevel.Trace, NativeLog.StoreLogSource.HostILogger, "shell::probe", null, null, "epsilon", null),
        };
        Assert.AreEqual(5u, bridge.PushBatch(batch), "PushBatch must retain five records");

        TestWait.Until(() => bridge.Stats().TotalRows == 6UL, "six log records flushed");

        var all = bridge.Query(MakeQuery());
        Assert.AreEqual(6, all.Entries.Length, "all six records must be queryable");

        var warnings = bridge.Query(MakeQuery(minLevel: NativeLog.StoreLogLevel.Warn, limit: 10));
        Assert.AreEqual(2, warnings.Entries.Length, "MinLevel filter");
        Assert.AreEqual("beta", warnings.Entries[0].Message, "first warning-ish record");
        Assert.AreEqual("gamma", warnings.Entries[1].Message, "second warning-ish record");

        var hostLogs = bridge.Query(MakeQuery(source: NativeLog.StoreLogSource.HostILogger, limit: 10));
        Assert.AreEqual(2, hostLogs.Entries.Length, "Source filter");
        Assert.AreEqual("delta", hostLogs.Entries[0].Message, "first host log");
        Assert.AreEqual("epsilon", hostLogs.Entries[1].Message, "second host log");

        var keyword = bridge.Query(MakeQuery(keyword: "needle", limit: 10));
        Assert.AreEqual(1, keyword.Entries.Length, "Keyword filter");
        Assert.AreEqual("alpha needle", keyword.Entries[0].Message, "keyword hit");

        var modules = bridge.Query(MakeQuery(modulePrefix: "cb_core", limit: 10));
        Assert.AreEqual(3, modules.Entries.Length, "ModulePrefix filter");

        var firstPage = bridge.Query(MakeQuery(limit: 2));
        Assert.AreEqual(2, firstPage.Entries.Length, "first page size");
        Assert.IsTrue(firstPage.HasMore, "first page must report more");
        Assert.IsTrue(
            firstPage.NextAfterId == firstPage.Entries[1].LogId,
            "first page cursor");

        var secondPage = bridge.Query(MakeQuery(afterId: firstPage.NextAfterId, limit: 2));
        Assert.AreEqual(2, secondPage.Entries.Length, "second page size");
        Assert.IsTrue(secondPage.HasMore, "second page must report more");

        var thirdPage = bridge.Query(MakeQuery(afterId: secondPage.NextAfterId, limit: 2));
        Assert.AreEqual(2, thirdPage.Entries.Length, "third page size");
        Assert.IsFalse(thirdPage.HasMore, "third page must be the last page");

        var stats = bridge.Stats();
        Assert.AreEqual(6UL, stats.TotalRows, "Stats.TotalRows");
        Assert.IsTrue(stats.DbBytes > 0, "Stats.DbBytes");
        Assert.AreEqual(0UL, stats.DroppedTotal, "Stats.DroppedTotal");
        Assert.AreEqual(0UL, stats.FlushFailures, "Stats.FlushFailures");

        var ids = all.Entries.Select(entry => entry.LogId).ToArray();
        var deleted = bridge.DeleteIds(new[] { ids[1], ids[3], ids[3] });
        Assert.AreEqual(2UL, deleted, "DeleteIds must deduplicate ids in the result count");

        var remaining = bridge.Query(MakeQuery()).Entries;
        Assert.AreEqual(4, remaining.Length, "two rows must be deleted");
        Assert.IsFalse(
            remaining.Any(entry => entry.LogId == ids[1] || entry.LogId == ids[3]),
            "deleted ids must not be returned");

        Assert.IsTrue(
            bridge.Push(new NativeLog.StoreLogRecord(
                now + 6,
                NativeLog.StoreLogLevel.Info,
                NativeLog.StoreLogSource.HostILogger,
                "shell::probe",
                null,
                null,
                "after-delete",
                null)),
            "Push after DeleteIds must be retained");
        TestWait.Until(() => bridge.Stats().TotalRows == 5UL, "post-delete record flushed");

        var afterDelete = bridge.Query(MakeQuery()).Entries;
        Assert.AreEqual(5, afterDelete.Length, "row count after the new push");
        Assert.IsFalse(
            afterDelete.Any(entry => entry.LogId == ids[1] || entry.LogId == ids[3]),
            "deleted ids must not resurrect after a later push");
        var newest = afterDelete[^1];
        Assert.AreEqual("after-delete", newest.Message, "newest record message");
        Assert.IsTrue(newest.LogId > ids.Max(), "new log ids must not reuse deleted ids");

        bridge.FlushAndShutdown();
        Assert.IsFalse(bridge.IsStarted, "FlushAndShutdown must mark the store stopped");
        Assert.IsFalse(bridge.IsAvailable, "FlushAndShutdown must mark the store unavailable");
        bridge.FlushAndShutdown();
        Assert.IsFalse(
            bridge.Push(new NativeLog.StoreLogRecord(
                now + 7,
                NativeLog.StoreLogLevel.Info,
                NativeLog.StoreLogSource.HostILogger,
                "shell::probe",
                null,
                null,
                "after-shutdown",
                null)),
            "Push after FlushAndShutdown must be rejected");

        var afterShutdown = bridge.Query(MakeQuery());
        Assert.AreEqual(5, afterShutdown.Entries.Length, "reads must remain available after shutdown");
    }

    private static NativeLog.LogQuery MakeQuery(
        long? afterId = null,
        NativeLog.StoreLogLevel? minLevel = null,
        NativeLog.StoreLogSource? source = null,
        string? modulePrefix = null,
        string? keyword = null,
        uint limit = 100) =>
        new(
            afterId,
            null,
            minLevel,
            source,
            modulePrefix,
            null,
            null,
            null,
            null,
            keyword,
            limit);
}
