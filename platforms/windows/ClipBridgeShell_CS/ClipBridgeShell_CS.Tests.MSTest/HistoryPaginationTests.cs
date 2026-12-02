using System;
using System.Collections.Generic;
using System.Linq;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Threading;
using System.Threading.Tasks;
using ClipBridgeShell_CS.Collections;
using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Models.Events;
using ClipBridgeShell_CS.Interop;
using ClipBridgeShell_CS.Models;

namespace ClipBridgeShell_CS.Tests.MSTest;

/// <summary>
/// “加载更多”按 <c>before_seq</c>/<c>prev_seq</c> 向更旧翻页的 fake 化契约测试：
/// 不启动 WinUI、不加载真实 Core，只验证外壳的游标串联、终止条件与无重复。
/// 真 Core 的 keyset 语义由 Rust 侧测试覆盖（A4/A5）。
/// </summary>
[TestClass]
public sealed class HistoryPaginationTests
{
    [TestMethod]
    public async Task LoadMoreWalksOlderPagesThroughPrevSeqWithoutDuplicates()
    {
        // 25 条历史（history_id = 1..25）；Limit 被外壳夹在 20..50，所以每页 20 条 → 两页。
        // 浏览页倒序 = 新→旧。
        var core = new PagingCoreHost();
        core.AddRows(Enumerable.Range(1, 25).Select(id => (long)id).ToArray());
        var source = new HistoryIncrementalCollection(core);

        // 首拉：两个游标都不带，返回最新一页（倒序）。
        Assert.AreEqual(20, await source.LoadPageAsync(20, incremental: false));
        CollectionAssert.AreEqual(DescendingIds(25, 6), source.Select(item => item.ItemId).ToArray());
        Assert.IsTrue(source.HasMoreItems);
        Assert.IsNull(core.Queries[0].AfterSeq);
        Assert.IsNull(core.Queries[0].BeforeSeq);

        // 第 2 页：只带 before_seq = 上一页的 prev_seq(=6)，返回更旧的一页（倒序）。
        Assert.AreEqual(5, await source.LoadPageAsync(20, incremental: false));
        CollectionAssert.AreEqual(DescendingIds(25, 1), source.Select(item => item.ItemId).ToArray());
        Assert.IsFalse(source.HasMoreItems);
        Assert.AreEqual(6L, core.Queries[1].BeforeSeq ?? -1L);
        Assert.IsNull(core.Queries[1].AfterSeq, "浏览方向绝不能同时携带 after_seq。");

        // has_more=false 后彻底停止：不再向 Core 发请求，也不会重复条目。
        var callsBefore = core.Queries.Count;
        Assert.AreEqual(0, await source.LoadPageAsync(20, incremental: false));
        Assert.AreEqual(callsBefore, core.Queries.Count, "到底后不得再重复请求同一页。");
        CollectionAssert.AllItemsAreUnique(source.Select(item => item.ItemId).ToArray());
    }

    [TestMethod]
    public async Task RefreshDuringInFlightLoad_DiscardsStalePage_AndRaisesFirstPageLoadedOnce()
    {
        var core = new PagingCoreHost();
        core.AddRows(Enumerable.Range(1, 25).Select(id => (long)id).ToArray());
        var source = new HistoryIncrementalCollection(core);
        var firstPageLoaded = 0;
        source.FirstPageLoaded += (_, _) => firstPageLoaded++;

        // 第一次刷新的查询被闸门挡住，模拟“用户还在等结果时又改了筛选条件”。
        source.Refresh();
        var gate = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        core.NextQueryGate = gate;
        var staleLoad = source.LoadPageAsync(20, incremental: false);

        source.Refresh();
        var latestLoad = source.LoadPageAsync(20, incremental: false);

        Assert.AreEqual(20, await latestLoad, "最新一代必须正常加载");
        CollectionAssert.AreEqual(DescendingIds(25, 6), source.Select(item => item.ItemId).ToArray());
        Assert.AreEqual(1, firstPageLoaded, "只有最新一代的首屏完成才通知一次");

        // 旧查询现在才返回：代次已过期，必须丢弃，不能把旧筛选的结果插进新列表。
        gate.SetResult();
        Assert.AreEqual(0, await staleLoad, "过期代次返回 0，不得写入集合");
        CollectionAssert.AreEqual(DescendingIds(25, 6), source.Select(item => item.ItemId).ToArray());
        Assert.AreEqual(1, firstPageLoaded, "过期结果不触发首屏完成通知");
        Assert.AreEqual(2, core.Queries.Count);
    }

    [TestMethod]
    public async Task IncrementalRefreshUsesAfterSeqOnlyAndKeepsBrowseTerminationIndependent()
    {
        var core = new PagingCoreHost();
        core.AddRows(Enumerable.Range(1, 25).Select(id => (long)id).ToArray());
        var source = new HistoryIncrementalCollection(core);

        await source.LoadPageAsync(20, incremental: false);
        CollectionAssert.AreEqual(DescendingIds(25, 6), source.Select(item => item.ItemId).ToArray());

        // 期间 Core 侧新增两条历史（26、27）：增量刷新只带 after_seq=25，返回升序新页。
        core.AddRows(26, 27);
        Assert.AreEqual(2, await source.RefreshNewerAsync(20));
        Assert.AreEqual(25L, core.Queries[1].AfterSeq ?? -1L);
        Assert.IsNull(core.Queries[1].BeforeSeq, "增量方向绝不能同时携带 before_seq。");
        CollectionAssert.AreEqual(
            new[] { "h27", "h26" }.Concat(DescendingIds(25, 6)).ToArray(),
            source.Select(item => item.ItemId).ToArray(),
            "增量条目应按 CreatedTsMs 降序插到顶部。");

        // 增量刷新不改变“加载更多”方向是否到底：浏览游标仍从 6 继续前移。
        Assert.IsTrue(source.HasMoreItems);
        Assert.AreEqual(5, await source.LoadPageAsync(20, incremental: false));
        Assert.AreEqual(6L, core.Queries[2].BeforeSeq ?? -1L);
        Assert.IsFalse(source.HasMoreItems);
        CollectionAssert.AreEqual(
            new[] { "h27", "h26" }.Concat(DescendingIds(25, 1)).ToArray(),
            source.Select(item => item.ItemId).ToArray());
    }

    [TestMethod]
    public void HistoryWireNamesMapToAfterBeforeAndPrevSeq()
    {
        // 与 CoreHostService 的序列化选项一致：snake_case + null 省略（= 未指定）。
        var writeOptions = new JsonSerializerOptions
        {
            PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower,
            DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
        };

        var queryJson = JsonSerializer.Serialize(
            new HistoryQuery { Limit = 20, AfterSeq = null, BeforeSeq = 7 },
            writeOptions);
        StringAssert.Contains(queryJson, "\"before_seq\":7");
        Assert.IsFalse(queryJson.Contains("\"after_seq\""), "null 游标必须省略，等价于该方向未指定。");

        // prev_seq 恒存在（number|null）：null 表示该方向没有下一页，不能用“字段缺失”判断。
        var parseOptions = new JsonSerializerOptions
        {
            PropertyNameCaseInsensitive = true,
            NumberHandling = JsonNumberHandling.AllowReadingFromString,
        };
        var page = JsonSerializer.Deserialize<HistoryPage>(
            "{\"items\":[],\"next_seq\":9,\"prev_seq\":null,\"has_more\":true}",
            parseOptions)!;
        Assert.AreEqual(9L, page.NextSeq);
        Assert.IsNull(page.PrevSeq);
        Assert.IsTrue(page.HasMore);
    }

    /// <summary>按 history_id 降序生成 <c>h{id}</c> 序列（浏览页/列表的期望顺序）。</summary>
    private static string[] DescendingIds(int newest, int oldest)
        => Enumerable.Range(oldest, newest - oldest + 1)
            .Reverse()
            .Select(id => $"h{id}")
            .ToArray();

    /// <summary>
    /// 不加载真实 Core 的 <c>cb_list_history</c> 替身：按 A4/A5 的双向 keyset 语义返回
    /// <c>{items, next_seq, prev_seq, has_more}</c>，并记录每次请求的游标。
    /// </summary>
    private sealed class PagingCoreHost : ICoreHostService
    {
        private readonly object _sync = new();
        private readonly List<long> _historyIds = new();

        public List<HistoryQuery> Queries { get; } = new();

        public void AddRows(params long[] historyIds)
        {
            lock (_sync)
            {
                _historyIds.AddRange(historyIds);
            }
        }

        /// <summary>测试用闸门：设置后下一笔查询会先等待它，用于制造“在途查询 + 再次 Refresh”的竞态。</summary>
        public TaskCompletionSource? NextQueryGate
        {
            get;
            set;
        }

        public async Task<HistoryPage> ListHistoryAsync(HistoryQuery query)
        {
            TaskCompletionSource? gate;
            lock (_sync)
            {
                Queries.Add(query);
                gate = NextQueryGate;
                NextQueryGate = null;
            }

            if (gate is not null)
            {
                await gate.Task;
            }

            lock (_sync)
            {
                var limit = Math.Clamp(query.Limit, 1, 500);
                var ids = _historyIds.OrderBy(id => id).ToArray();
                var accountMax = ids.Length == 0 ? 0L : ids[^1];

                if (query.AfterSeq is { } after)
                {
                    // 增量方向：history_id > after 的升序页；prev_seq 恒为 null。
                    var newer = ids.Where(id => id > after).ToArray();
                    var pageIds = newer.Take(limit).ToArray();
                    return new HistoryPage
                    {
                        Items = pageIds.Select(Item).ToList(),
                        // 无新行时保持请求水位（与 A4 契约一致）。
                        NextSeq = pageIds.Length == 0 ? after : pageIds[^1],
                        PrevSeq = null,
                        HasMore = newer.Length > limit,
                    };
                }

                // 首拉 / 历史浏览：history_id < before 的倒序页（before 缺省 = 账号最新页）。
                var before = query.BeforeSeq ?? long.MaxValue;
                var older = ids.Where(id => id < before).OrderByDescending(id => id).ToArray();
                var page = older.Take(limit).ToArray();
                var hasMore = older.Length > limit;
                return new HistoryPage
                {
                    Items = page.Select(Item).ToList(),
                    // 首拉/浏览的 next_seq 是账号 MAX(history_id)，不会推低增量水位。
                    NextSeq = accountMax,
                    // 有更旧行时 prev_seq = 本页最小 history_id；否则 null（字段恒存在）。
                    PrevSeq = hasMore && page.Length > 0 ? page[^1] : null,
                    HasMore = hasMore,
                };
            }
        }

        private static ItemMetaPayload Item(long historyId) => new()
        {
            ItemId = $"h{historyId}",
            Kind = "text",
            CreatedTsMs = historyId * 1000,
        };

        // 其余成员与分页无关：保持无操作实现，避免任何 FFI / 文件系统访问。
        public CoreState State => CoreState.Ready;

        public string? LastError => null;

        public CoreDiagnostics Diagnostics => new();

        public event Action<CoreState>? StateChanged;

        public Task InitializeAsync(CancellationToken ct = default) => Task.CompletedTask;

        public Task ShutdownAsync(CancellationToken ct = default) => Task.CompletedTask;

        public Task<IngestAck> IngestLocalCopy(string snapshotJson)
            => Task.FromResult(IngestAck.Reject(CoreErrorCodes.CoreShuttingDown, "history pagination test double"));

        public string GetDiagnosticsText() => string.Empty;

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
            => Task.FromResult(0L);

        public Task<List<LogRow>> QueryLogsLatestAsync(int levelMin, string? like, int limit, string? lang = null)
            => Task.FromResult(new List<LogRow>());

        public Task<List<LogRow>> QueryLogsAfterIdAsync(long afterId, int levelMin, string? like, int limit, string? lang = null)
            => Task.FromResult(new List<LogRow>());

        public Task<List<LogRow>> QueryLogsBeforeIdAsync(long beforeId, int levelMin, string? like, int limit, string? lang = null)
            => Task.FromResult(new List<LogRow>());

        public Task<List<LogRow>> QueryLogsRangeAsync(
            long startMs,
            long endMs,
            int levelMin,
            string? like,
            int limit,
            int offset,
            string? lang = null)
            => Task.FromResult(new List<LogRow>());

        public Task<long> DeleteLogsBeforeAsync(long cutoffMs) => Task.FromResult(0L);

        public Task<long> DeleteLogsByIdsAsync(long[] ids) => Task.FromResult(0L);

        public Task<LogStats> GetLogsStatsAsync() => Task.FromResult(new LogStats());

        public Task<SourceStats> GetLogsSourceStatsAsync() => Task.FromResult(new SourceStats());

        public Task<bool> ClearLogsDbAsync() => Task.FromResult(true);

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
