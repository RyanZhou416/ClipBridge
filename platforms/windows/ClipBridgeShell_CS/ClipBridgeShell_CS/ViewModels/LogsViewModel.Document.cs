using ClipBridgeShell_CS.Core.Services;

using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml.Controls;

using NativeLog = global::ClipBridge.Native.LogStore;

namespace ClipBridgeShell_CS.ViewModels;

// Log document window projection, the 1 s incremental tail, and the WebView2
// protocol handshake. Page code never touches the WebView2 directly.
public sealed partial class LogsViewModel
{
    private const int InitialWindowLines = 500;
    private const int TailPageSize = 500;
    private const int MaxTailPerTick = 2000;
    private const int MaxInitialPages = 25;
    private const int MaxTailPages = 4;

    private long _fetchAfterId;

    public void OnPageActivated()
    {
        if (Volatile.Read(ref _disposed) != 0) return;
        _isActive = true;
        _host.OnPageActivated();
        StartTailTimer();
    }

    public async Task ActivateAsync(Grid container)
    {
        ArgumentNullException.ThrowIfNull(container);
        if (Volatile.Read(ref _disposed) != 0) return;
        _host.Attach(container);
        OnPageActivated();
        var available = await _host.EnsureInitializedAsync();
        if (!available) SetFallbackFromHost();
        if (!_isLoaded) await RefreshAsync();
    }

    public void OnPageDeactivated()
    {
        _isActive = false;
        StopTailTimer();
        _host.OnPageDeactivated();
    }

    public async Task RefreshAsync()
    {
        if (Volatile.Read(ref _disposed) != 0) return;
        if (!_isActive)
        {
            _isLoaded = false;
            return;
        }

        var generation = Interlocked.Increment(ref _generation);
        var query = BuildQuery(null, 2000);
        SetStatus("正在加载日志窗口…");
        try
        {
            var entries = await QueryInitialWindowAsync(query);
            if (!_isActive)
            {
                _isLoaded = false;
                return;
            }

            if (generation != Volatile.Read(ref _generation)) return;
            _projection.Replace(entries);
            _buffer.Clear();
            _fetchAfterId = _projection.LastLogId;
            _needsResync = false;
            _resyncAttempts = 0;
            _frameKind = FrameKind.Replace;
            _frameAppend = [];
            _isLoaded = true;
            UpdateStats();
            UpdateFallback();
            SetStatus(entries.Length == 0
                ? "当前窗口没有匹配的日志。"
                : $"已加载 {entries.Length} 条日志。");
            TryFlushFrame();
            TryFlushView();
        }
        catch (Exception error)
        {
            if (generation == Volatile.Read(ref _generation))
            {
                SetStatus("读取日志失败: " + Describe(error));
            }
        }
    }

    private NativeLog.LogQuery BuildQuery(long? afterId, uint limit)
    {
        var minLevel = _levelIndex switch
        {
            1 => NativeLog.StoreLogLevel.Debug,
            2 => NativeLog.StoreLogLevel.Info,
            3 => NativeLog.StoreLogLevel.Warn,
            4 => NativeLog.StoreLogLevel.Error,
            _ => NativeLog.StoreLogLevel.Trace,
        };
        NativeLog.StoreLogSource? source = _sourceIndex switch
        {
            1 => NativeLog.StoreLogSource.Core,
            2 => NativeLog.StoreLogSource.HostILogger,
            3 => NativeLog.StoreLogSource.OsLog,
            4 => NativeLog.StoreLogSource.Bootstrap,
            5 => NativeLog.StoreLogSource.LogStore,
            _ => null,
        };
        var module = string.IsNullOrWhiteSpace(_modulePrefix) ? null : _modulePrefix.Trim();
        var keyword = string.IsNullOrWhiteSpace(_keyword) ? null : _keyword.Trim();
        return new NativeLog.LogQuery(
            afterId, null, minLevel, source, module, null, null, null, null, keyword, limit);
    }

    private Task<NativeLog.StoredLogEntry[]> QueryInitialWindowAsync(NativeLog.LogQuery template) =>
        Task.Run(() => QueryInitialWindow(template));

    private NativeLog.StoredLogEntry[] QueryInitialWindow(NativeLog.LogQuery template)
    {
        var collected = new List<NativeLog.StoredLogEntry>(InitialWindowLines);
        long? afterId = null;
        for (var page = 0; page < MaxInitialPages; page++)
        {
            var result = _logs.Query(template with { AfterId = afterId, Limit = 2000 });
            if (result.Entries.Length == 0) break;
            collected.AddRange(result.Entries);
            if (collected.Count > InitialWindowLines)
            {
                collected.RemoveRange(0, collected.Count - InitialWindowLines);
            }

            if (!result.HasMore || result.NextAfterId is null || result.NextAfterId == afterId) break;
            afterId = result.NextAfterId;
        }

        return collected.ToArray();
    }

    private void StartTailTimer()
    {
        if (_tailTimer is null && _dispatcher is not null)
        {
            _tailTimer = _dispatcher.CreateTimer();
            _tailTimer.Interval = TimeSpan.FromSeconds(1);
            _tailTimer.IsRepeating = true;
            _tailTimer.Tick += OnTailTick;
        }

        if (_isActive && _followTail) _tailTimer?.Start();
    }

    private void StopTailTimer() => _tailTimer?.Stop();

    private void UpdateTailTimer()
    {
        if (_isActive && _followTail)
        {
            StartTailTimer();
            _tailTimer?.Start();
        }
        else
        {
            _tailTimer?.Stop();
        }
    }

    private void OnTailTick(DispatcherQueueTimer sender, object args) => _ = TickAsync();

    private async Task TickAsync()
    {
        if (_isTailing || !_isActive || !_followTail || !_isLoaded) return;
        if (Volatile.Read(ref _disposed) != 0) return;
        _isTailing = true;
        try
        {
            var generation = Volatile.Read(ref _generation);
            var template = BuildQuery(_fetchAfterId, TailPageSize);
            var afterId = _fetchAfterId;
            var entries = await Task.Run(() => QueryTail(template, afterId));
            if (!_isActive || generation != Volatile.Read(ref _generation) || entries.Length == 0) return;
            _fetchAfterId = Math.Max(_fetchAfterId, entries[^1].LogId);
            EnqueueEntries(entries);
        }
        catch (Exception error)
        {
            if (_isActive) SetStatus("增量读取日志失败: " + Describe(error));
        }
        finally
        {
            _isTailing = false;
        }
    }

    private NativeLog.StoredLogEntry[] QueryTail(NativeLog.LogQuery template, long afterId)
    {
        var entries = new List<NativeLog.StoredLogEntry>(TailPageSize);
        long? cursor = afterId;
        for (var page = 0; page < MaxTailPages && entries.Count < MaxTailPerTick; page++)
        {
            var result = _logs.Query(template with { AfterId = cursor, Limit = TailPageSize });
            if (result.Entries.Length == 0) break;
            entries.AddRange(result.Entries);
            if (!result.HasMore || result.NextAfterId is null || result.NextAfterId == cursor) break;
            cursor = result.NextAfterId;
        }

        return entries.ToArray();
    }

    private void EnqueueEntries(NativeLog.StoredLogEntry[] entries)
    {
        if (!_host.IsReady)
        {
            _projection.AppendIncremental(entries);
            UpdateFallback();
            return;
        }

        _buffer.AddRange(entries);
        if (_buffer.Count > LogDocumentProjection.MaxDocumentLines)
        {
            _buffer.RemoveRange(0, _buffer.Count - LogDocumentProjection.MaxDocumentLines);
        }

        ProcessBuffer();
    }

    private void ProcessBuffer()
    {
        if (_buffer.Count == 0) return;
        if (!_host.IsReady)
        {
            _projection.AppendIncremental(_buffer.ToArray());
            _buffer.Clear();
            UpdateFallback();
            return;
        }

        if (!_host.IsInitialized || _host.IsInFlight || _frameKind != FrameKind.None) return;
        var entries = _buffer.ToArray();
        _buffer.Clear();
        var (removeHead, append) = _projection.AppendIncremental(entries);
        _frameKind = FrameKind.Patch;
        _frameRemoveHead = removeHead;
        _frameAppend = append;
        TryFlushFrame();
    }

    private void TryFlushFrame()
    {
        if (!_isActive || !_host.IsReady) return;
        if (!_host.IsInitialized)
        {
            TrySendInit();
            return;
        }

        if (_host.IsInFlight) return;
        if (_frameKind == FrameKind.Patch)
        {
            if (!_followTail || _host.IsHeld || !_host.Following) return;
            if (_host.TrySendPatch(_frameRemoveHead, _frameAppend, true, Locale(), Theme()))
            {
                _frameKind = FrameKind.None;
                _frameAppend = [];
            }

            return;
        }

        if (_frameKind == FrameKind.Replace
            && _host.TrySendReplace(CurrentLines(), _followTail, Locale(), Theme(), live: false))
        {
            _frameKind = FrameKind.None;
        }
    }

    private void TrySendInit()
    {
        if (!_host.IsReady) return;
        if (_host.TrySendInit(CurrentLines(), _followTail, Locale(), Theme()))
        {
            _frameKind = FrameKind.None;
            _frameAppend = [];
            _needsResync = false;
            _resyncAttempts = 0;
        }
    }

    private void TryResync()
    {
        if (!_needsResync || !_host.IsInitialized || _host.IsInFlight) return;
        if (_resyncAttempts >= 2) return;
        if (_host.IsHeld || (_followTail && !_host.Following)) return;
        _needsResync = false;
        _resyncAttempts++;
        _frameKind = FrameKind.Replace;
        _frameAppend = [];
        if (_buffer.Count > 0)
        {
            _projection.AppendIncremental(_buffer.ToArray());
            _buffer.Clear();
        }

        TryFlushFrame();
    }

    private void TryFlushView()
    {
        if (!_pendingFollowView || !_isActive || !_host.IsInitialized || _host.IsInFlight) return;
        if (_host.TrySendView(follow: _followTail, locale: Locale(), theme: Theme()))
        {
            _pendingFollowView = false;
        }
    }

    private string[] CurrentLines()
    {
        var entries = _projection.Entries;
        var lines = new string[entries.Count];
        for (var index = 0; index < entries.Count; index++)
        {
            lines[index] = entries[index].DisplayLine;
        }

        return lines;
    }

}
