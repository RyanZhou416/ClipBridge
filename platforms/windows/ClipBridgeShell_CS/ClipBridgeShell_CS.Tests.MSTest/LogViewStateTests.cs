using System;
using System.Linq;
using ClipBridgeShell_CS.Models;
using Microsoft.VisualStudio.TestTools.UnitTesting;

namespace ClipBridgeShell_CS.Tests.MSTest;

/// <summary>
/// 纯 headless 测试：不触碰 WinUI、DispatcherQueue、真实用户目录。
/// </summary>
[TestClass]
public class LogViewStateTests
{
    private static LogRow Row(
        long id,
        long time,
        string message,
        string component = "Core",
        string category = "Test",
        int level = 2)
    {
        return new LogRow
        {
            Id = id,
            Time_Unix = time,
            Level = level,
            Component = component,
            Category = category,
            Message = message
        };
    }

    private static long[] VisibleIds(LogViewState state, LogFilterCriteria? filter = null)
        => state.BuildVisible(filter).Select(row => row.Id).ToArray();

    [TestMethod]
    public void AddDatabaseRows_LatestDescendingBatch_IsDisplayedAscending()
    {
        var state = new LogViewState();

        var change = state.AddDatabaseRows(new[]
        {
            Row(3, 300, "newest"),
            Row(2, 200, "middle"),
            Row(1, 100, "oldest")
        });

        Assert.AreEqual(3, change.AddedCount);
        Assert.AreEqual(3, change.MaxDatabaseId);
        Assert.AreEqual(1, change.MinDatabaseId);
        CollectionAssert.AreEqual(new long[] { 1, 2, 3 }, VisibleIds(state));
        Assert.AreEqual(1, state.FirstDatabaseId);
        Assert.AreEqual(3, state.LastDatabaseId);
    }

    [TestMethod]
    public void AddDatabaseRows_OlderBatch_KeepsAscendingHeadOrder()
    {
        var state = new LogViewState();
        state.AddDatabaseRows(new[]
        {
            Row(12, 1200, "12"),
            Row(11, 1100, "11"),
            Row(10, 1000, "10")
        });

        // Core 的 before_id 查询已经返回升序（旧 -> 新）。
        state.AddDatabaseRows(
            new[]
            {
                Row(7, 700, "7"),
                Row(8, 800, "8"),
                Row(9, 900, "9")
            },
            LogRetentionDirection.KeepOldestIds);

        CollectionAssert.AreEqual(
            new long[] { 7, 8, 9, 10, 11, 12 },
            VisibleIds(state));
        Assert.AreEqual(7, state.FirstDatabaseId);
    }

    [TestMethod]
    public void Capacity_IsBounded_AndDropsTheCorrectEnd()
    {
        var state = new LogViewState(capacity: 5);

        // 新日志追加时丢弃最旧行，保留最新 5 条。
        state.AddDatabaseRows(Enumerable.Range(1, 10)
            .Reverse()
            .Select(id => Row(id, id * 100, id.ToString()))
            .ToArray());
        CollectionAssert.AreEqual(new long[] { 6, 7, 8, 9, 10 }, VisibleIds(state));
        Assert.AreEqual(5, state.Count);

        // 向上加载更早日志时丢弃最新行，保留窗口前部。
        state.AddDatabaseRows(
            new[] { Row(4, 400, "4"), Row(5, 500, "5") },
            LogRetentionDirection.KeepOldestIds);
        CollectionAssert.AreEqual(new long[] { 4, 5, 6, 7, 8 }, VisibleIds(state));
        Assert.AreEqual(5, state.Count);
    }

    [TestMethod]
    public void Capacity_KeepsNewestDatabaseIds_EvenWhenTimestampsAreOutOfOrder()
    {
        var state = new LogViewState(capacity: 3);
        state.AddDatabaseRows(new[]
        {
            Row(1, 1000, "one"),
            Row(2, 2000, "two"),
            Row(3, 3000, "three")
        });

        // ID 4/5 更旧（时钟回拨）：跟随最新仍按 ID 保留 3..5，显示按时间排序。
        state.AddDatabaseRows(new[]
        {
            Row(4, 0, "four"),
            Row(5, -100, "five")
        }, LogRetentionDirection.KeepNewestIds);

        Assert.AreEqual(3, state.Count);
        CollectionAssert.AreEqual(new long[] { 5, 4, 3 }, VisibleIds(state));
        Assert.AreEqual(3, state.FirstDatabaseId);
        Assert.AreEqual(5, state.LastDatabaseId);
    }

    [TestMethod]
    public void Capacity_KeepsOldestDatabaseIds_WhenLoadingHistory()
    {
        var state = new LogViewState(capacity: 3);
        state.AddDatabaseRows(new[] { Row(10, 1000, "10"), Row(11, 1100, "11"), Row(12, 1200, "12") });

        state.AddDatabaseRows(
            new[] { Row(7, 700, "7"), Row(8, 800, "8"), Row(9, 900, "9") },
            LogRetentionDirection.KeepOldestIds);

        Assert.AreEqual(3, state.Count);
        CollectionAssert.AreEqual(new long[] { 7, 8, 9 }, VisibleIds(state));
        Assert.AreEqual(7, state.FirstDatabaseId);
        Assert.AreEqual(9, state.LastDatabaseId);
    }

    [TestMethod]
    public void ReplaceDatabaseRowsInRange_KeepsCoveredRangeAndCount()
    {
        var state = new LogViewState();
        state.AddDatabaseRows(Enumerable.Range(1, 5)
            .Select(id => Row(id, id * 100, $"old {id}"))
            .ToArray());

        var added = state.ReplaceDatabaseRowsInRange(2, 4, new[]
        {
            Row(2, 200, "zh 2"),
            Row(3, 300, "zh 3"),
            Row(4, 400, "zh 4")
        });

        Assert.AreEqual(3, added);
        Assert.AreEqual(5, state.Count);
        Assert.AreEqual(1, state.FirstDatabaseId);
        Assert.AreEqual(5, state.LastDatabaseId);
        CollectionAssert.AreEqual(new long[] { 1, 2, 3, 4, 5 }, VisibleIds(state));
        Assert.AreEqual("zh 3", state.Items.Single(row => row.Id == 3).Message);
        Assert.AreEqual("old 1", state.Items.Single(row => row.Id == 1).Message);
    }

    [TestMethod]
    public void ReplaceDatabaseRowsInRange_HandlesIdGapsWithoutAddingOutsideRange()
    {
        var state = new LogViewState();
        state.AddDatabaseRows(new[] { Row(1, 100, "1"), Row(5, 500, "5"), Row(9, 900, "9") });

        state.ReplaceDatabaseRowsInRange(
            1,
            5,
            new[] { Row(1, 100, "zh 1"), Row(2, 200, "new 2"), Row(5, 500, "zh 5") });

        CollectionAssert.AreEqual(new long[] { 1, 2, 5, 9 }, VisibleIds(state));
        Assert.AreEqual(1, state.FirstDatabaseId);
        Assert.AreEqual(9, state.LastDatabaseId);
    }

    [TestMethod]
    public void MergeStashRows_UsesNegativeIds_AndNeverCollidesWithDatabaseIds()
    {
        var state = new LogViewState();
        state.AddDatabaseRows(new[] { Row(1, 1000, "database row") });

        // 暂存条目也可能携带 Id=1；它必须获得负数临时 ID，而不是和数据库行冲突。
        var added = state.MergeStashRows(new[] { Row(1, 2000, "stash row") });

        Assert.AreEqual(1, added);
        Assert.AreEqual(2, state.Count);
        Assert.AreEqual(1, state.DatabaseRowCount);
        Assert.AreEqual(1, state.TemporaryRowCount);
        Assert.IsTrue(state.Items.Any(row => row.Id == 1 && row.Message == "database row"));
        Assert.IsTrue(state.Items.Any(row => row.Id < 0 && row.Message == "stash row"));
        Assert.AreEqual(1, state.LastDatabaseId);
    }

    [TestMethod]
    public void MergeStashRows_DeduplicatesContentAlreadyWrittenToDatabase()
    {
        var state = new LogViewState();
        state.AddDatabaseRows(new[]
        {
            Row(5, 1000, "same message", component: "Core", category: "Init")
        });

        var added = state.MergeStashRows(new[]
        {
            // 不同 ID，但时间戳/组件/分类/消息都相同：说明暂存日志已回写。
            Row(99, 1000, "same message", component: "Core", category: "Init")
        });

        Assert.AreEqual(0, added);
        Assert.AreEqual(1, state.Count);
    }

    [TestMethod]
    public void ContentIdentity_AfterLazyEnable_DeduplicatesStashAndReplacesWrittenRow()
    {
        var state = new LogViewState();

        // DB-only load must not require content keys; later stash merge rebuilds the counts once.
        state.AddDatabaseRows(new[] { Row(1, 1000, "db one") });
        Assert.AreEqual(0, state.MergeStashRows(new[] { Row(99, 1000, "db one") }));
        Assert.AreEqual(1, state.Count);

        state.MergeStashRows(new[] { Row(50, 2000, "stash two") });
        Assert.AreEqual(2, state.Count);
        Assert.AreEqual(1, state.TemporaryRowCount);

        // Enabled path: the real database row replaces the content-identical temporary row.
        state.AddDatabaseRows(new[] { Row(100, 2000, "stash two") });

        Assert.AreEqual(2, state.Count);
        Assert.AreEqual(0, state.TemporaryRowCount);
        Assert.IsTrue(state.Items.Any(row => row.Id == 100));
        Assert.IsFalse(state.Items.Any(row => row.Id < 0));
    }

    [TestMethod]
    public void MergeStashRows_DoesNotAdvanceDatabaseCursor()
    {
        var state = new LogViewState();
        state.MergeStashRows(new[] { Row(42, 1000, "stash only") });

        Assert.AreEqual(1, state.Count);
        Assert.AreEqual(0, state.FirstDatabaseId);
        Assert.AreEqual(0, state.LastDatabaseId);
        Assert.IsTrue(state.Items[0].Id < 0);
    }

    [TestMethod]
    public void BuildVisible_SearchIsCaseInsensitive_AndUsesDisplayMessage()
    {
        var state = new LogViewState();
        state.AddDatabaseRows(new[]
        {
            Row(2, 2000, "Needle in a haystack", component: "Core", category: "Alpha"),
            Row(1, 1000, "unrelated text", component: "Shell", category: "Beta")
        });

        var search = new LogFilterCriteria(
            searchText: "NEEDLE",
            startTime: null,
            endTime: null,
            levels: new[] { 0, 1, 2, 3, 4, 5 },
            components: Array.Empty<string>(),
            categories: Array.Empty<string>());

        CollectionAssert.AreEqual(new long[] { 2 }, VisibleIds(state, search));

        var component = new LogFilterCriteria(
            searchText: null,
            startTime: null,
            endTime: null,
            levels: new[] { 0, 1, 2, 3, 4, 5 },
            components: new[] { "Shell" },
            categories: Array.Empty<string>());
        CollectionAssert.AreEqual(new long[] { 1 }, VisibleIds(state, component));

        var category = new LogFilterCriteria(
            searchText: null,
            startTime: null,
            endTime: null,
            levels: new[] { 0, 1, 2, 3, 4, 5 },
            components: Array.Empty<string>(),
            categories: new[] { "Alpha" });
        CollectionAssert.AreEqual(new long[] { 2 }, VisibleIds(state, category));
    }

    [TestMethod]
    public void RemoveDatabaseIds_ThenRefilter_DoesNotResurrectDeletedRows()
    {
        var state = new LogViewState();
        state.AddDatabaseRows(new[]
        {
            Row(3, 3000, "three"),
            Row(2, 2000, "two"),
            Row(1, 1000, "one")
        });

        var removed = state.RemoveDatabaseIds(new long[] { 2 });

        Assert.AreEqual(1, removed);
        CollectionAssert.AreEqual(new long[] { 1, 3 }, VisibleIds(state));

        // 再次全量过滤（模拟删除后的 refilter）不能把已删除行加回来。
        var filter = new LogFilterCriteria(
            searchText: null,
            startTime: null,
            endTime: null,
            levels: new[] { 0, 1, 2, 3, 4, 5 },
            components: Array.Empty<string>(),
            categories: Array.Empty<string>());
        CollectionAssert.AreEqual(new long[] { 1, 3 }, VisibleIds(state, filter));
    }

    [TestMethod]
    public void ContentKey_IncludesLevelExceptionAndProperties()
    {
        var databaseRow = Row(1, 1000, "same message", component: "Core", category: "Init");
        databaseRow.Level = 2;

        var differentLevel = new LogViewState();
        differentLevel.AddDatabaseRows(new[] { databaseRow });
        Assert.AreEqual(
            1,
            differentLevel.MergeStashRows(new[]
            {
                Row(2, 1000, "same message", component: "Core", category: "Init", level: 4)
            }));
        Assert.AreEqual(2, differentLevel.Count);

        var differentException = new LogViewState();
        differentException.AddDatabaseRows(new[] { databaseRow });
        var exceptionStash = Row(3, 1000, "same message", component: "Core", category: "Init");
        exceptionStash.Exception = "boom";
        Assert.AreEqual(1, differentException.MergeStashRows(new[] { exceptionStash }));
        Assert.AreEqual(2, differentException.Count);

        var differentProperties = new LogViewState();
        differentProperties.AddDatabaseRows(new[] { databaseRow });
        var propertiesStash = Row(4, 1000, "same message", component: "Core", category: "Init");
        propertiesStash.Props_Json = "{\"k\":1}";
        Assert.AreEqual(1, differentProperties.MergeStashRows(new[] { propertiesStash }));
        Assert.AreEqual(2, differentProperties.Count);
    }

    [TestMethod]
    public void ContentKey_IsUnambiguous_WhenFieldsContainSeparatorCharacters()
    {
        var first = Row(1, 1000, "message");
        first.Component = "a\u001fb";
        first.Category = "c";

        var second = Row(1, 1000, "message");
        second.Component = "a";
        second.Category = "b\u001fc";

        Assert.AreNotEqual(LogRowIdentity.ContentKey(first), LogRowIdentity.ContentKey(second));
    }

    [TestMethod]
    public void AddDatabaseRows_IgnoresNonPositiveRuntimeIds()
    {
        var state = new LogViewState();

        state.AddDatabaseRows(new[] { Row(0, 1000, "invalid"), Row(-7, 2000, "temporary") });

        Assert.AreEqual(0, state.Count);
        Assert.AreEqual(0, state.LastDatabaseId);
    }
}
