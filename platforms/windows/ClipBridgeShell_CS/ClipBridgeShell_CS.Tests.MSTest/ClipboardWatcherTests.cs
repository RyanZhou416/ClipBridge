using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Models.Events;
using ClipBridgeShell_CS.Interop;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Services;
using Microsoft.Extensions.Logging;
using Microsoft.VisualStudio.TestTools.UnitTesting;

namespace ClipBridgeShell_CS.Tests.MSTest;

/// <summary>
/// ClipboardWatcher 的 headless 测试：不启动 WinUI、不读写真实系统剪贴板、不依赖 Rust/FFI。
/// 所有等待都用“条件 + 超时”轮询，不把固定的防抖窗口当作测试前提。
/// </summary>
[TestClass]
public class ClipboardWatcherTests
{
    private const int WaitTimeoutMs = 5000;

    [TestMethod]
    public async Task AThenB_RaisedBackToBack_ShouldIngestBothInOrderWithoutDebounceCollapse()
    {
        var clipboard = new FakeClipboardService();
        var core = new FakeCoreHostService();
        var watcher = CreateWatcher(clipboard, core);

        try
        {
            watcher.SetCaptureState(true);

            // 旧实现里第二个事件会取消第一个事件的 200ms 延迟，只剩 B 被采集。
            // 新实现必须立即排队两个快照，并按 A→B 的顺序串行交给 Core。
            clipboard.Raise(Snapshot("A", "fp-a"));
            clipboard.Raise(Snapshot("B", "fp-b"));

            await WaitUntilAsync(
                () => core.IngestedTexts.Count >= 2,
                "both A and B should reach Core without a fixed debounce window");
            CollectionAssert.AreEqual(new[] { "A", "B" }, core.IngestedTexts.ToArray());
        }
        finally
        {
            watcher.Shutdown();
        }
    }

    [TestMethod]
    public async Task ConsecutiveDuplicate_ShouldBeFilteredOnlyAfterSuccessfulCore()
    {
        var clipboard = new FakeClipboardService();
        var core = new FakeCoreHostService();
        var watcher = CreateWatcher(clipboard, core);

        try
        {
            watcher.SetCaptureState(true);

            clipboard.Raise(Snapshot("A", "fp-a"));
            clipboard.Raise(Snapshot("A", "fp-a"));
            clipboard.Raise(Snapshot("B", "fp-b"));

            await WaitUntilAsync(
                () => core.IngestedTexts.Contains("B"),
                "B should be ingested after the duplicate A");
            // FIFO 消费保证：如果重复的 A 被错误放行，它会出现在 B 之前。
            CollectionAssert.AreEqual(new[] { "A", "B" }, core.IngestedTexts.ToArray());
        }
        finally
        {
            watcher.Shutdown();
        }
    }

    [TestMethod]
    public async Task RejectedIngest_ShouldNotAdvanceDedup_AndSameSnapshotShouldRetry()
    {
        var clipboard = new FakeClipboardService();
        var core = new FakeCoreHostService
        {
            IngestImpl = index => Task.FromResult(index != 0),
        };
        var watcher = CreateWatcher(clipboard, core);

        try
        {
            watcher.SetCaptureState(true);

            clipboard.Raise(Snapshot("A", "fp-a"));
            clipboard.Raise(Snapshot("A", "fp-a"));
            clipboard.Raise(Snapshot("B", "fp-b"));

            await WaitUntilAsync(
                () => core.IngestedTexts.Contains("B"),
                "B should be ingested after the retried A");
            // 第一次 A 失败不得推进去重；同一个 A 应再次尝试（A,A,B）。
            CollectionAssert.AreEqual(new[] { "A", "A", "B" }, core.IngestedTexts.ToArray());
        }
        finally
        {
            watcher.Shutdown();
        }
    }

    [TestMethod]
    public async Task SelfWriteback_ShouldBeSuppressedAndNotAdvanceDedup()
    {
        var clipboard = new FakeClipboardService
        {
            LastWriteFingerprint = "fp-self",
        };
        var core = new FakeCoreHostService();
        var watcher = CreateWatcher(clipboard, core);

        try
        {
            watcher.SetCaptureState(true);

            clipboard.Raise(Snapshot("Self", "fp-self"));
            clipboard.Raise(Snapshot("A", "fp-a"));

            await WaitUntilAsync(
                () => core.IngestedTexts.Contains("A"),
                "A should be ingested after the suppressed self write");
            CollectionAssert.AreEqual(new[] { "A" }, core.IngestedTexts.ToArray());
        }
        finally
        {
            watcher.Shutdown();
        }
    }

    [TestMethod]
    public async Task DisableDuringInFlight_ThenReenable_ShouldDropStaleQueueWithoutOverlap()
    {
        var clipboard = new FakeClipboardService();
        var core = new FakeCoreHostService();
        var firstStarted = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var releaseFirst = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        core.IngestImpl = async index =>
        {
            if (index == 0)
            {
                firstStarted.TrySetResult();
                await releaseFirst.Task.ConfigureAwait(false);
            }

            return true;
        };
        var watcher = CreateWatcher(clipboard, core);

        try
        {
            watcher.SetCaptureState(true);
            clipboard.Raise(Snapshot("A", "fp-a"));
            await firstStarted.Task.WaitAsync(TimeSpan.FromSeconds(WaitTimeoutMs / 1000.0));

            // B 属于关闭前的旧会话，关闭时应被清空。
            clipboard.Raise(Snapshot("B", "fp-b"));
            watcher.SetCaptureState(false);

            // 旧 A 的 Core 调用仍在进行中就重新开启：不得出现重叠调用。
            watcher.SetCaptureState(true);
            // 旧 A 的成功结果不得推进去重，因此同一内容在新会话中应再次被接受。
            clipboard.Raise(Snapshot("A", "fp-a"));
            clipboard.Raise(Snapshot("C", "fp-c"));

            releaseFirst.TrySetResult();

            await WaitUntilAsync(
                () => core.IngestedTexts.Contains("C"),
                "C should be ingested after re-enabling capture");
            // 事件驱动的去重语义：第一次 A 已由 Core 确认落库（ITEM_META_ADDED），
            // 因此重新开启采集后同一内容 A 应被判重，而不是再次 ingest。
            CollectionAssert.AreEqual(new[] { "A", "C" }, core.IngestedTexts.ToArray());
            Assert.AreEqual(1, core.MaxConcurrentIngests, "Core ingest calls must stay serialized");
        }
        finally
        {
            releaseFirst.TrySetResult();
            watcher.Shutdown();
        }
    }

    [TestMethod]
    public async Task Shutdown_ShouldClearQueuedSnapshotsAndStopAcceptingEvents()
    {
        var clipboard = new FakeClipboardService();
        var core = new FakeCoreHostService();
        var firstStarted = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var releaseFirst = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        core.IngestImpl = async index =>
        {
            if (index == 0)
            {
                firstStarted.TrySetResult();
                await releaseFirst.Task.ConfigureAwait(false);
            }

            return true;
        };
        var watcher = CreateWatcher(clipboard, core);

        try
        {
            watcher.SetCaptureState(true);
            clipboard.Raise(Snapshot("A", "fp-a"));
            await firstStarted.Task.WaitAsync(TimeSpan.FromSeconds(WaitTimeoutMs / 1000.0));

            clipboard.Raise(Snapshot("B", "fp-b"));
            watcher.Shutdown();

            // 已开始的 A 允许完成；排队的 B 必须被丢弃，后续事件不再入队。
            releaseFirst.TrySetResult();
            await watcher.ConsumerCompletion.WaitAsync(TimeSpan.FromSeconds(WaitTimeoutMs / 1000.0));

            clipboard.Raise(Snapshot("C", "fp-c"));
            Assert.AreEqual(1, core.IngestedTexts.Count);
            CollectionAssert.AreEqual(new[] { "A" }, core.IngestedTexts.ToArray());
        }
        finally
        {
            releaseFirst.TrySetResult();
            watcher.Shutdown();
        }
    }

    [TestMethod]
    public async Task StaleContentChangedDelegate_FromBeforeReenable_ShouldBeIgnored()
    {
        var clipboard = new FakeClipboardService();
        var core = new FakeCoreHostService();
        var watcher = CreateWatcher(clipboard, core);

        try
        {
            watcher.SetCaptureState(true);
            var staleHandler = clipboard.CurrentHandler;
            Assert.IsNotNull(staleHandler);

            watcher.SetCaptureState(false);
            watcher.SetCaptureState(true);

            // 模拟服务端在取消订阅前已经捕获旧委托，并在重新开启后才投递。
            clipboard.RaiseTo(staleHandler!, Snapshot("Old", "fp-old"));
            clipboard.Raise(Snapshot("New", "fp-new"));

            await WaitUntilAsync(
                () => core.IngestedTexts.Contains("New"),
                "the current-session handler should still ingest after a stale delegate is ignored");
            CollectionAssert.AreEqual(new[] { "New" }, core.IngestedTexts.ToArray());
        }
        finally
        {
            watcher.Shutdown();
        }
    }

    [TestMethod]
    public async Task DisableAfterEpochCheck_BeforeCoreInvoke_ShouldNotStartCoreCall()
    {
        var clipboard = new FakeClipboardService();
        var core = new FakeCoreHostService();
        var stateEntered = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var releaseState = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        core.StateImpl = () =>
        {
            stateEntered.TrySetResult();
            releaseState.Task.GetAwaiter().GetResult();
            return CoreState.Ready;
        };
        var watcher = CreateWatcher(clipboard, core);

        try
        {
            watcher.SetCaptureState(true);
            clipboard.Raise(Snapshot("A", "fp-a"));
            await stateEntered.Task.WaitAsync(TimeSpan.FromSeconds(WaitTimeoutMs / 1000.0));

            // 消费循环已通过首次代次检查并卡在 State 查询中；此时关闭再开启。
            watcher.SetCaptureState(false);
            watcher.SetCaptureState(true);
            releaseState.TrySetResult();

            clipboard.Raise(Snapshot("B", "fp-b"));
            await WaitUntilAsync(
                () => core.IngestedTexts.Contains("B"),
                "B should be ingested after the stale pre-FFI snapshot is dropped");
            CollectionAssert.AreEqual(new[] { "B" }, core.IngestedTexts.ToArray());
        }
        finally
        {
            releaseState.TrySetResult();
            watcher.Shutdown();
        }
    }

    [TestMethod]
    public async Task QueueOverflow_ShouldRejectNewestAndLogExplicitDiagnostic()
    {
        var clipboard = new FakeClipboardService();
        var core = new FakeCoreHostService();
        var firstStarted = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var releaseFirst = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        core.IngestImpl = async index =>
        {
            if (index == 0)
            {
                firstStarted.TrySetResult();
                await releaseFirst.Task.ConfigureAwait(false);
            }

            return true;
        };
        var loggerFactory = new CapturingLoggerFactory();
        var watcher = CreateWatcher(clipboard, core, loggerFactory);

        try
        {
            watcher.SetCaptureState(true);
            clipboard.Raise(Snapshot("A0", "fp-0"));
            await firstStarted.Task.WaitAsync(TimeSpan.FromSeconds(WaitTimeoutMs / 1000.0));

            // A0 已经被消费循环取走并阻塞在 Core 中，随后把有界队列填满。
            for (var i = 1; i <= ClipboardWatcher.MaxQueuedSnapshots; i++)
            {
                clipboard.Raise(Snapshot($"Q{i}", $"fp-q{i}"));
            }

            // 队列已满：必须显式拒绝最新快照，不能覆盖任何已排队快照。
            clipboard.Raise(Snapshot("Rejected", "fp-rejected"));
            Assert.AreEqual(1, watcher.OverflowCount);

            var entries = loggerFactory.Snapshot();
            Assert.IsTrue(
                entries.Any(entry => entry.Level == LogLevel.Warning
                    && entry.Message.Contains("queue is full", StringComparison.OrdinalIgnoreCase)
                    && entry.Message.Contains(ClipboardWatcher.MaxQueuedSnapshots.ToString(), StringComparison.Ordinal)),
                "queue overflow must be logged explicitly with the capacity");

            releaseFirst.TrySetResult();

            var expectedCount = ClipboardWatcher.MaxQueuedSnapshots + 1;
            await WaitUntilAsync(
                () => core.IngestedTexts.Count >= expectedCount,
                "all accepted snapshots should be ingested after releasing the blocked Core call");

            var expectedTexts = new List<string> { "A0" };
            expectedTexts.AddRange(
                Enumerable.Range(1, ClipboardWatcher.MaxQueuedSnapshots).Select(i => $"Q{i}"));
            CollectionAssert.AreEqual(expectedTexts, core.IngestedTexts.ToArray());
            Assert.IsFalse(core.IngestedTexts.Contains("Rejected"));
        }
        finally
        {
            releaseFirst.TrySetResult();
            watcher.Shutdown();
        }
    }

    private static ClipboardWatcher CreateWatcher(
        FakeClipboardService clipboard,
        FakeCoreHostService core,
        CapturingLoggerFactory? loggerFactory = null)
    {
        // 生产装配里 ClipboardWatcher 与 EventPumpService 共享同一个 IngestLedger：
        // 命令只登记 pending，去重状态由事件推进。测试里由 FakeCoreHostService 扮演事件泵，
        // 在接受命令后立刻模拟 ITEM_META_ADDED(origin=local) 的结算。
        var ledger = new IngestLedger();
        core.Ledger = ledger;
        return new ClipboardWatcher(
            clipboard,
            core,
            new InMemoryLocalSettingsService(),
            loggerFactory,
            ledger);
    }

    private static ClipboardSnapshot Snapshot(string text, string fingerprint)
    {
        return new ClipboardSnapshot
        {
            MimeType = "text/plain",
            Data = text,
            PreviewText = text,
            Timestamp = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds(),
            Fingerprint = fingerprint,
        };
    }

    private static async Task WaitUntilAsync(Func<bool> condition, string failureMessage)
    {
        var stopwatch = Stopwatch.StartNew();
        while (!condition())
        {
            if (stopwatch.ElapsedMilliseconds >= WaitTimeoutMs)
            {
                Assert.Fail(failureMessage);
            }

            await Task.Delay(10).ConfigureAwait(false);
        }
    }

    private static string TextOf(string snapshotJson)
    {
        using var document = JsonDocument.Parse(snapshotJson);
        return document.RootElement.GetProperty("text").GetProperty("utf8").GetString() ?? string.Empty;
    }

    private sealed class FakeClipboardService : IClipboardService
    {
#pragma warning disable CS0067
        public event EventHandler<ClipboardSnapshot>? ContentChanged;
        public event EventHandler<bool>? ClipboardLockChanged;
#pragma warning restore CS0067

        public string? LastWriteFingerprint
        {
            get; set;
        }

        public bool IsClipboardLocked => false;

        public string? LockedItemId => null;

        public void Raise(ClipboardSnapshot snapshot)
        {
            ContentChanged?.Invoke(this, snapshot);
        }

        public EventHandler<ClipboardSnapshot>? CurrentHandler => ContentChanged;

        public void RaiseTo(EventHandler<ClipboardSnapshot> handler, ClipboardSnapshot snapshot)
        {
            handler(this, snapshot);
        }

        public Task<ClipboardSnapshot?> GetSnapshotAsync() => Task.FromResult<ClipboardSnapshot?>(null);

        public Task<bool> SetTextAsync(string text) => Task.FromResult(true);

        public Task<string?> GetTextAsync() => Task.FromResult<string?>(null);

        public Task SetImageFromPathAsync(string path) => Task.CompletedTask;

        public Task SetFilesFromPathsAsync(IReadOnlyList<string> paths) => Task.CompletedTask;

        public void LockClipboard(string text, string itemId)
        {
        }

        public void UnlockClipboard()
        {
        }
    }

    private sealed class FakeCoreHostService : ICoreHostService
    {
        private readonly object _sync = new();
        private readonly List<string> _calls = new();
        private int _activeCalls;
        private int _maxConcurrentCalls;

#pragma warning disable CS0067
        public event Action<CoreState>? StateChanged;
#pragma warning restore CS0067

        public Func<int, Task<bool>>? IngestImpl
        {
            get; set;
        }

        public Func<CoreState>? StateImpl
        {
            get; set;
        }

        public CoreState State => StateImpl?.Invoke() ?? CoreState.Ready;

        public string? LastError => null;

        public CoreDiagnostics Diagnostics { get; } = new();

        public int MaxConcurrentIngests
        {
            get
            {
                lock (_sync)
                {
                    return _maxConcurrentCalls;
                }
            }
        }

        public IReadOnlyList<string> IngestedTexts
        {
            get
            {
                lock (_sync)
                {
                    return _calls.Select(TextOf).ToArray();
                }
            }
        }

        /// <summary>
        /// 与 ClipboardWatcher 共享的去重账本：Core 接受命令后，由测试宿主模拟
        /// <c>ITEM_META_ADDED(origin=local)</c> 事件把 pending 结算为“已提交”。
        /// </summary>
        public IngestLedger? Ledger
        {
            get; set;
        }

        public async Task<IngestAck> IngestLocalCopy(string snapshotJson)
        {
            int index;
            lock (_sync)
            {
                index = _calls.Count;
                _calls.Add(snapshotJson);
                _activeCalls++;
                if (_activeCalls > _maxConcurrentCalls)
                {
                    _maxConcurrentCalls = _activeCalls;
                }
            }

            try
            {
                var accepted = IngestImpl != null
                    ? await IngestImpl(index).ConfigureAwait(false)
                    : true;

                if (!accepted)
                {
                    // 入口层拒绝：真实 Core 只会用 §4.7.1 的码（INVALID_MESSAGE / INTERNAL_ERROR 等）。
                    return IngestAck.Reject(CoreErrorCodes.InternalError, "simulated entry-layer rejection");
                }

                // 命令被接受后，事件（ITEM_META_ADDED origin=local）随即到达。
                // 这里按 FIFO 结算一条 pending，等价于事件泵的 CommitNext()。
                Ledger?.CommitNext();

                return IngestAck.Ok($"req-{index}");
            }
            finally
            {
                lock (_sync)
                {
                    _activeCalls--;
                }
            }
        }

        public Task InitializeAsync(CancellationToken ct = default) => Task.CompletedTask;

        public Task ShutdownAsync(CancellationToken ct = default) => Task.CompletedTask;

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
            return Task.FromResult(0L);
        }

        public Task<List<LogRow>> QueryLogsLatestAsync(int levelMin, string? like, int limit, string? lang = null)
        {
            return Task.FromResult(new List<LogRow>());
        }

        public Task<List<LogRow>> QueryLogsAfterIdAsync(long afterId, int levelMin, string? like, int limit, string? lang = null)
        {
            return Task.FromResult(new List<LogRow>());
        }

        public Task<List<LogRow>> QueryLogsBeforeIdAsync(long beforeId, int levelMin, string? like, int limit, string? lang = null)
        {
            return Task.FromResult(new List<LogRow>());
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
            return Task.FromResult(new List<LogRow>());
        }

        public Task<long> DeleteLogsBeforeAsync(long cutoffMs) => Task.FromResult(0L);

        public Task<long> DeleteLogsByIdsAsync(long[] ids) => Task.FromResult(0L);

        public Task<LogStats> GetLogsStatsAsync() => Task.FromResult(new LogStats());

        public Task<SourceStats> GetLogsSourceStatsAsync() => Task.FromResult(new SourceStats());

        public Task<bool> ClearLogsDbAsync() => Task.FromResult(false);

        public Task<CacheStatsResult> QueryCacheStatsAsync(long startTsMs = 0, long endTsMs = 0, int bucketSec = 10)
        {
            return Task.FromResult(new CacheStatsResult());
        }

        public Task<NetworkStatsResult> QueryNetStatsAsync(long startTsMs = 0, long endTsMs = 0, int bucketSec = 10)
        {
            return Task.FromResult(new NetworkStatsResult());
        }

        public Task<ActivityStatsResult> QueryActivityStatsAsync(long startTsMs = 0, long endTsMs = 0, int bucketSec = 60)
        {
            return Task.FromResult(new ActivityStatsResult());
        }

        public Task<bool> ClearCoreDbAsync() => Task.FromResult(false);

        public Task<bool> ClearCacheAsync() => Task.FromResult(false);

        public Task<BackupInfo> ExportBackupAsync(string destDir, bool includeContent)
        {
            return Task.FromResult(new BackupInfo());
        }

        public Task<RestoreBackupInfo> RestoreBackupAsync(string backupDir, CancellationToken ct = default)
        {
            // 测试替身不做真实恢复（会 rename data_dir）：返回空结果即可。
            return Task.FromResult(new RestoreBackupInfo());
        }
    }

    private sealed class CapturingLoggerFactory : ILoggerFactory
    {
        private readonly object _sync = new();
        private readonly List<(LogLevel Level, string Message)> _entries = new();

        public IReadOnlyList<(LogLevel Level, string Message)> Snapshot()
        {
            lock (_sync)
            {
                return _entries.ToArray();
            }
        }

        public ILogger CreateLogger(string categoryName) => new CapturingLogger(this);

        public void AddProvider(ILoggerProvider provider)
        {
        }

        public void Dispose()
        {
        }

        private void Add(LogLevel level, string message)
        {
            lock (_sync)
            {
                _entries.Add((level, message));
            }
        }

        private sealed class CapturingLogger : ILogger
        {
            private readonly CapturingLoggerFactory _owner;

            public CapturingLogger(CapturingLoggerFactory owner)
            {
                _owner = owner;
            }

            public IDisposable? BeginScope<TState>(TState state)
                where TState : notnull
            {
                return null;
            }

            public bool IsEnabled(LogLevel logLevel) => true;

            public void Log<TState>(
                LogLevel logLevel,
                EventId eventId,
                TState state,
                Exception? exception,
                Func<TState, Exception?, string> formatter)
            {
                _owner.Add(logLevel, formatter(state, exception));
            }
        }
    }
}
