using System;
using System.Collections.Generic;
using System.Collections.Specialized;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Models.Events;
using ClipBridgeShell_CS.Interop;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Services.Logging;
using ClipBridgeShell_CS.ViewModels;
using Microsoft.VisualStudio.TestTools.UnitTesting;

namespace ClipBridgeShell_CS.Tests.MSTest;

/// <summary>
/// LogsViewModel 的 headless 测试：合成 core host + 同步 UiDispatcher。
/// 不启动 WinUI、不读写真实用户目录、不依赖任何 Rust/FFI。
/// </summary>
[TestClass]
public class LogsViewModelTests
{
    private static LogsViewModel CreateViewModel(
        FakeCoreHostService core,
        int capacity = LogViewState.DefaultCapacity,
        string initialLanguage = "en-US",
        ILogsUiDispatcher? uiDispatcher = null)
    {
        return new LogsViewModel(
            core,
            stashManager: null,
            eventPump: null,
            localSettings: null,
            loggerFactory: null,
            uiDispatcher: uiDispatcher ?? ImmediateLogsUiDispatcher.Instance,
            initialLanguage: initialLanguage,
            autoStart: false,
            pollInterval: TimeSpan.Zero,
            loadedCapacity: capacity);
    }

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

    private static long[] ItemIds(LogsViewModel vm) => vm.Items.Select(row => row.Id).ToArray();

    [TestMethod]
    public async Task StartTracking_LoadsLatestNewestAtBottom_AndPassesNormalizedLanguage()
    {
        var core = new FakeCoreHostService();
        core.AddRow(Row(3, 3000, "third"));
        core.AddRow(Row(2, 2000, "second"));
        core.AddRow(Row(1, 1000, "first"));
        using var vm = CreateViewModel(core);

        await vm.StartTrackingAsync();

        CollectionAssert.AreEqual(new long[] { 1, 2, 3 }, ItemIds(vm));
        Assert.AreEqual(3, vm.LoadedCount);
        Assert.AreEqual(3, vm.VisibleCount);
        Assert.IsFalse(vm.IsBusy);
        Assert.AreEqual("en-US", core.LatestCalls.Last().Language);
        // 搜索/语言必须走显式参数；搜索本身在客户端对 DisplayMessage 过滤，不再用 SQL LIKE。
        Assert.IsNull(core.LatestCalls.Last().Like);
    }

    [TestMethod]
    public async Task SuspendTracking_StopsCoreReads_AndResumeLoadsOnce()
    {
        var core = new FakeCoreHostService();
        core.AddRow(Row(1, 1000, "first"));
        using var vm = CreateViewModel(core);

        await vm.StartTrackingAsync();
        Assert.AreEqual(1, vm.Items.Count);
        var latestCalls = core.LatestCalls.Count;
        var afterCalls = core.AfterCalls.Count;

        // 页面离开可视树：停轮询、作废在途结果，但保留状态（页面被 Frame 缓存）。
        vm.SuspendTracking();
        core.AddRow(Row(2, 2000, "second"));

        // 挂起期间到达的 poll 信号（以及任何定时器）都不得读取 Core。
        await vm.PollOnceAsync();
        Assert.AreEqual(latestCalls, core.LatestCalls.Count, "suspended view must not query latest");
        Assert.AreEqual(afterCalls, core.AfterCalls.Count, "suspended view must not query after-id");
        Assert.AreEqual(1, vm.Items.Count, "suspended view must not advance the visible window");

        // 返回页面：只补一次最新窗口，文档发布走增量。
        await vm.ResumeTrackingAsync();
        CollectionAssert.AreEqual(new long[] { 1, 2 }, ItemIds(vm));
        Assert.AreEqual(2L, vm.LastDatabaseCursor);
        Assert.AreEqual(2, vm.Items.Count);
    }

    [TestMethod]
    public async Task TailPoll_DrainsMoreThanOnePage_WithoutLosingRows()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 100; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        for (var id = 101; id <= 700; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        await vm.PollOnceAsync();

        Assert.AreEqual(700, vm.Items.Count);
        CollectionAssert.AreEqual(Enumerable.Range(1, 700).Select(i => (long)i).ToArray(), ItemIds(vm));
        Assert.AreEqual(700, vm.LoadedCount);
        Assert.AreEqual(700L, vm.LastDatabaseCursor);
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task TailPoll_WithOutOfOrderTimestamps_DrainsByIdCursorWithoutLosingRows()
    {
        var core = new FakeCoreHostService();
        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();
        Assert.AreEqual(0L, vm.LastDatabaseCursor);

        // 时间戳与 ID 顺序相反：after-id 必须按 ID 选页（真实核心合同），
        // 视图仍按 (时间, ID) 显示。若游标按时间选页会跨页漏行。
        for (var id = 1; id <= 610; id++)
        {
            core.AddRow(Row(id, 1_000_000L - (id * 1000L), $"row {id}"));
        }

        await vm.PollOnceAsync();

        Assert.AreEqual(610, vm.Items.Count);
        Assert.AreEqual(610L, vm.LastDatabaseCursor);
        var expected = Enumerable.Range(1, 610)
            .OrderByDescending(id => id)
            .Select(id => (long)id)
            .ToArray();
        CollectionAssert.AreEqual(expected, ItemIds(vm));
        var afterCalls = core.AfterCalls.Select(call => call.AfterId).ToArray();
        CollectionAssert.AreEqual(new long[] { 0, 500 }, afterCalls);
    }

    [TestMethod]
    public async Task FullBuffer_SlidingAppend_OnlyNotifiesTheChangedBoundaryRows()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 500; id++) core.AddRow(Row(id, id * 1000, $"row {id}"));
        using var vm = CreateViewModel(core, capacity: 500);
        await vm.StartTrackingAsync();
        var retained = vm.Items[20];
        var notifications = 0;
        vm.Items.CollectionChanged += (_, _) => notifications++;

        for (var id = 501; id <= 520; id++) core.AddRow(Row(id, id * 1000, $"row {id}"));
        await vm.PollOnceAsync();

        CollectionAssert.AreEqual(Enumerable.Range(21, 500).Select(id => (long)id).ToArray(), ItemIds(vm));
        Assert.AreSame(retained, vm.Items[0], "Existing rows should survive a sliding window update.");
        Assert.IsTrue(notifications <= 40, $"20 evictions + 20 appends should not rebuild 500 rows; got {notifications} notifications.");
    }

    [TestMethod]
    public async Task FullBuffer_LargeFollowedAppend_PublishesOrderedDeltaWithoutReset()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 500; id++) core.AddRow(Row(id, id * 1000, $"row {id}"));
        using var vm = CreateViewModel(core, capacity: 500);
        await vm.StartTrackingAsync();

        var retained = vm.Items[199]; // row 200 survives the 100-row eviction
        var actions = new List<NotifyCollectionChangedAction>();
        vm.Items.CollectionChanged += (_, e) => actions.Add(e.Action);

        for (var id = 501; id <= 600; id++) core.AddRow(Row(id, id * 1000, $"row {id}"));
        await vm.PollOnceAsync();

        Assert.IsFalse(actions.Contains(NotifyCollectionChangedAction.Reset),
            "The live projection must never Reset on a normal append.");
        Assert.AreEqual(200, actions.Count, "100 descending removals + 100 ordered inserts.");
        CollectionAssert.AreEqual(Enumerable.Range(101, 500).Select(id => (long)id).ToArray(), ItemIds(vm));
        Assert.AreSame(retained, vm.Items[99], "Retained row references must survive the delta.");
        Assert.AreEqual(500, vm.LoadedCount);
        Assert.AreEqual(500, vm.VisibleCount);
        Assert.AreEqual(600L, vm.LastDatabaseCursor);
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task FullBuffer_LargeAppend_WhenBrowsingHistory_UsesIncrementalDiff()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 500; id++) core.AddRow(Row(id, id * 1000, $"row {id}"));
        using var vm = CreateViewModel(core, capacity: 500);
        await vm.StartTrackingAsync();
        vm.IsScrolledToBottom = false;
        var retained = vm.Items[199];

        var actions = new List<NotifyCollectionChangedAction>();
        vm.Items.CollectionChanged += (_, e) => actions.Add(e.Action);

        for (var id = 501; id <= 600; id++) core.AddRow(Row(id, id * 1000, $"row {id}"));
        await vm.PollOnceAsync();

        Assert.AreEqual(0, actions.Count, "Browsing must keep the published rows/viewport untouched.");
        Assert.AreEqual(500, vm.Items.Count);
        Assert.AreSame(retained, vm.Items[199]);
        Assert.AreEqual(100, vm.PendingLogCount);
        Assert.AreEqual(500L, vm.LastDatabaseCursor);

        vm.IsScrolledToBottom = true;
        await vm.ResumeAsync();

        Assert.IsFalse(actions.Contains(NotifyCollectionChangedAction.Reset));
        CollectionAssert.AreEqual(Enumerable.Range(101, 500).Select(id => (long)id).ToArray(), ItemIds(vm));
        Assert.AreEqual(600L, vm.LastDatabaseCursor);
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task FullBuffer_LargeAppend_WithSelection_UsesIncrementalDiff()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 500; id++) core.AddRow(Row(id, id * 1000, $"row {id}"));
        using var vm = CreateViewModel(core, capacity: 500);
        await vm.StartTrackingAsync();
        vm.SelectedLogIds.Add(200);
        var selected = vm.Items[199];

        var actions = new List<NotifyCollectionChangedAction>();
        vm.Items.CollectionChanged += (_, e) => actions.Add(e.Action);

        for (var id = 501; id <= 600; id++) core.AddRow(Row(id, id * 1000, $"row {id}"));
        await vm.PollOnceAsync();

        Assert.IsFalse(actions.Contains(NotifyCollectionChangedAction.Reset),
            "A selection must keep the TableView viewport/selection stable.");
        Assert.AreSame(selected, vm.Items[99], "The selected row reference must survive the append.");
        Assert.IsTrue(vm.SelectedLogIds.Contains(200));
        Assert.AreEqual(600L, vm.LastDatabaseCursor);
    }

    [TestMethod]
    public async Task SelectionHold_LargePendingBatch_ResumesWithoutReset()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 500; id++) core.AddRow(Row(id, id * 1000, $"row {id}"));
        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        await vm.SetTextSelectionHold(true);
        var actions = new List<NotifyCollectionChangedAction>();
        vm.Items.CollectionChanged += (_, e) => actions.Add(e.Action);

        for (var id = 501; id <= 600; id++) core.AddRow(Row(id, id * 1000, $"row {id}"));
        await vm.PollOnceAsync();

        Assert.AreEqual(0, actions.Count, "Hold must not mutate the live Items during observation.");
        Assert.AreEqual(500, vm.Items.Count);
        Assert.AreEqual(500L, vm.LastDatabaseCursor);
        Assert.AreEqual(100, vm.PendingLogCount);

        await vm.SetTextSelectionHold(false);

        Assert.IsFalse(actions.Contains(NotifyCollectionChangedAction.Reset),
            "Release must publish an ordered delta from the old projection, not a Reset.");
        Assert.AreEqual(600, vm.Items.Count);
        Assert.AreEqual(600L, vm.LastDatabaseCursor);
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task FullBuffer_BackdatedAppend_DoesNotInsertRowsTrimmedByCapacity()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 5; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core, capacity: 5);
        await vm.StartTrackingAsync();
        CollectionAssert.AreEqual(new long[] { 1, 2, 3, 4, 5 }, ItemIds(vm));

        // 新 ID 但更旧的时间：容量按 ID 保留最新 5 条（3..7），显示仍按时间排序。
        core.AddRow(Row(6, 0, "old 6"));
        core.AddRow(Row(7, 100, "old 7"));

        await vm.PollOnceAsync();

        CollectionAssert.AreEqual(new long[] { 6, 7, 3, 4, 5 }, ItemIds(vm));
        Assert.AreEqual(5, vm.Items.Count);
        Assert.AreEqual(5, vm.LoadedCount);
        Assert.AreEqual(7L, vm.LastDatabaseCursor);
    }

    [TestMethod]
    public async Task Pause_FreezesView_ThenResumeCatchesUpFromCursor()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 50; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        vm.IsPaused = true;
        for (var id = 51; id <= 650; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        await vm.PollOnceAsync();

        Assert.IsTrue(vm.IsPaused);
        Assert.AreEqual(50, vm.Items.Count);
        Assert.IsTrue(vm.PendingLogCount > 0, "Paused mode must report unseen rows.");
        Assert.AreEqual(50L, vm.LastDatabaseCursor);

        await vm.ResumeAsync();

        Assert.IsFalse(vm.IsPaused);
        Assert.AreEqual(650, vm.Items.Count);
        CollectionAssert.AreEqual(Enumerable.Range(1, 650).Select(i => (long)i).ToArray(), ItemIds(vm));
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task PauseObserveThree_WhileBrowsing_KeepsWindowUntilFollowResumes()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        // 关闭跟随，使 Resume 回放这 3 条时也会走 Pending += added 分支；
        // 暂停观察已经计过这 3 条，恢复时不能变成 6。
        vm.AutoScroll = false;
        vm.IsPaused = true;
        core.AddRow(Row(11, 11_000, "row 11"));
        core.AddRow(Row(12, 12_000, "row 12"));
        core.AddRow(Row(13, 13_000, "row 13"));

        await vm.PollOnceAsync();
        Assert.AreEqual(3, vm.PendingLogCount);
        Assert.AreEqual(10, vm.Items.Count);
        Assert.AreEqual(10L, vm.LastDatabaseCursor);

        // 浏览/非跟随状态下解除暂停仍不抢回视口；回到跟随才读最新窗口并提交。
        await vm.ResumeAsync();
        Assert.AreEqual(10, vm.Items.Count);
        Assert.AreEqual(3, vm.PendingLogCount);

        vm.AutoScroll = true;
        vm.IsScrolledToBottom = true;
        await vm.ResumeAsync();

        Assert.AreEqual(13, vm.Items.Count);
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task SelectionHold_FreezesIncrementalUpdates_ThenReleaseCatchesUpFromCursor()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        await vm.SetTextSelectionHold(true);
        for (var id = 11; id <= 15; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        await vm.PollOnceAsync();

        Assert.IsTrue(vm.IsTextSelectionHeld);
        Assert.AreEqual(10, vm.Items.Count, "Held selection must freeze incremental Items updates.");
        Assert.AreEqual(10L, vm.LastDatabaseCursor, "Held selection must not advance the applied cursor.");
        Assert.AreEqual(5, vm.PendingLogCount);

        await vm.SetTextSelectionHold(false);

        Assert.IsFalse(vm.IsTextSelectionHeld);
        Assert.AreEqual(15, vm.Items.Count);
        CollectionAssert.AreEqual(Enumerable.Range(1, 15).Select(i => (long)i).ToArray(), ItemIds(vm));
        Assert.AreEqual(15L, vm.LastDatabaseCursor);
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task SelectionHold_WhenNotFollowing_UsesPendingAccountingWithoutDoubleCount()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();
        vm.AutoScroll = false;

        await vm.SetTextSelectionHold(true);
        for (var id = 11; id <= 15; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        await vm.PollOnceAsync();
        Assert.AreEqual(10, vm.Items.Count);
        Assert.AreEqual(5, vm.PendingLogCount);

        await vm.SetTextSelectionHold(false);

        Assert.AreEqual(10, vm.Items.Count, "Still browsing: hold release must not publish rows.");
        Assert.AreEqual(5, vm.PendingLogCount);

        vm.AutoScroll = true;
        vm.ScrollToBottom();
        await vm.ResumeAsync();

        Assert.AreEqual(15, vm.Items.Count);
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task SelectionHold_DoesNotOverrideExplicitPauseToggle()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        vm.IsPaused = true;
        await vm.SetTextSelectionHold(true);
        for (var id = 11; id <= 15; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        await vm.PollOnceAsync();
        Assert.IsTrue(vm.IsPaused);
        Assert.AreEqual(10, vm.Items.Count);
        Assert.AreEqual(5, vm.PendingLogCount);

        // 只释放瞬态选择冻结：显式暂停仍然拥有冻结语义，不触发恢复追平。
        await vm.SetTextSelectionHold(false);
        Assert.IsTrue(vm.IsPaused);
        Assert.AreEqual(10, vm.Items.Count);
        Assert.AreEqual(10L, vm.LastDatabaseCursor);
        Assert.AreEqual(5, vm.PendingLogCount);

        await vm.ResumeAsync();

        Assert.IsFalse(vm.IsPaused);
        Assert.AreEqual(15, vm.Items.Count);
        Assert.AreEqual(15L, vm.LastDatabaseCursor);
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task Pause_WithMoreThanTwoWindows_HistoryAndLanguageUsePublishedBlock()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 1000; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();
        Assert.AreEqual(500, vm.Items.Count, "Initial latest page is bounded by QueryPageSize.");
        Assert.AreEqual(1000L, vm.LastDatabaseCursor);
        Assert.AreEqual(501L, vm.Items[0].Id);

        // 冻结前先显式建立 1,000 行的已发布块；随后冻结期间追加 >2 个窗口。
        await vm.LoadOlderLogsAsync();
        Assert.AreEqual(1000, vm.Items.Count);
        Assert.AreEqual(1L, vm.Items[0].Id);

        await vm.SetTextSelectionHold(true);
        for (var id = 1001; id <= 13000; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        await vm.PollOnceAsync();

        Assert.AreEqual(1000, vm.Items.Count, "Frozen incoming data must not advance the published window.");
        Assert.AreEqual(1000L, vm.LastDatabaseCursor);
        Assert.AreEqual(12000, vm.PendingLogCount);

        // 历史/locale 显式操作仍以已发布未筛选 ID 块（501..1000）为边界，不跳到最新。
        await vm.LoadOlderLogsAsync();
        Assert.AreEqual(1000, vm.Items.Count);
        Assert.AreEqual(1L, vm.Items[0].Id);

        core.AfterInterceptor = (rows, language, _) => Task.FromResult(
            rows.Select(row => CloneWithMessage(
                row,
                language == "zh-CN" ? $"zh-{row.Id}" : row.Message)).ToList());
        await vm.RefreshLanguageAsync("zh-CN");
        Assert.AreEqual(1000, vm.Items.Count);
        Assert.AreEqual(1000L, vm.LastDatabaseCursor);
        Assert.IsTrue(vm.Items.All(row => row.Message.StartsWith("zh-", StringComparison.Ordinal)));

        await vm.SetTextSelectionHold(false);

        Assert.AreEqual(5000, vm.Items.Count);
        Assert.AreEqual(8001L, vm.Items[0].Id);
        Assert.AreEqual(13000L, vm.Items[^1].Id);
        Assert.AreEqual(vm.Items.Count, vm.Items.Select(row => row.Id).Distinct().Count());
        Assert.AreEqual(13000L, vm.LastDatabaseCursor);
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task LiveInput_ExceedingCapacity_RetainsNewestIdsWithoutDuplicates()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 500; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();
        var actions = new List<NotifyCollectionChangedAction>();
        vm.Items.CollectionChanged += (_, e) => actions.Add(e.Action);

        for (var id = 501; id <= 12500; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        await vm.PollOnceAsync();

        Assert.AreEqual(5000, vm.Items.Count);
        Assert.AreEqual(7501L, vm.Items[0].Id);
        Assert.AreEqual(12500L, vm.Items[^1].Id);
        Assert.AreEqual(5000, vm.Items.Select(row => row.Id).Distinct().Count());
        Assert.AreEqual(5000, vm.LoadedCount);
        Assert.AreEqual(12500L, vm.LastDatabaseCursor);
        Assert.AreEqual(0, vm.PendingLogCount);
        Assert.IsFalse(actions.Contains(NotifyCollectionChangedAction.Reset));
    }

    [TestMethod]
    public async Task QueryFailureAfterFirstPage_DoesNotAdvanceStateOrCursor()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 100; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();
        Assert.AreEqual(100L, vm.LastDatabaseCursor);

        for (var id = 101; id <= 700; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        var calls = 0;
        core.AfterInterceptor = (rows, _, _) =>
        {
            if (Interlocked.Increment(ref calls) >= 2)
            {
                throw new InvalidOperationException("transient query failure");
            }

            return Task.FromResult(rows);
        };

        await vm.PollOnceAsync();

        Assert.AreEqual(100, vm.Items.Count);
        Assert.AreEqual(100L, vm.LastDatabaseCursor);

        core.AfterInterceptor = null;
        await vm.PollOnceAsync();

        Assert.AreEqual(700, vm.Items.Count);
        Assert.AreEqual(700L, vm.LastDatabaseCursor);
        Assert.AreEqual(700, vm.Items.Select(row => row.Id).Distinct().Count());
    }

    [TestMethod]
    public async Task RepauseWhileLatestQueryAwaits_PreservesFrozenWindowAndPending()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();
        vm.IsPaused = true;
        for (var id = 11; id <= 15; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        await vm.PollOnceAsync();
        Assert.AreEqual(10, vm.Items.Count);
        Assert.AreEqual(10L, vm.LastDatabaseCursor);
        Assert.AreEqual(5, vm.PendingLogCount);

        var latestStarted = new TaskCompletionSource<object?>(TaskCreationOptions.RunContinuationsAsynchronously);
        var releaseLatest = new TaskCompletionSource<object?>(TaskCreationOptions.RunContinuationsAsynchronously);
        core.LatestInterceptor = async (rows, _, _) =>
        {
            latestStarted.TrySetResult(null);
            await releaseLatest.Task;
            return rows;
        };

        var resume = vm.ResumeAsync();
        await latestStarted.Task.WaitAsync(TimeSpan.FromSeconds(10));
        vm.IsPaused = true;
        releaseLatest.TrySetResult(null);
        await resume;

        Assert.IsTrue(vm.IsPaused);
        Assert.AreEqual(10, vm.Items.Count, "Aborted latest commit must keep the frozen projection.");
        Assert.AreEqual(10L, vm.LastDatabaseCursor);
        Assert.AreEqual(5, vm.PendingLogCount);

        core.LatestInterceptor = null;
        await vm.ResumeAsync();

        Assert.AreEqual(15, vm.Items.Count);
        Assert.AreEqual(15L, vm.LastDatabaseCursor);
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task FreezeWhileLiveQueryAwaits_DiscardsStagedRowsAndCountsPending()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        var queryStarted = new TaskCompletionSource<object?>(TaskCreationOptions.RunContinuationsAsynchronously);
        var releaseQuery = new TaskCompletionSource<object?>(TaskCreationOptions.RunContinuationsAsynchronously);
        core.AfterInterceptor = async (rows, _, _) =>
        {
            queryStarted.TrySetResult(null);
            await releaseQuery.Task;
            return rows;
        };

        for (var id = 11; id <= 15; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        var poll = vm.PollOnceAsync();
        await queryStarted.Task.WaitAsync(TimeSpan.FromSeconds(10));
        vm.IsPaused = true;
        releaseQuery.TrySetResult(null);
        await poll;

        Assert.AreEqual(10, vm.Items.Count);
        Assert.AreEqual(10L, vm.LastDatabaseCursor);
        Assert.AreEqual(5, vm.PendingLogCount);

        await vm.ResumeAsync();

        Assert.AreEqual(15, vm.Items.Count);
        Assert.AreEqual(15L, vm.LastDatabaseCursor);
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task LiveBatchQueuedBeforePublish_FreezeKeepsPinnedWindowAndPending()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 1000; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        var dispatcher = new GatedLogsUiDispatcher();
        using var vm = CreateViewModel(core, uiDispatcher: dispatcher);
        await vm.StartTrackingAsync();
        Assert.AreEqual(500, vm.Items.Count);
        Assert.AreEqual(1000L, vm.LastDatabaseCursor);

        for (var id = 1001; id <= 1600; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        dispatcher.Gated = true;
        var poll = Task.Run(() => vm.PollOnceAsync());
        await dispatcher.WaitForNextAsync().WaitAsync(TimeSpan.FromSeconds(10));

        // 后台已抓取 live 页并排队发表，但用户此时暂停；发表回调必须保持固定窗口。
        vm.IsPaused = true;
        while (!poll.IsCompleted)
        {
            if (!dispatcher.RunNext())
            {
                await Task.WhenAny(dispatcher.WaitForNextAsync(), poll)
                    .WaitAsync(TimeSpan.FromSeconds(10));
            }
        }

        await poll;

        Assert.AreEqual(500, vm.Items.Count);
        Assert.AreEqual(501L, vm.Items[0].Id);
        Assert.AreEqual(1000L, vm.LastDatabaseCursor);
        Assert.AreEqual(600, vm.PendingLogCount);

        dispatcher.Gated = false;

        // 冻结期间历史/locale 只操作固定的已发布 ID 块。
        await vm.LoadOlderLogsAsync();
        Assert.AreEqual(1000, vm.Items.Count);
        Assert.AreEqual(1L, vm.Items[0].Id);
        Assert.AreEqual(600, vm.PendingLogCount);

        core.AfterInterceptor = (rows, language, _) => Task.FromResult(
            rows.Select(row => CloneWithMessage(
                row,
                language == "zh-CN" ? $"zh-{row.Id}" : row.Message)).ToList());
        await vm.RefreshLanguageAsync("zh-CN");
        Assert.AreEqual(1000, vm.Items.Count);
        Assert.AreEqual(1000L, vm.LastDatabaseCursor);
        Assert.IsTrue(vm.Items.All(row => row.Message.StartsWith("zh-", StringComparison.Ordinal)));
        Assert.AreEqual(600, vm.PendingLogCount);

        await vm.ResumeAsync();

        Assert.AreEqual(1600, vm.Items.Count);
        Assert.AreEqual(1L, vm.Items[0].Id);
        Assert.AreEqual(1600L, vm.Items[^1].Id);
        Assert.AreEqual(1600L, vm.LastDatabaseCursor);
        Assert.AreEqual(1600, vm.Items.Select(row => row.Id).Distinct().Count());
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task CatchUp_MergesMultiplePages_AndPublishesOnceWithoutReset()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 500; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        var actions = new List<NotifyCollectionChangedAction>();
        vm.Items.CollectionChanged += (_, e) => actions.Add(e.Action);

        // 600 条新行 = 500 条 after 页 + 100 条尾页；后台合并两页后只发表一次差量。
        for (var id = 501; id <= 1100; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        await vm.PollOnceAsync();

        Assert.IsFalse(actions.Contains(NotifyCollectionChangedAction.Reset));
        Assert.AreEqual(600, actions.Count, "One 600-row insert...");
        Assert.AreEqual(1100, vm.Items.Count);
        Assert.AreEqual(1100L, vm.LastDatabaseCursor);
        Assert.AreEqual(1100, vm.LoadedCount);
        Assert.AreEqual(1100, vm.VisibleCount);
        CollectionAssert.AreEqual(Enumerable.Range(1, 1100).Select(i => (long)i).ToArray(), ItemIds(vm));
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task SearchFilter_AppliesToIncrementalAppends_WithoutFullRebuild()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, id % 2 == 0 ? $"drop {id}" : $"keep {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();
        vm.FilterText = "keep";
        await vm.ApplyFiltersNowAsync();
        Assert.AreEqual(5, vm.Items.Count);

        for (var id = 11; id <= 20; id++)
        {
            core.AddRow(Row(id, id * 1000, id % 2 == 0 ? $"drop {id}" : $"keep {id}"));
        }

        await vm.PollOnceAsync();

        Assert.AreEqual(20, vm.LoadedCount);
        Assert.AreEqual(10, vm.Items.Count);
        Assert.AreEqual(10, vm.VisibleCount);
        Assert.IsTrue(vm.Items.All(row => row.Message.StartsWith("keep ", StringComparison.Ordinal)));
        CollectionAssert.AreEqual(
            new long[] { 1, 3, 5, 7, 9, 11, 13, 15, 17, 19 },
            ItemIds(vm));
        Assert.AreEqual(20L, vm.LastDatabaseCursor);
    }

    [TestMethod]
    public async Task FollowedFilteredPage_WithNoVisibleChange_DoesNotResetOrScroll()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, id % 2 == 0 ? $"drop {id}" : $"keep {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();
        vm.FilterText = "keep";
        await vm.ApplyFiltersNowAsync();
        Assert.AreEqual(5, vm.Items.Count);

        var actions = new List<NotifyCollectionChangedAction>();
        var tailRequests = 0;
        vm.Items.CollectionChanged += (_, e) => actions.Add(e.Action);
        vm.TailRequested += (_, _) => tailRequests++;

        for (var id = 11; id <= 110; id++)
        {
            core.AddRow(Row(id, id * 1000, $"drop {id}"));
        }

        await vm.PollOnceAsync();

        Assert.AreEqual(0, actions.Count, "Reference-identical snapshot must not emit Reset.");
        Assert.AreEqual(0, tailRequests, "No visible change must not request a follow scroll.");
        Assert.AreEqual(110, vm.LoadedCount);
        Assert.AreEqual(5, vm.VisibleCount);
        Assert.AreEqual(110L, vm.LastDatabaseCursor);
    }

    [TestMethod]
    public async Task AttachedDocument_DelayedAck_DoesNotAdvanceCursorOrCountsEarly()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        var publications = new List<LogDocumentPublication>();
        var liveStarted = new TaskCompletionSource<object?>(TaskCreationOptions.RunContinuationsAsynchronously);
        var liveAck = new TaskCompletionSource<LogProjectionResult>(TaskCreationOptions.RunContinuationsAsynchronously);
        vm.AttachDocumentPublisher((publication, _) =>
        {
            publications.Add(publication);
            if (publication.Live)
            {
                liveStarted.TrySetResult(null);
                return liveAck.Task;
            }

            return Task.FromResult(LogProjectionResult.Applied);
        });

        await vm.StartTrackingAsync();

        Assert.AreEqual(0, vm.Items.Count, "Attached renderer must not receive per-row Items mutations.");
        Assert.AreEqual(10, vm.LoadedCount);
        Assert.AreEqual(10L, vm.LastDatabaseCursor);
        Assert.AreEqual(10, vm.LoadedItemsSnapshot().Count);
        Assert.AreEqual("en-US", vm.PublishedLanguage);
        Assert.AreEqual(1, publications.Count);
        Assert.IsFalse(publications[0].Live);
        Assert.AreEqual("en-US", publications[0].Language);

        for (var id = 11; id <= 15; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        var poll = vm.PollOnceAsync();
        await liveStarted.Task.WaitAsync(TimeSpan.FromSeconds(5));

        Assert.AreEqual(10, vm.LoadedCount, "ACK must gate count publication.");
        Assert.AreEqual(10L, vm.LastDatabaseCursor, "ACK must gate cursor commit.");
        Assert.AreEqual(10, vm.LoadedItemsSnapshot().Count);
        Assert.AreEqual(0, vm.Items.Count);

        liveAck.TrySetResult(LogProjectionResult.Applied);
        await poll;

        Assert.AreEqual(15, vm.LoadedCount);
        Assert.AreEqual(15L, vm.LastDatabaseCursor);
        Assert.AreEqual(15, vm.LoadedItemsSnapshot().Count);
        Assert.AreEqual(2, publications.Count);
        Assert.IsTrue(publications[1].Live);
        Assert.IsTrue(publications[1].Follow);
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task AttachedDocument_ExplicitInitialAndLatestAck_GateCursorAndSnapshot()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        var publications = new List<LogDocumentPublication>();
        var initialStarted = new TaskCompletionSource<object?>(TaskCreationOptions.RunContinuationsAsynchronously);
        var initialAck = new TaskCompletionSource<LogProjectionResult>(TaskCreationOptions.RunContinuationsAsynchronously);
        var refreshStarted = new TaskCompletionSource<object?>(TaskCreationOptions.RunContinuationsAsynchronously);
        var refreshAck = new TaskCompletionSource<LogProjectionResult>(TaskCreationOptions.RunContinuationsAsynchronously);
        vm.AttachDocumentPublisher((publication, _) =>
        {
            publications.Add(publication);
            if (publications.Count == 1)
            {
                initialStarted.TrySetResult(null);
                return initialAck.Task;
            }

            refreshStarted.TrySetResult(null);
            return refreshAck.Task;
        });

        var startTask = vm.StartTrackingAsync();
        await initialStarted.Task.WaitAsync(TimeSpan.FromSeconds(5));

        Assert.AreEqual(0, vm.LoadedCount, "Initial latest must not publish counts before ACK.");
        Assert.AreEqual(0L, vm.LastDatabaseCursor, "Initial latest must not advance the cursor before ACK.");
        Assert.AreEqual(0, vm.LoadedItemsSnapshot().Count);

        initialAck.TrySetResult(LogProjectionResult.Applied);
        await startTask;

        Assert.AreEqual(10, vm.LoadedCount);
        Assert.AreEqual(10L, vm.LastDatabaseCursor);
        Assert.AreEqual(10, vm.LoadedItemsSnapshot().Count);
        Assert.AreEqual(0, vm.Items.Count);

        for (var id = 11; id <= 15; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        var refresh = vm.RefreshLogsAsync();
        await refreshStarted.Task.WaitAsync(TimeSpan.FromSeconds(5));

        Assert.AreEqual(10, vm.LoadedCount);
        Assert.AreEqual(10L, vm.LastDatabaseCursor);
        Assert.AreEqual(10, vm.LoadedItemsSnapshot().Count);

        refreshAck.TrySetResult(LogProjectionResult.Applied);
        await refresh;

        Assert.AreEqual(15, vm.LoadedCount);
        Assert.AreEqual(15L, vm.LastDatabaseCursor);
        Assert.AreEqual(15, vm.LoadedItemsSnapshot().Count);
        Assert.AreEqual(0, vm.Items.Count);
        Assert.IsTrue(publications.All(publication => !publication.Live));
    }

    [TestMethod]
    public async Task AttachedDocument_HeldThenFollowResume_CatchesUpWithoutEarlyCommit()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        var liveMode = LogProjectionResult.Held;
        var publications = new List<LogDocumentPublication>();
        vm.AttachDocumentPublisher((publication, _) =>
        {
            publications.Add(publication);
            return Task.FromResult(publication.Live ? liveMode : LogProjectionResult.Applied);
        });

        await vm.StartTrackingAsync();
        for (var id = 11; id <= 15; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        await vm.PollOnceAsync();

        Assert.AreEqual(10, vm.LoadedCount);
        Assert.AreEqual(10L, vm.LastDatabaseCursor);
        Assert.AreEqual(10, vm.LoadedItemsSnapshot().Count);
        Assert.AreEqual(5, vm.PendingLogCount);
        Assert.IsTrue(publications.Any(publication => publication.Live));

        liveMode = LogProjectionResult.Applied;
        await vm.ResumeAsync();

        Assert.AreEqual(15, vm.LoadedCount);
        Assert.AreEqual(15L, vm.LastDatabaseCursor);
        Assert.AreEqual(15, vm.LoadedItemsSnapshot().Count);
        Assert.AreEqual(0, vm.PendingLogCount);
        Assert.AreEqual(0, vm.Items.Count);
    }

    [TestMethod]
    public async Task AttachedDocument_GenerationBumpDuringAck_OldAckStillLinearizes()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        var publications = new List<LogDocumentPublication>();
        var liveStarted = new TaskCompletionSource<object?>(TaskCreationOptions.RunContinuationsAsynchronously);
        var liveAck = new TaskCompletionSource<LogProjectionResult>(TaskCreationOptions.RunContinuationsAsynchronously);
        vm.AttachDocumentPublisher((publication, _) =>
        {
            publications.Add(publication);
            if (publication.Live)
            {
                liveStarted.TrySetResult(null);
                return liveAck.Task;
            }

            return Task.FromResult(LogProjectionResult.Applied);
        });

        await vm.StartTrackingAsync();
        for (var id = 11; id <= 15; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        var poll = vm.PollOnceAsync();
        await liveStarted.Task.WaitAsync(TimeSpan.FromSeconds(5));

        // 新代次在旧 ACK 之前排队；旧 ACK 成功后仍必须线性化显示/游标。
        var language = vm.RefreshLanguageAsync("zh-CN");
        await Task.Delay(20);
        liveAck.TrySetResult(LogProjectionResult.Applied);
        await poll;
        await language;

        Assert.AreEqual(15, vm.LoadedCount);
        Assert.AreEqual(15L, vm.LastDatabaseCursor);
        Assert.AreEqual(15, vm.LoadedItemsSnapshot().Count);
        var livePublication = publications.Single(publication => publication.Live);
        var languagePublication = publications.Single(
            publication => !publication.Live && publication.Language == "zh-CN");
        Assert.IsTrue(languagePublication.Generation > livePublication.Generation);
        Assert.AreEqual("zh-CN", vm.PublishedLanguage);
        Assert.AreEqual(0, vm.Items.Count);
    }

    [TestMethod]
    public async Task DeleteDocumentRowsAsync_CapturesConfirmedPositiveIdsBeforeAwait()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        vm.AttachDocumentPublisher((_, _) => Task.FromResult(LogProjectionResult.Applied));
        await vm.StartTrackingAsync();

        var confirmed = new List<long> { 3, 3, 4, -1, 0 };
        var deleteTask = vm.DeleteDocumentRowsAsync(confirmed);
        confirmed[0] = 9;
        confirmed.Add(8);

        await deleteTask;

        var remaining = core.GetDatabaseIds();
        CollectionAssert.DoesNotContain(remaining, 3L);
        CollectionAssert.DoesNotContain(remaining, 4L);
        CollectionAssert.Contains(remaining, 8L);
        CollectionAssert.Contains(remaining, 9L);
        Assert.AreEqual(8, vm.LoadedCount);
        Assert.AreEqual(8, vm.LoadedItemsSnapshot().Count);
        CollectionAssert.DoesNotContain(vm.LoadedItemsSnapshot().Select(row => row.Id).ToArray(), 3L);
        CollectionAssert.DoesNotContain(vm.LoadedItemsSnapshot().Select(row => row.Id).ToArray(), 4L);
        Assert.AreEqual(0, vm.Items.Count);
    }

    [TestMethod]
    public void DispatcherQueue_WhenQueueIsUnavailable_ThrowsWithoutRunningAction()
    {
        var ran = false;

        Assert.ThrowsExactly<InvalidOperationException>(() =>
        {
            var dispatcher = new DispatcherQueueLogsUiDispatcher(() => null);
            _ = dispatcher.InvokeAsync(() => ran = true);
        });

        Assert.IsFalse(ran);
    }

    [TestMethod]
    public async Task NewRows_WhenFollowingDisabled_IncrementPendingUntilScrollToBottom()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        vm.AutoScroll = false;
        for (var id = 11; id <= 15; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        await vm.PollOnceAsync();

        // 浏览/不跟随时不改变已发布窗口，只累计行数。
        Assert.AreEqual(10, vm.Items.Count);
        Assert.AreEqual(5, vm.PendingLogCount);
        Assert.AreEqual(10L, vm.LastDatabaseCursor);

        vm.AutoScroll = true;
        vm.ScrollToBottom();
        await vm.ResumeAsync();

        Assert.AreEqual(15, vm.Items.Count);
        Assert.AreEqual(0, vm.PendingLogCount);
    }

    [TestMethod]
    public async Task ConcurrentRefreshAndLanguage_LanguageRangeRereadWins()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 3; id++)
        {
            core.AddRow(Row(id, id * 1000, $"english {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        var started = new TaskCompletionSource<object?>(TaskCreationOptions.RunContinuationsAsynchronously);
        var gate = new TaskCompletionSource<object?>(TaskCreationOptions.RunContinuationsAsynchronously);
        core.LatestInterceptor = async (rows, _, _) =>
        {
            started.TrySetResult(null);
            await gate.Task;
            return rows.Select(row => CloneWithMessage(row, $"en-old-{row.Id}")).ToList();
        };
        core.AfterInterceptor = (rows, language, _) => Task.FromResult(
            rows.Select(row => CloneWithMessage(
                row,
                language == "zh-CN" ? $"zh-new-{row.Id}" : $"en-{row.Id}")).ToList());

        // 英文刷新先发出并阻塞；语言切换推进 generation 并重读当前 ID 区间。
        var refresh = vm.RefreshLogsAsync();
        await started.Task.WaitAsync(TimeSpan.FromSeconds(5));
        var language = vm.RefreshLanguageAsync("zh-CN");
        gate.TrySetResult(null);

        await refresh;
        await language;

        Assert.AreEqual(3, vm.Items.Count);
        Assert.IsTrue(vm.Items.All(row => row.Message.StartsWith("zh-new-", StringComparison.Ordinal)));
        Assert.AreEqual("zh-CN", core.AfterCalls.Last().Language);
    }

    [TestMethod]
    public async Task ExplicitLanguage_ABAWhileBInFlight_LatestAInvalidatesB()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 3; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        var bStarted = new TaskCompletionSource<object?>(TaskCreationOptions.RunContinuationsAsynchronously);
        var releaseB = new TaskCompletionSource<object?>(TaskCreationOptions.RunContinuationsAsynchronously);
        core.AfterInterceptor = async (rows, language, _) =>
        {
            if (language == "zh-CN")
            {
                bStarted.TrySetResult(null);
                await releaseB.Task;
                return rows.Select(row => CloneWithMessage(row, $"zh-{row.Id}")).ToList();
            }

            return rows.Select(row => CloneWithMessage(row, $"en-{row.Id}")).ToList();
        };

        var bTask = vm.RefreshLanguageAsync("zh-CN");
        await bStarted.Task.WaitAsync(TimeSpan.FromSeconds(10));
        var aTask = vm.RefreshLanguageAsync("en-US");
        releaseB.TrySetResult(null);

        await bTask;
        await aTask;

        Assert.AreEqual("en-US", vm.CurrentLanguage);
        Assert.IsTrue(vm.Items.All(row => row.Message.StartsWith("en-", StringComparison.Ordinal)));
        Assert.IsFalse(vm.Items.Any(row => row.Message.StartsWith("zh-", StringComparison.Ordinal)));
    }

    [TestMethod]
    public async Task LanguageSwitch_RereadsCoveredIdRange_AndDoesNotJumpToLatest()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 3; id++)
        {
            core.AddRow(Row(id, id * 1000, $"english {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();
        var latestCallsBefore = core.LatestCalls.Count;

        core.AfterInterceptor = (rows, language, _) => Task.FromResult(
            rows.Select(row => CloneWithMessage(
                row,
                language == "zh-CN" ? $"zh-new-{row.Id}" : $"en-{row.Id}")).ToList());

        await vm.RefreshLanguageAsync("zh-Hans");

        Assert.AreEqual(3, vm.Items.Count);
        Assert.AreEqual(3, vm.LoadedCount);
        Assert.AreEqual(3L, vm.LastDatabaseCursor, "Language reread must not move the live cursor.");
        Assert.IsTrue(vm.Items.All(row => row.Message.StartsWith("zh-new-", StringComparison.Ordinal)));
        Assert.AreEqual(latestCallsBefore, core.LatestCalls.Count, "Language reread must not query latest.");
        Assert.AreEqual("zh-CN", core.AfterCalls.Last().Language);
    }

    [TestMethod]
    public async Task LanguageReload_WithReorderedTimestamps_PublishesNoDuplicateRows()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 3; id++)
        {
            core.AddRow(Row(id, id * 1000, $"english {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();
        var actions = new List<NotifyCollectionChangedAction>();
        vm.Items.CollectionChanged += (_, e) => actions.Add(e.Action);

        core.AfterInterceptor = (rows, language, _) => Task.FromResult(
            rows.Select(row => CloneWithMessage(
                row,
                language == "zh-CN" ? $"zh-{row.Id}" : row.Message))
                .Select(row =>
                {
                    row.Time_Unix = (4 - row.Id) * 1000;
                    return row;
                })
                .ToList());

        await vm.RefreshLanguageAsync("zh-CN");

        CollectionAssert.AreEqual(new long[] { 3, 2, 1 }, ItemIds(vm));
        Assert.AreEqual(3, vm.Items.Count);
        Assert.AreEqual(3, vm.Items.Select(row => row.Id).Distinct().Count());
        Assert.IsFalse(actions.Contains(NotifyCollectionChangedAction.Reset));
        Assert.AreEqual(3L, vm.LastDatabaseCursor);
    }

    [TestMethod]
    public async Task LanguageReload_WhenCoveredRangeIsEmpty_PublishesEmptyWindowWithoutMovingCursor()
    {
        var core = new FakeCoreHostService();
        core.AddRow(Row(1, 1000, "old english"));
        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();
        Assert.AreEqual(1, vm.Items.Count);

        core.AfterInterceptor = (_, _, _) => Task.FromResult(new List<LogRow>());
        await vm.RefreshLanguageAsync("zh-CN");

        Assert.AreEqual(0, vm.Items.Count);
        Assert.AreEqual(0, vm.LoadedCount);
        Assert.AreEqual(1L, vm.LastDatabaseCursor, "Reread failure/deletion must not jump the cursor.");
    }

    [TestMethod]
    public async Task LoadOlderLogs_PrependsOldestRowsInAscendingOrder()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 800; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        // 初始 latest 只拿最新 500 行，窗口头应该在 301。
        Assert.AreEqual(500, vm.Items.Count);
        Assert.AreEqual(301L, vm.Items[0].Id);

        await vm.LoadOlderLogsAsync();

        Assert.AreEqual(800, vm.Items.Count);
        CollectionAssert.AreEqual(Enumerable.Range(1, 800).Select(i => (long)i).ToArray(), ItemIds(vm));
        Assert.AreEqual(1L, vm.Items[0].Id);
        Assert.AreEqual(800L, vm.Items[^1].Id);
    }

    [TestMethod]
    public async Task StartTracking_WithOldIdForwardTimestamp_RecoversEveryIdAfterLoadOlder()
    {
        var core = new FakeCoreHostService();
        // 时钟前跳的旧行：id 1 的时间最新。旧实现按时间选 latest 会把它放进最新页，
        // 边界行随之变成 id 502；随后 FirstDatabaseId=1 使 id 2..501 既不在 tail 范围，
        // 也无法被 before-id 读到（旧 before-id 同样按时间选页）。
        core.AddRow(Row(1, 9_000_000, "clock jumped forward"));
        for (var id = 2; id <= 1000; id++)
        {
            core.AddRow(Row(id, id * 1000L, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        // 新合同：latest 取 ID 最大的 500 条（501..1000），id 1 属于更早的 ID 块。
        Assert.AreEqual(500, vm.LoadedCount);
        Assert.AreEqual(1000L, vm.LastDatabaseCursor);
        Assert.IsFalse(ItemIds(vm).Contains(1L), "时间最新但 ID 最旧的行不能占据 latest 页的边界");

        await vm.LoadOlderLogsAsync();

        Assert.AreEqual(1000, vm.LoadedCount);
        // 显示仍按时间：id 1 时间最新，排在最后；其余按 ID（此 fixture 中等同时间）升序。
        var expected = Enumerable.Range(2, 999).Select(i => (long)i).Append(1L).ToArray();
        CollectionAssert.AreEqual(expected, ItemIds(vm));
    }

    [TestMethod]
    public async Task ClearView_KeepsHighWater_AndDoesNotRehydrateHistory()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 100; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();
        Assert.AreEqual(100L, vm.LastDatabaseCursor);

        await vm.ClearViewAsync();

        Assert.AreEqual(0, vm.Items.Count);
        Assert.AreEqual(0, vm.LoadedCount);
        Assert.AreEqual(100L, vm.LastDatabaseCursor, "ClearView must preserve the current high-water mark.");

        for (var id = 101; id <= 105; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        await vm.PollOnceAsync();

        CollectionAssert.AreEqual(new long[] { 101, 102, 103, 104, 105 }, ItemIds(vm));
    }

    [TestMethod]
    public async Task ClearView_BeforeAnyLoad_PrimesBaselineInsteadOfRehydratingHistory()
    {
        var core = new FakeCoreHostService();
        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();
        Assert.AreEqual(0, vm.Items.Count);

        await vm.ClearViewAsync();
        Assert.AreEqual(0, vm.Items.Count);

        for (var id = 11; id <= 12; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        await vm.PollOnceAsync();

        CollectionAssert.AreEqual(new long[] { 11, 12 }, ItemIds(vm));
    }

    [TestMethod]
    public async Task DeleteSelected_RemovesFromLoadedState_AndRefilterCannotResurrect()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        vm.SelectedLogIds.Add(3);
        vm.SelectedLogIds.Add(4);
        await vm.DeleteSelectedAsync();

        CollectionAssert.AreEqual(
            new long[] { 1, 2, 5, 6, 7, 8, 9, 10 },
            ItemIds(vm));
        Assert.AreEqual(8, vm.LoadedCount);
        Assert.AreEqual(0, vm.SelectedLogIds.Count);
        CollectionAssert.DoesNotContain(core.GetDatabaseIds(), 3L);
        CollectionAssert.DoesNotContain(core.GetDatabaseIds(), 4L);

        vm.FilterText = "";
        await vm.ApplyFiltersNowAsync();
        CollectionAssert.AreEqual(
            new long[] { 1, 2, 5, 6, 7, 8, 9, 10 },
            ItemIds(vm));
    }

    [TestMethod]
    public async Task DeleteAll_ClearsWindow_AndOldRowsDoNotResurrect()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 10; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        await vm.DeleteAllAsync();

        Assert.AreEqual(0, vm.Items.Count);
        Assert.AreEqual(0, vm.LoadedCount);
        Assert.AreEqual(0L, vm.LastDatabaseCursor);

        core.AddRow(Row(11, 11_000, "row 11"));
        core.AddRow(Row(12, 12_000, "row 12"));
        await vm.PollOnceAsync();

        CollectionAssert.AreEqual(new long[] { 11, 12 }, ItemIds(vm));
    }

    [TestMethod]
    public async Task SearchFilter_RefiltersLoadedWindow_WithoutRequeryingDatabase()
    {
        var core = new FakeCoreHostService();
        core.AddRow(Row(1, 1000, "alpha"));
        core.AddRow(Row(2, 2000, "Needle in message"));
        core.AddRow(Row(3, 3000, "beta"));
        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();
        var queryCount = core.LatestCalls.Count;

        vm.FilterText = "NEEDLE";
        await vm.ApplyFiltersNowAsync();

        CollectionAssert.AreEqual(new long[] { 2 }, ItemIds(vm));
        Assert.AreEqual(1, vm.VisibleCount);
        Assert.AreEqual(3, vm.LoadedCount);
        Assert.AreEqual(queryCount, core.LatestCalls.Count, "Search filters the loaded window; it must not re-query.");

        vm.FilterText = null;
        await vm.ApplyFiltersNowAsync();
        CollectionAssert.AreEqual(new long[] { 1, 2, 3 }, ItemIds(vm));
    }

    [TestMethod]
    public async Task SearchWhileDocumentAckIsPending_SendsOnlyLatestWaitingFilter()
    {
        var core = new FakeCoreHostService();
        core.AddRow(Row(1, 1000, "alpha"));
        core.AddRow(Row(2, 2000, "beta"));
        core.AddRow(Row(3, 3000, "gamma"));
        using var vm = CreateViewModel(core);
        var firstStarted = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var releaseFirst = new TaskCompletionSource<LogProjectionResult>(TaskCreationOptions.RunContinuationsAsynchronously);
        var sent = new List<long[]>();
        vm.AttachDocumentPublisher((publication, _) =>
        {
            sent.Add(publication.Target.Select(row => row.Id).ToArray());
            if (sent.Count == 2)
            {
                firstStarted.TrySetResult();
                return releaseFirst.Task;
            }

            return Task.FromResult(LogProjectionResult.Applied);
        });
        await vm.StartTrackingAsync();

        vm.FilterText = "alpha";
        try
        {
            await firstStarted.Task.WaitAsync(TimeSpan.FromSeconds(5));
            vm.FilterText = "beta";
            vm.FilterText = "gamma";
            vm.FilterText = "";
            Assert.AreEqual(2, sent.Count, "No second document publish while the first waits for ACK.");
            Assert.AreEqual(3, vm.VisibleCount, "Do not advance the snapshot before the browser ACK.");
        }
        finally
        {
            releaseFirst.TrySetResult(LogProjectionResult.Applied);
        }

        await vm.ApplyFiltersNowAsync().WaitAsync(TimeSpan.FromSeconds(5));
        Assert.HasCount(3, sent);
        CollectionAssert.AreEqual(new long[] { 1 }, sent[1]);
        CollectionAssert.AreEqual(new long[] { 1, 2, 3 }, sent[2]);
        Assert.AreEqual(3, vm.VisibleCount);
        Assert.HasCount(1, core.LatestCalls, "Search must not query the database.");
    }

    [TestMethod]
    public async Task SearchSupersededDuringPreparation_IsNotSentToTheDocument()
    {
        var core = new FakeCoreHostService();
        core.AddRow(Row(1, 1000, "alpha"));
        core.AddRow(Row(2, 2000, "beta"));
        using var vm = CreateViewModel(core);
        var preparationStarted = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var continuePreparation = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var attempted = 0;
        var applied = new List<long[]>();
        vm.AttachDocumentPublisher(async (publication, _) =>
        {
            if (++attempted == 2)
            {
                preparationStarted.TrySetResult();
                await continuePreparation.Task;
            }

            // The production page makes this same check after formatting and before posting.
            if (!vm.IsCurrentPublication(publication))
            {
                return LogProjectionResult.Unavailable;
            }

            applied.Add(publication.Target.Select(row => row.Id).ToArray());
            return LogProjectionResult.Applied;
        });
        await vm.StartTrackingAsync();

        vm.FilterText = "alpha";
        try
        {
            await preparationStarted.Task.WaitAsync(TimeSpan.FromSeconds(5));
            vm.FilterText = "beta";
        }
        finally
        {
            continuePreparation.TrySetResult();
        }

        await vm.ApplyFiltersNowAsync().WaitAsync(TimeSpan.FromSeconds(5));
        Assert.HasCount(2, applied);
        CollectionAssert.AreEqual(new long[] { 2 }, applied[1]);
        Assert.AreEqual(2L, vm.LoadedItemsSnapshot().Single().Id);
    }

    [TestMethod]
    public async Task Cap_BoundsLoadedWindow_ButCursorStillAdvances()
    {
        var core = new FakeCoreHostService();
        for (var id = 1; id <= 80; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        using var vm = CreateViewModel(core, capacity: 50);
        await vm.StartTrackingAsync();

        Assert.AreEqual(50, vm.Items.Count);
        Assert.AreEqual(31L, vm.Items[0].Id);
        Assert.AreEqual(80L, vm.Items[^1].Id);
        Assert.AreEqual(50, vm.LoadedCount);

        for (var id = 81; id <= 90; id++)
        {
            core.AddRow(Row(id, id * 1000, $"row {id}"));
        }

        await vm.PollOnceAsync();

        Assert.AreEqual(50, vm.Items.Count);
        Assert.AreEqual(41L, vm.Items[0].Id);
        Assert.AreEqual(90L, vm.Items[^1].Id);
        Assert.AreEqual(90L, vm.LastDatabaseCursor);
    }

    [TestMethod]
    public async Task GetSourceStatsFromItems_CountsLoadedWindow()
    {
        var core = new FakeCoreHostService();
        core.AddRow(Row(1, 1000, "one", component: "Core", category: "Init"));
        core.AddRow(Row(2, 2000, "two", component: "Core", category: "Sync"));
        core.AddRow(Row(3, 3000, "three", component: "Shell", category: "Sync"));
        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        var stats = vm.GetSourceStatsFromItems();

        Assert.AreEqual(2L, stats.Components["Core"]);
        Assert.AreEqual(1L, stats.Components["Shell"]);
        Assert.AreEqual(2L, stats.Categories["Sync"]);
        Assert.AreEqual(1L, stats.Categories["Init"]);
    }

    [TestMethod]
    public void NormalizeLanguageTag_NormalizesEnglishAndChineseFallbacks()
    {
        Assert.AreEqual("en-US", LogsViewModel.NormalizeLanguageTag("en"));
        Assert.AreEqual("en-US", LogsViewModel.NormalizeLanguageTag("en-GB"));
        Assert.AreEqual("zh-CN", LogsViewModel.NormalizeLanguageTag("zh"));
        Assert.AreEqual("zh-CN", LogsViewModel.NormalizeLanguageTag("zh-Hans"));
        Assert.AreEqual("zh-CN", LogsViewModel.NormalizeLanguageTag("zh-TW"));
        Assert.AreEqual("fr-FR", LogsViewModel.NormalizeLanguageTag("fr-FR"));
        Assert.AreEqual("en-US", LogsViewModel.NormalizeLanguageTag(null));
    }

    [TestMethod]
    public void SelectStashMessage_IsBilingual_AndFallsBackToMessage()
    {
        var entry = new LogEntry
        {
            Message = "fallback",
            MessageEn = "english",
            MessageZhCn = "中文"
        };

        Assert.AreEqual("english", LogsViewModel.SelectStashMessage(entry, "en-US"));
        Assert.AreEqual("中文", LogsViewModel.SelectStashMessage(entry, "zh-CN"));

        var fallbackEntry = new LogEntry { Message = "fallback only" };
        Assert.AreEqual("fallback only", LogsViewModel.SelectStashMessage(fallbackEntry, "zh-CN"));
        Assert.AreEqual("fallback only", LogsViewModel.SelectStashMessage(fallbackEntry, "en-US"));
    }

    [TestMethod]
    public async Task ExportCsvContent_UsesLocalizedMessage_AndIncludesComponent()
    {
        var core = new FakeCoreHostService();
        var row = Row(7, 7000, "本地化消息", component: "Shell", category: "Export");
        core.AddRow(row);
        using var vm = CreateViewModel(core);
        await vm.StartTrackingAsync();

        var csv = LogsViewModel.BuildCsvContent(vm.Items);

        StringAssert.Contains(csv, "id,time,level,component,category,message,exception");
        StringAssert.Contains(csv, "Shell");
        StringAssert.Contains(csv, "本地化消息");
    }

    private static LogRow CloneWithMessage(LogRow row, string message)
    {
        return new LogRow
        {
            Id = row.Id,
            Time_Unix = row.Time_Unix,
            Level = row.Level,
            Component = row.Component,
            Category = row.Category,
            Message = message,
            Exception = row.Exception,
            Props_Json = row.Props_Json
        };
    }

    /// <summary>测试用可门控 UI 调度器：先放行 StartTracking，再逐次执行排队的发表回调。</summary>
    private sealed class GatedLogsUiDispatcher : ILogsUiDispatcher
    {
        private readonly object _sync = new();
        private readonly Queue<(Action Action, TaskCompletionSource<object?> Completion)> _pending = new();
        private TaskCompletionSource<object?> _enqueued =
            new(TaskCreationOptions.RunContinuationsAsynchronously);
        private volatile bool _gated;

        public bool Gated
        {
            get => _gated;
            set => _gated = value;
        }

        public Task InvokeAsync(Action action) => Dispatch(action);

        public Task InvokeLowPriorityAsync(Action action) => Dispatch(action);

        public async Task WaitForNextAsync()
        {
            Task signal;
            lock (_sync)
            {
                signal = _enqueued.Task;
            }

            await signal.ConfigureAwait(false);
        }

        public bool RunNext()
        {
            (Action Action, TaskCompletionSource<object?> Completion) item;
            lock (_sync)
            {
                if (_pending.Count == 0)
                {
                    return false;
                }

                item = _pending.Dequeue();
                if (_pending.Count == 0)
                {
                    _enqueued = new TaskCompletionSource<object?>(
                        TaskCreationOptions.RunContinuationsAsynchronously);
                }
            }

            try
            {
                item.Action();
                item.Completion.TrySetResult(null);
            }
            catch (Exception ex)
            {
                item.Completion.TrySetException(ex);
            }

            return true;
        }

        private Task Dispatch(Action action)
        {
            if (!_gated)
            {
                action();
                return Task.CompletedTask;
            }

            var completion = new TaskCompletionSource<object?>(
                TaskCreationOptions.RunContinuationsAsynchronously);
            lock (_sync)
            {
                _pending.Enqueue((action, completion));
                _enqueued.TrySetResult(null);
            }

            return completion.Task;
        }
    }

    private sealed class FakeCoreHostService : ICoreHostService
    {
        private readonly object _sync = new();
        private readonly List<LogRow> _database = new();
        private long _nextId = 1;
        private CoreState _state = CoreState.Ready;

        public event Action<CoreState>? StateChanged;

        public List<(string? Like, string? Language)> LatestCalls { get; } = new();
        public List<(long AfterId, string? Like, string? Language)> AfterCalls { get; } = new();

        public Func<List<LogRow>, string?, int, Task<List<LogRow>>>? LatestInterceptor
        {
            get; set;
        }

        public Func<List<LogRow>, string?, int, Task<List<LogRow>>>? AfterInterceptor
        {
            get; set;
        }

        public CoreState State => _state;

        public string? LastError => null;

        public CoreDiagnostics Diagnostics => new();

        public void AddRow(LogRow row)
        {
            lock (_sync)
            {
                _database.Add(row);
                if (row.Id >= _nextId)
                {
                    _nextId = row.Id + 1;
                }
            }
        }

        public long[] GetDatabaseIds()
        {
            lock (_sync)
            {
                return _database.Select(row => row.Id).OrderBy(id => id).ToArray();
            }
        }

        public void SetState(CoreState state)
        {
            _state = state;
            StateChanged?.Invoke(state);
        }

        public Task InitializeAsync(CancellationToken ct = default) => Task.CompletedTask;

        public Task ShutdownAsync(CancellationToken ct = default) => Task.CompletedTask;

        public Task<IngestAck> IngestLocalCopy(string snapshotJson)
            => Task.FromResult(IngestAck.Reject(CoreErrorCodes.CoreShuttingDown, "log page test double"));

        public string GetDiagnosticsText() => string.Empty;

        public Task<HistoryPage> ListHistoryAsync(HistoryQuery query) => Task.FromResult(new HistoryPage());

        public Task<List<PeerMetaPayload>> ListPeersAsync() => Task.FromResult(new List<PeerMetaPayload>());

        public Task SetPeerPolicyAsync(string peerId, bool? shareTo, bool? acceptFrom) => Task.CompletedTask;

        public Task ClearPeerFingerprintAsync(string peerId) => Task.CompletedTask;

        public Task ClearLocalCertAsync() => Task.CompletedTask;

        public bool TryGetPendingPeerPolicy(string peerId, out bool? shareTo, out bool? acceptFrom)
        {
            shareTo = null;
            acceptFrom = null;
            return false;
        }

        public long PeerPolicyMutationVersion => 0;

        public Task DeleteItemLocalAsync(string itemId) => Task.CompletedTask;

        public Task DeleteItemGlobalAsync(string itemId) => Task.CompletedTask;

        public Task<long> WriteLogAsync(
            int level,
            string component,
            string category,
            string messageEn,
            string? messageZhCn = null,
            string? exception = null,
            string? propsJson = null,
            long tsUtc = 0)
        {
            lock (_sync)
            {
                var id = _nextId++;
                _database.Add(new LogRow
                {
                    Id = id,
                    Time_Unix = tsUtc == 0 ? DateTimeOffset.UtcNow.ToUnixTimeMilliseconds() : tsUtc,
                    Level = level,
                    Component = component,
                    Category = category,
                    Message = messageEn,
                    Exception = exception,
                    Props_Json = propsJson
                });
                return Task.FromResult(id);
            }
        }

        public Task<List<LogRow>> QueryLogsLatestAsync(int levelMin, string? like, int limit, string? lang = null)
        {
            List<LogRow> snapshot;
            lock (_sync)
            {
                LatestCalls.Add((like, lang));
                // 与核心合同一致：按 ID 递减选最新写入的一页（时间戳可能乱序），
                // 视图侧仍按 (时间, ID) 排序显示。
                snapshot = _database
                    .Where(row => row.Level >= levelMin)
                    .OrderByDescending(row => row.Id)
                    .Take(limit)
                    .ToList();
            }

            return LatestInterceptor is { } interceptor
                ? interceptor(snapshot, lang, limit)
                : Task.FromResult(snapshot);
        }

        public Task<List<LogRow>> QueryLogsAfterIdAsync(long afterId, int levelMin, string? like, int limit, string? lang = null)
        {
            List<LogRow> rows;
            lock (_sync)
            {
                AfterCalls.Add((afterId, like, lang));
                // 与核心 after-id 契约一致：先按 ID 选最旧/最小的 limit 条，再返回（核心将
                // ORDER BY id ASC；视图侧仍按时间/id 做显示排序，不依赖返回顺序）。
                rows = _database
                    .Where(row => row.Id > afterId && row.Level >= levelMin)
                    .OrderBy(row => row.Id)
                    .Take(limit)
                    .ToList();
            }

            return AfterInterceptor is { } interceptor
                ? interceptor(rows, lang, limit)
                : Task.FromResult(rows);
        }

        public Task<List<LogRow>> QueryLogsBeforeIdAsync(long beforeId, int levelMin, string? like, int limit, string? lang = null)
        {
            lock (_sync)
            {
                var rows = _database
                    .Where(row => row.Id < beforeId && row.Level >= levelMin)
                    // 与核心合同一致：先按 ID 递减选中紧邻边界的连续块，再反转为 ID 升序。
                    .OrderByDescending(row => row.Id)
                    .Take(limit)
                    .ToList();
                rows.Reverse();
                return Task.FromResult(rows);
            }
        }

        public Task<List<LogRow>> QueryLogsRangeAsync(
            long startMs,
            long endMs,
            int levelMin,
            string? like,
            int limit,
            int offset,
            string? lang = null)
        {
            lock (_sync)
            {
                var rows = _database
                    .Where(row => row.Time_Unix >= startMs && row.Time_Unix <= endMs && row.Level >= levelMin)
                    .OrderByDescending(row => row.Time_Unix)
                    .ThenByDescending(row => row.Id)
                    .Skip(offset)
                    .Take(limit)
                    .ToList();
                return Task.FromResult(rows);
            }
        }

        public Task<long> DeleteLogsBeforeAsync(long cutoffMs)
        {
            lock (_sync)
            {
                var removed = _database.RemoveAll(row => row.Time_Unix < cutoffMs);
                return Task.FromResult((long)removed);
            }
        }

        public Task<long> DeleteLogsByIdsAsync(long[] ids)
        {
            var set = new HashSet<long>(ids);
            lock (_sync)
            {
                var removed = _database.RemoveAll(row => set.Contains(row.Id));
                return Task.FromResult((long)removed);
            }
        }

        public Task<LogStats> GetLogsStatsAsync()
        {
            lock (_sync)
            {
                return Task.FromResult(new LogStats { Count = _database.Count });
            }
        }

        public Task<SourceStats> GetLogsSourceStatsAsync()
        {
            var stats = new SourceStats();
            lock (_sync)
            {
                foreach (var row in _database)
                {
                    if (!string.IsNullOrEmpty(row.Component))
                    {
                        stats.Components[row.Component] = stats.Components.TryGetValue(row.Component, out var componentCount)
                            ? componentCount + 1
                            : 1;
                    }

                    if (!string.IsNullOrEmpty(row.Category))
                    {
                        stats.Categories[row.Category] = stats.Categories.TryGetValue(row.Category, out var categoryCount)
                            ? categoryCount + 1
                            : 1;
                    }
                }
            }

            return Task.FromResult(stats);
        }

        public Task<bool> ClearLogsDbAsync()
        {
            lock (_sync)
            {
                _database.Clear();
            }

            return Task.FromResult(true);
        }

        public Task<CacheStatsResult> QueryCacheStatsAsync(long startTsMs = 0, long endTsMs = 0, int bucketSec = 10)
            => Task.FromResult(new CacheStatsResult());

        public Task<NetworkStatsResult> QueryNetStatsAsync(long startTsMs = 0, long endTsMs = 0, int bucketSec = 10)
            => Task.FromResult(new NetworkStatsResult());

        public Task<ActivityStatsResult> QueryActivityStatsAsync(long startTsMs = 0, long endTsMs = 0, int bucketSec = 60)
            => Task.FromResult(new ActivityStatsResult());

        public Task<bool> ClearCoreDbAsync() => Task.FromResult(true);

        public Task<bool> ClearCacheAsync() => Task.FromResult(true);

        public Task<BackupInfo> ExportBackupAsync(string destDir, bool includeContent)
            => Task.FromResult(new BackupInfo());

        public Task<RestoreBackupInfo> RestoreBackupAsync(string backupDir, CancellationToken ct = default)
            => Task.FromResult(new RestoreBackupInfo());
    }
}
