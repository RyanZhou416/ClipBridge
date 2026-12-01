using System;
using System.Collections.Generic;
using System.Collections.ObjectModel;
using System.Collections.Specialized;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Input;
using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Helpers;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.Services.Logging;
using CommunityToolkit.Mvvm.ComponentModel;
using CommunityToolkit.Mvvm.Input;
using Microsoft.Extensions.Logging;
using Microsoft.UI.Dispatching;
using Windows.Storage.Pickers;
using WinRT.Interop;
using WinUI3Localizer;
using SourceStats = ClipBridgeShell_CS.Interop.SourceStats;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// 可注入的 UI 调度器：生产环境把工作投递到 WinUI DispatcherQueue 并等待完成；
/// headless 测试使用 <see cref="ImmediateLogsUiDispatcher"/> 同步执行。
/// 刻意不直接 fire-and-forget <c>TryEnqueue</c>，否则查询结果可能在 VM 释放后仍触碰集合。
/// </summary>
internal interface ILogsUiDispatcher
{
    Task InvokeAsync(Action action);

    /// <summary>
    /// 低优先级调度：用于把实时增量拆成有限时间片，避免长时间占用 UI 线程。
    /// 默认实现退化为普通调度，便于只关心同步语义的测试替身。
    /// </summary>
    Task InvokeLowPriorityAsync(Action action) => InvokeAsync(action);
}

internal sealed class ImmediateLogsUiDispatcher : ILogsUiDispatcher
{
    public static ImmediateLogsUiDispatcher Instance { get; } = new();

    public Task InvokeAsync(Action action)
    {
        action();
        return Task.CompletedTask;
    }

    public Task InvokeLowPriorityAsync(Action action) => InvokeAsync(action);
}

internal sealed class DispatcherQueueLogsUiDispatcher : ILogsUiDispatcher
{
    private readonly DispatcherQueue _queue;

    public DispatcherQueueLogsUiDispatcher(Func<DispatcherQueue?> queueAccessor)
    {
        ArgumentNullException.ThrowIfNull(queueAccessor);

        // 捕获构造时的 UI 队列；没有队列时必须失败，绝不能把 UI 更新降级到后台线程执行。
        _queue = queueAccessor()
            ?? throw new InvalidOperationException("The WinUI dispatcher queue is unavailable; UI updates cannot be scheduled.");
    }

    public Task InvokeAsync(Action action) => Enqueue(action, DispatcherQueuePriority.Normal, allowInline: true);

    /// <summary>
    /// 低优先级回调即使当前已在 UI 线程也必须真正入队：若同步内联执行，
    /// 增量切片的 await 会立即完成，切片循环不会把控制权交还给消息循环，时间预算形同虚设。
    /// </summary>
    public Task InvokeLowPriorityAsync(Action action) => Enqueue(action, DispatcherQueuePriority.Low, allowInline: false);

    private Task Enqueue(Action action, DispatcherQueuePriority priority, bool allowInline)
    {
        ArgumentNullException.ThrowIfNull(action);

        if (allowInline && _queue.HasThreadAccess)
        {
            action();
            return Task.CompletedTask;
        }

        var completion = new TaskCompletionSource<object?>(TaskCreationOptions.RunContinuationsAsynchronously);
        if (!_queue.TryEnqueue(priority, () =>
            {
                try
                {
                    action();
                    completion.TrySetResult(null);
                }
                catch (Exception ex)
                {
                    completion.TrySetException(ex);
                }
            }))
        {
            // 队列已关闭：不执行 action，返回 faulted task 让调用方感知。
            completion.TrySetException(new InvalidOperationException("The UI dispatcher is not accepting work."));
        }

        return completion.Task;
    }
}

/// <summary>文档发布器对一次投影的回答；只有 Applied 才能推进 VM 的已发布状态。</summary>
internal enum LogProjectionResult
{
    Applied,
    Held,
    Unavailable
}

/// <summary>一次文档投影发布；Target 是本次最终的有界投影快照。</summary>
internal sealed record LogDocumentPublication(
    IReadOnlyList<LogRow> Target,
    string Language,
    int Generation,
    bool Live,
    bool Follow)
{
    internal LogFilterCriteria? RequestedFilter
    {
        get; init;
    }
}

/// <summary>
/// 日志页 ViewModel。
/// 数据更新路径：后台查询 → 可等待的 UI 调度 → 唯一的状态/集合更新；
/// 所有会改变窗口语义的操作（刷新/语言/清空/删除）都会推进 generation，
/// 过期的查询结果和延迟的过滤回调会被丢弃。
/// </summary>
public sealed class LogsViewModel : ObservableObject, IDisposable
{
    internal const string ErrorLoadKey = "LogsPage_ErrorLoadFailed";
    internal const string ErrorDeleteKey = "LogsPage_ErrorDeleteFailed";
    internal const string ErrorExportKey = "LogsPage_ErrorExportFailed";
    private const string ExportCsvFileTypeKey = "LogsPage_CsvFileType";
    private const string ExportAllFileTypesKey = "LogsPage_AllFileTypes";

    private const int QueryPageSize = 500;
    /// <summary>单次后台 drain 最多合并的查询页数；仍有积压时再安排下一 drain。</summary>
    private const int MaxReadPagesPerDrain = 64;
    private static readonly TimeSpan CoalesceWindow = TimeSpan.FromMilliseconds(200);

    public ObservableCollection<LogRow> Items { get; } = new();

    private readonly ICoreHostService _coreHost;
    private readonly StashLogManager? _stashManager;
    private readonly ILocalSettingsService? _localSettings;
    private readonly ILogger<LogsViewModel>? _logger;
    private readonly ILogsUiDispatcher _uiDispatcher;
    private Func<LogDocumentPublication, CancellationToken, Task<LogProjectionResult>>? _documentPublisher;
    private LogViewState _state;
    private readonly SemaphoreSlim _gate = new(1, 1);
    private readonly CancellationTokenSource _lifetime = new();
    private readonly object _filterPumpLock = new();
    private readonly TimeSpan _pollInterval;
    private readonly object _timerLock = new();
    private readonly object _coalesceLock = new();
    private readonly object _languageRequestLock = new();

    // UI 投影快照仅由成功发表写入；GetSourceStatsFromItems/CSV 等 UI 读路径只读它。
    private volatile IReadOnlyList<LogRow> _uiProjectionSnapshot = Array.Empty<LogRow>();
    private volatile string _uiProjectionLanguage = "en-US";

    // 以下字段只由持有 _gate 的后台拥有者读写；UI 永远不直接触碰。
    private List<LogRow> _committedRows = new();
    private LogFilterCriteria _activeCriteria = LogFilterCriteria.Empty;
    private LogFilterCriteria _pendingCriteria = LogFilterCriteria.Empty;
    private int _pendingRows;
    private bool _projectionInvalid;
    private readonly HashSet<string> _pendingStashKeys = new(StringComparer.Ordinal);

    private Timer? _pollTimer;
    private Timer? _coalesceTimer;
    private Task? _filterPump;
    private int _pumpRunning;
    private int _tailSignal;
    private int _coalesceArmed;
    private int _disposedFlag;
    private int _trackingStartedFlag;

    /// <summary>
    /// 页面离开可视树但实例被 Frame 缓存时置位：停止轮询、作废在途结果，
    /// 恢复（<see cref="ResumeTrackingAsync"/>）前不再发起任何 Core 查询或文档发布。
    /// </summary>
    private volatile bool _suspended;
    private int _pausedFlag;
    private int _textSelectionHoldFlag;
    private int _hasLoadedFromCoreFlag;
    private int _needsBaselineFlag;
    private int _coreStateCode;
    private int _generation;
    private int _explicitLanguageRequests;

    // 仅在 _gate 内读写的游标。
    private long _lastId;
    private long _observedId;

    private string _currentLanguage = "en-US";

    private volatile bool _disposed;
    private bool _isPaused;

    public LogsViewModel(
        ICoreHostService coreHost,
        StashLogManager? stashManager = null,
        EventPumpService? eventPump = null,
        ILocalSettingsService? localSettings = null,
        ILoggerFactory? loggerFactory = null)
        : this(
            coreHost,
            stashManager,
            eventPump,
            localSettings,
            loggerFactory,
            new DispatcherQueueLogsUiDispatcher(() => App.MainWindow?.DispatcherQueue),
            initialLanguage: null,
            // 页面挂载文档宿主并 AttachDocumentPublisher 后再显式 StartTracking。
            autoStart: false,
            pollInterval: null,
            loadedCapacity: LogViewState.DefaultCapacity)
    {
    }

    /// <summary>
    /// 内部测试接缝：注入无 UI 调度器、初始语言、是否自动启动和节流周期。
    /// 公开构造函数签名保持不变，仍按当前 App DI 参数工作。
    /// <para>
    /// <paramref name="eventPump"/> 只为保持 DI 装配形状而保留：日志**不走事件**
    /// （核心文档 4.5.6 约束 1），尾部刷新由本地轮询定时器驱动。
    /// </para>
    /// </summary>
    internal LogsViewModel(
        ICoreHostService coreHost,
        StashLogManager? stashManager,
        EventPumpService? eventPump,
        ILocalSettingsService? localSettings,
        ILoggerFactory? loggerFactory,
        ILogsUiDispatcher uiDispatcher,
        string? initialLanguage,
        bool autoStart,
        TimeSpan? pollInterval,
        int loadedCapacity)
    {
        ArgumentNullException.ThrowIfNull(coreHost);
        ArgumentNullException.ThrowIfNull(uiDispatcher);

        _ = eventPump;
        _coreHost = coreHost;
        _stashManager = stashManager;
        _localSettings = localSettings;
        _logger = loggerFactory?.CreateLogger<LogsViewModel>();
        _uiDispatcher = uiDispatcher;
        _state = new LogViewState(loadedCapacity);
        _pollInterval = pollInterval ?? TimeSpan.FromSeconds(1);

        if (!string.IsNullOrWhiteSpace(initialLanguage))
        {
            _currentLanguage = NormalizeLanguageTag(initialLanguage);
        }
        else
        {
            try
            {
                var localizer = Localizer.Get();
                _currentLanguage = NormalizeLanguageTag(localizer.GetCurrentLanguage());
            }
            catch
            {
                _currentLanguage = "en-US";
            }
        }

        _activeCriteria = BuildFilterCriteria();
        _pendingCriteria = _activeCriteria;

        StartTailCmd = new RelayCommand(
            () => _ = RunCommandAsync(StartTrackingAsync, ErrorLoadKey),
            CanStartTail);
        StopTailCmd = new RelayCommand(() => ApplyPausedFromUi(true));
        ClearViewCmd = new RelayCommand(
            () => _ = RunCommandAsync(ClearViewAsync, ErrorLoadKey));
        DeleteSelectedCmd = new RelayCommand(
            () => _ = RunCommandAsync(DeleteSelectedAsync, ErrorDeleteKey),
            () => SelectedLogIds.Count > 0 && !_disposed);
        DeleteAllCmd = new RelayCommand(
            () => _ = RunCommandAsync(DeleteAllAsync, ErrorDeleteKey),
            () => !_disposed && CanUseCore());
        ExportCsvCmd = new RelayCommand(
            () => _ = RunCommandAsync(ExportCsvAsync, ErrorExportKey));
        RefreshLogsCmd = new RelayCommand(
            () => _ = RunCommandAsync(RefreshLogsAsync, ErrorLoadKey),
            () => !_disposed && CanUseCore());
        RefreshStatsCmd = new RelayCommand(
            () => _ = RunCommandAsync(RefreshStatsAsync, ErrorLoadKey),
            () => !_disposed && CanUseCore());
        RefreshSourceStatsCmd = new RelayCommand(
            () => _ = RunCommandAsync(RefreshSourceStatsAsync, ErrorLoadKey),
            () => !_disposed && CanUseCore());

        SelectAllCmd = new RelayCommand(
            () =>
            {
                SelectedLogIds.Clear();
                foreach (var item in Items)
                {
                    item.IsSelected = true;
                    SelectedLogIds.Add(item.Id);
                }
            },
            () => Items.Count > 0);
        DeselectAllCmd = new RelayCommand(
            () =>
            {
                foreach (var item in Items)
                {
                    item.IsSelected = false;
                }

                SelectedLogIds.Clear();
            },
            () => SelectedLogIds.Count > 0);

        SelectedLogIds.CollectionChanged += OnSelectedLogIdsChanged;

        // 日志不走事件（核心文档 4.5.6 约束 1）：尾部刷新完全由本地轮询定时器驱动
        // （见 EnsureTrackingStarted / OnPollTimer），不再订阅任何“日志写入事件”形态的通知。

        _coreHost.StateChanged += OnCoreStateChanged;
        Interlocked.Exchange(ref _coreStateCode, (int)_coreHost.State);

        if (_localSettings is not null)
        {
            _localSettings.SettingChanged += OnLocalSettingChanged;
        }

        if (string.IsNullOrWhiteSpace(initialLanguage))
        {
            _ = InitializeLanguageFromSettingsAsync();
        }

        if (autoStart)
        {
            _ = RunCommandAsync(StartTrackingAsync, ErrorLoadKey);
        }
    }

    // -------------------- 绑定属性 --------------------

    public ObservableCollection<long> SelectedLogIds { get; } = new();

    public string CurrentLanguage
    {
        get => _currentLanguage;
        private set => SetProperty(ref _currentLanguage, value);
    }

    public IRelayCommand StartTailCmd
    {
        get;
    }
    public IRelayCommand StopTailCmd
    {
        get;
    }
    public IRelayCommand ClearViewCmd
    {
        get;
    }
    public IRelayCommand DeleteSelectedCmd
    {
        get;
    }
    public IRelayCommand DeleteAllCmd
    {
        get;
    }
    public IRelayCommand ExportCsvCmd
    {
        get;
    }
    public IRelayCommand RefreshLogsCmd
    {
        get;
    }
    public IRelayCommand RefreshStatsCmd
    {
        get;
    }
    public IRelayCommand RefreshSourceStatsCmd
    {
        get;
    }
    public IRelayCommand SelectAllCmd
    {
        get;
    }
    public IRelayCommand DeselectAllCmd
    {
        get;
    }

    private int _levelMin;
    public int LevelMin
    {
        get => _levelMin;
        set => SetProperty(ref _levelMin, value);
    }

    private string? _filterText;
    public string? FilterText
    {
        get => _filterText;
        set
        {
            if (SetProperty(ref _filterText, value))
            {
                SnapshotFilterCriteria();
                _ = ScheduleRefilter();
            }
        }
    }

    private DateTimeOffset? _filterStartTime;
    public DateTimeOffset? FilterStartTime
    {
        get => _filterStartTime;
        set
        {
            if (SetProperty(ref _filterStartTime, value))
            {
                SnapshotFilterCriteria();
                _ = ScheduleRefilter();
            }
        }
    }

    private DateTimeOffset? _filterEndTime;
    public DateTimeOffset? FilterEndTime
    {
        get => _filterEndTime;
        set
        {
            if (SetProperty(ref _filterEndTime, value))
            {
                SnapshotFilterCriteria();
                _ = ScheduleRefilter();
            }
        }
    }

    private HashSet<int> _filterLevels = new() { 0, 1, 2, 3, 4, 5 };
    public HashSet<int> FilterLevels
    {
        get => _filterLevels;
        set
        {
            var next = value ?? new HashSet<int> { 0, 1, 2, 3, 4, 5 };
            if (_filterLevels.SetEquals(next))
            {
                return;
            }

            _filterLevels = next;
            OnPropertyChanged();
            SnapshotFilterCriteria();
            _ = ScheduleRefilter();
        }
    }

    private HashSet<string> _filterComponents = new();
    public HashSet<string> FilterComponents
    {
        get => _filterComponents;
        set
        {
            if (value is not null && _filterComponents.SetEquals(value))
            {
                return;
            }

            _filterComponents = value ?? new HashSet<string>();
            OnPropertyChanged();
            SnapshotFilterCriteria();
            _ = ScheduleRefilter();
        }
    }

    private HashSet<string> _filterCategories = new();
    public HashSet<string> FilterCategories
    {
        get => _filterCategories;
        set
        {
            if (value is not null && _filterCategories.SetEquals(value))
            {
                return;
            }

            _filterCategories = value ?? new HashSet<string>();
            OnPropertyChanged();
            SnapshotFilterCriteria();
            _ = ScheduleRefilter();
        }
    }

    private bool _autoScroll = true;
    public bool AutoScroll
    {
        get => _autoScroll;
        set
        {
            if (SetProperty(ref _autoScroll, value) && value && _isScrolledToBottom)
            {
                _ = RunCommandAsync(ResumeFollowAsync, ErrorLoadKey);
            }
        }
    }

    private bool _isScrolledToBottom = true;
    public bool IsScrolledToBottom
    {
        get => _isScrolledToBottom;
        set
        {
            if (SetProperty(ref _isScrolledToBottom, value) && value)
            {
                _ = RunCommandAsync(ResumeFollowAsync, ErrorLoadKey);
            }
        }
    }

    /// <summary>
    /// true = 暂停实时发表（固定已发布窗口/视口），后台继续读取并累计新日志行数；
    /// false = 恢复跟随意图允许时读取最新有界窗口并发表一次差量。
    /// </summary>
    public bool IsPaused
    {
        get => _isPaused;
        set
        {
            if (_isPaused == value)
            {
                return;
            }

            if (value)
            {
                ApplyPausedFromUi(true);
            }
            else
            {
                _ = RunCommandAsync(ResumeAsync, ErrorLoadKey);
            }
        }
    }

    private int _pendingLogCount;
    public int PendingLogCount
    {
        get => _pendingLogCount;
        private set => SetProperty(ref _pendingLogCount, value);
    }

    private int _loadedCount;
    public int LoadedCount
    {
        get => _loadedCount;
        private set => SetProperty(ref _loadedCount, value);
    }

    private int _visibleCount;
    public int VisibleCount
    {
        get => _visibleCount;
        private set => SetProperty(ref _visibleCount, value);
    }

    private bool _isBusy;
    public bool IsBusy
    {
        get => _isBusy;
        private set => SetProperty(ref _isBusy, value);
    }

    /// <summary>
    /// 本地化资源 KEY（不是可直接显示的句子）。父页面负责 GetLocalized()/转换。
    /// 空字符串表示当前没有错误。
    /// </summary>
    private string _errorMessage = "";
    public string ErrorMessage
    {
        get => _errorMessage;
        private set => SetProperty(ref _errorMessage, value);
    }

    private string? _errorDetail;
    public string? ErrorDetail
    {
        get => _errorDetail;
        private set => SetProperty(ref _errorDetail, value);
    }

    private LogStats _stats = new();
    public LogStats Stats
    {
        get => _stats;
        private set => SetProperty(ref _stats, value);
    }

    private SourceStats? _sourceStats;
    public SourceStats? SourceStats
    {
        get => _sourceStats;
        private set => SetProperty(ref _sourceStats, value);
    }

    private bool _isSelectionMode;
    public bool IsSelectionMode
    {
        get => _isSelectionMode;
        set => SetProperty(ref _isSelectionMode, value);
    }

    public event EventHandler? TailRequested;
    public event EventHandler? ScrollToBottomRequested;
    public event EventHandler<LoadOlderLogsEventArgs>? LoadOlderLogsRequested;

    // -------------------- 公开操作 --------------------

    public SourceStats GetSourceStatsFromItems()
    {
        // 只读 UI 最后一次成功提交的不可变投影，绝不触碰后台拥有的 LogViewState。
        var snapshot = _uiProjectionSnapshot;
        var stats = new SourceStats();
        foreach (var item in snapshot)
        {
            if (!string.IsNullOrEmpty(item.Component))
            {
                stats.Components[item.Component] = stats.Components.TryGetValue(item.Component, out var componentCount)
                    ? componentCount + 1
                    : 1;
            }

            if (!string.IsNullOrEmpty(item.Category))
            {
                stats.Categories[item.Category] = stats.Categories.TryGetValue(item.Category, out var categoryCount)
                    ? categoryCount + 1
                    : 1;
            }
        }

        return stats;
    }

    /// <summary>
    /// 父页面在 Localizer.LanguageChanged 完成时调用；也支持 localSettings.SettingChanged 后备。
    /// </summary>
    public void RefreshLanguage(string language)
    {
        if (string.IsNullOrWhiteSpace(language) || _disposed)
        {
            return;
        }

        // 页面在 Localizer.LanguageChanged 后显式调用；RefreshLanguageAsync 内部登记显式请求。
        _ = RunCommandAsync(() => RefreshLanguageAsync(language), ErrorLoadKey);
    }

    public async Task LoadOlderLogsAsync()
    {
        if (_disposed || !CanUseCore())
        {
            return;
        }

        if (!await TryEnterGateAsync().ConfigureAwait(false))
        {
            return;
        }

        try
        {
            if (_disposed)
            {
                return;
            }

            var beforeId = _state.FirstDatabaseId;
            if (beforeId <= 0)
            {
                return;
            }

            var generation = Volatile.Read(ref _generation);
            var language = CurrentLanguage;
            List<LogRow> batch;
            try
            {
                batch = await _coreHost
                    .QueryLogsBeforeIdAsync(beforeId, LevelMin, null, QueryPageSize, language)
                    .ConfigureAwait(false);
            }
            catch (Exception ex)
            {
                await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
                return;
            }

            if (_disposed || generation != Volatile.Read(ref _generation) || batch.Count == 0)
            {
                return;
            }

            await SetBusyAsync(true).ConfigureAwait(false);
            try
            {
                var oldFirstId = _state.FirstDatabaseId;
                var working = _state.Clone();
                var change = working.AddDatabaseRows(batch, LogRetentionDirection.KeepOldestIds);
                var published = await PublishExplicitWindowAsync(
                    working,
                    generation,
                    newMaxId: null,
                    requestTail: false,
                    requestScrollToBottom: false,
                    live: false,
                    pendingCountOnApplied: null).ConfigureAwait(false);
                if (published && change.AddedCount > 0)
                {
                    LoadOlderLogsRequested?.Invoke(this, new LoadOlderLogsEventArgs
                    {
                        OldFirstId = oldFirstId > 0 ? oldFirstId : null,
                        NewFirstId = working.FirstDatabaseId,
                        AddedCount = change.AddedCount
                    });
                }
            }
            finally
            {
                await SetBusyAsync(false).ConfigureAwait(false);
            }
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
        }
        finally
        {
            _gate.Release();
        }
    }

    /// <summary>滚动到底部：清除未读计数并请求页面滚动，不改变 AutoScroll 开关。</summary>
    public void ScrollToBottom()
    {
        if (_disposed)
        {
            return;
        }

        IsScrolledToBottom = true;
        _ = RunCommandAsync(ResumeFollowAsync, ErrorLoadKey);
        ScrollToBottomRequested?.Invoke(this, EventArgs.Empty);
    }

    // -------------------- 内部测试接缝 --------------------

    internal Task StartTrackingAsync() => StartTrackingCoreAsync();

    internal Task PollOnceAsync() => TailOnceAsync();

    internal Task ResumeAsync()
    {
        if (Volatile.Read(ref _trackingStartedFlag) == 0)
        {
            return StartTrackingCoreAsync();
        }

        return ResumeCoreAsync();
    }

    internal Task RefreshLogsAsync()
    {
        var generation = Interlocked.Increment(ref _generation);
        return ReloadLatestEntryAsync(generation);
    }

    /// <summary>
    /// 页面显式语言请求：总是登记显式请求并推进 generation，即使归一化值等于当前已应用值。
    /// 这样 A→B→A 中返回 A 的请求会取消仍在途的 B，而不是因为“值未变”直接返回旧结果。
    /// </summary>
    internal Task RefreshLanguageAsync(string language)
    {
        if (_disposed)
        {
            return Task.CompletedTask;
        }

        var normalized = NormalizeLanguageTag(language);
        int generation;
        lock (_languageRequestLock)
        {
            Interlocked.Increment(ref _explicitLanguageRequests);
            generation = Interlocked.Increment(ref _generation);
        }

        return RefreshLanguageEntryAsync(normalized, generation);
    }

    /// <summary>
    /// 本地设置后备：不得登记/覆盖显式请求，也不得用较早的保存值压过新显式选择。
    /// 只在请求版本未变时以自己的 generation 启动；任何显式请求都会用更高代次使其失效。
    /// </summary>
    private Task RefreshLanguageFromSettingsAsync(string language, int requestVersion)
    {
        if (_disposed)
        {
            return Task.CompletedTask;
        }

        var normalized = NormalizeLanguageTag(language);
        if (string.Equals(normalized, _currentLanguage, StringComparison.Ordinal))
        {
            return Task.CompletedTask;
        }

        int generation;
        lock (_languageRequestLock)
        {
            if (requestVersion != Volatile.Read(ref _explicitLanguageRequests))
            {
                return Task.CompletedTask;
            }

            generation = Interlocked.Increment(ref _generation);
        }

        return RefreshLanguageEntryAsync(normalized, generation);
    }

    internal Task ClearViewAsync()
    {
        var generation = Interlocked.Increment(ref _generation);
        return ClearViewEntryAsync(generation);
    }

    internal Task DeleteSelectedAsync()
    {
        var ids = SelectedLogIds.Distinct().ToArray();
        if (ids.Length == 0 || _disposed)
        {
            return Task.CompletedTask;
        }

        var databaseIds = ids.Where(id => id > 0).ToArray();
        var temporaryIds = ids.Where(id => id < 0).ToArray();
        var generation = Interlocked.Increment(ref _generation);
        return DeleteRowsEntryAsync(databaseIds, temporaryIds, clearSelection: true, generation);
    }

    /// <summary>
    /// 文档宿主在确认后提交的删除：确认 ID 在第一个 await 前复制、去重并只保留正数，
    /// 不再回读实时选区/光标；后续只把这些 ID 送入核心与窗口。
    /// </summary>
    internal Task DeleteDocumentRowsAsync(IReadOnlyList<long> confirmedIds)
    {
        if (_disposed || confirmedIds is null)
        {
            return Task.CompletedTask;
        }

        var databaseIds = new List<long>(confirmedIds.Count);
        var seen = new HashSet<long>();
        foreach (var id in confirmedIds)
        {
            if (id > 0 && seen.Add(id))
            {
                databaseIds.Add(id);
            }
        }

        if (databaseIds.Count == 0)
        {
            return Task.CompletedTask;
        }

        var generation = Interlocked.Increment(ref _generation);
        return DeleteRowsEntryAsync(
            databaseIds.ToArray(),
            Array.Empty<long>(),
            clearSelection: false,
            generation);
    }

    internal Task DeleteAllAsync()
    {
        var generation = Interlocked.Increment(ref _generation);
        return DeleteAllEntryAsync(generation);
    }

    internal Task ApplyFiltersNowAsync() => ScheduleRefilter();

    /// <summary>
    /// 文本选择期间的瞬态 UI 冻结，独立于用户显式 <see cref="IsPaused"/>：
    /// 只阻止实时增量写入 <see cref="Items"/> 和自动跟随；后台观察、已应用游标、
    /// 待处理计数与手动操作保持原语义。页面只在指针 UI 事件中调用。
    /// 返回的任务在恢复追平完成后完成（可直接作为语句调用）。
    /// </summary>
    internal Task SetTextSelectionHold(bool held)
    {
        if (held)
        {
            Interlocked.Exchange(ref _textSelectionHoldFlag, 1);
            return Task.CompletedTask;
        }

        if (Interlocked.Exchange(ref _textSelectionHoldFlag, 0) != 1)
        {
            return Task.CompletedTask;
        }

        if (_disposed || IsPausedFlag || Volatile.Read(ref _trackingStartedFlag) == 0)
        {
            // 显式暂停仍然生效；恢复由用户取消暂停触发，不能把两套冻结状态混在一起。
            return Task.CompletedTask;
        }

        // 释放后从“已应用游标”有界追平；UnpauseFromUi 会扣除冻结期间观察到的未读量。
        return RunCommandAsync(ResumeCoreAsync, ErrorLoadKey);
    }

    internal bool IsTextSelectionHeld => Volatile.Read(ref _textSelectionHoldFlag) != 0;

    /// <summary>
    /// 配置文档发布器。应在跟踪开始前调用；运行中后置配置从下一次发表开始生效。
    /// 传 null 恢复 headless 的 ObservableCollection 发表路径。
    /// </summary>
    internal void AttachDocumentPublisher(
        Func<LogDocumentPublication, CancellationToken, Task<LogProjectionResult>>? publisher)
    {
        if (_disposed)
        {
            throw new ObjectDisposedException(nameof(LogsViewModel));
        }

        _documentPublisher = publisher;
    }

    internal IReadOnlyList<LogRow> LoadedItemsSnapshot()
    {
        // UI 发表快照是不可变列表，供测试/页面状态读取。
        return _uiProjectionSnapshot;
    }

    internal string PublishedLanguage => _uiProjectionLanguage;

    internal bool IsCurrentPublication(LogDocumentPublication publication) =>
        IsCurrentProjection(publication.Generation, publication.RequestedFilter);

    private bool IsCurrentProjection(int generation, LogFilterCriteria? requestedFilter) =>
        !_disposed && generation == Volatile.Read(ref _generation)
        && (requestedFilter is null || ReferenceEquals(requestedFilter, Volatile.Read(ref _pendingCriteria)));

    internal long LastDatabaseCursor => Volatile.Read(ref _lastId);

    // -------------------- 启动 / 查询流程 --------------------

    private async Task StartTrackingCoreAsync()
    {
        if (_suspended)
        {
            return;
        }

        try
        {
            EnsureTrackingStarted();
            if (!await TryEnterGateAsync().ConfigureAwait(false))
            {
                return;
            }

            try
            {
                if (_disposed)
                {
                    return;
                }

                await _uiDispatcher.InvokeAsync(() =>
                {
                    if (!_disposed)
                    {
                        UnpauseFromUi();
                    }
                }).ConfigureAwait(false);

                if (!CanUseCore())
                {
                    var stashGeneration = Volatile.Read(ref _generation);
                    await LoadStashOnlyLockedAsync(stashGeneration).ConfigureAwait(false);
                    return;
                }

                if (!HasLoadedFromCore)
                {
                    var generation = Volatile.Read(ref _generation);
                    await ReloadLatestLockedAsync(generation).ConfigureAwait(false);
                }
                else
                {
                    await TailOnceCoreAsync().ConfigureAwait(false);
                }
            }
            finally
            {
                _gate.Release();
            }
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
        }
    }

    private async Task ResumeCoreAsync()
    {
        if (_suspended)
        {
            return;
        }

        try
        {
            if (!await TryEnterGateAsync().ConfigureAwait(false))
            {
                return;
            }

            try
            {
                if (_disposed)
                {
                    return;
                }

                await _uiDispatcher.InvokeAsync(() =>
                {
                    if (!_disposed)
                    {
                        UnpauseFromUi();
                    }
                }).ConfigureAwait(false);

                if (IsFollowingLiveView && (_observedId > _lastId || _pendingRows > 0))
                {
                    // 冻结期间只推进了轻量观察游标：恢复时直接读最新有界窗口，
                    // 不回放中间注定被淘汰的画面；成功发布后才由发布路径清 pending。
                    await ReloadLatestWindowLockedAsync(Volatile.Read(ref _generation)).ConfigureAwait(false);
                }
                else
                {
                    await TailOnceCoreAsync().ConfigureAwait(false);
                }
            }
            finally
            {
                _gate.Release();
            }
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
        }
    }

    /// <summary>
    /// 用户回到跟随状态（滚到底/重新开启跟随）时调用：不在暂停/选字中才恢复；
    /// 有观察积压时读最新有界窗口，否则只提交当前窗口的差量。
    /// </summary>
    private async Task ResumeFollowAsync()
    {
        if (_disposed || Volatile.Read(ref _trackingStartedFlag) == 0)
        {
            return;
        }

        try
        {
            if (!await TryEnterGateAsync().ConfigureAwait(false))
            {
                return;
            }

            try
            {
                if (_disposed || !IsFollowingLiveView)
                {
                    return;
                }

                var generation = Volatile.Read(ref _generation);
                if (_observedId > _lastId || _pendingRows > 0)
                {
                    await ReloadLatestWindowLockedAsync(generation).ConfigureAwait(false);
                }
                else
                {
                    await PublishProjectionAsync(
                        generation,
                        publishRows: true,
                        requestTail: true,
                        requestScrollToBottom: false,
                        live: true).ConfigureAwait(false);
                }
            }
            finally
            {
                _gate.Release();
            }
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
        }
    }

    private async Task ReloadLatestEntryAsync(int generation)
    {
        try
        {
            if (!await TryEnterGateAsync().ConfigureAwait(false))
            {
                return;
            }

            try
            {
                if (_disposed || generation != Volatile.Read(ref _generation))
                {
                    return;
                }

                await ReloadLatestLockedAsync(generation).ConfigureAwait(false);
            }
            finally
            {
                _gate.Release();
            }
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
        }
    }

    private async Task RefreshLanguageEntryAsync(string normalizedLanguage, int generation)
    {
        try
        {
            if (!await TryEnterGateAsync().ConfigureAwait(false))
            {
                return;
            }

            try
            {
                if (_disposed || generation != Volatile.Read(ref _generation))
                {
                    return;
                }

                await _uiDispatcher.InvokeAsync(() =>
                {
                    if (_disposed || generation != Volatile.Read(ref _generation))
                    {
                        return;
                    }

                    CurrentLanguage = normalizedLanguage;
                }).ConfigureAwait(false);

                await ReloadLanguageWindowLockedAsync(normalizedLanguage, generation).ConfigureAwait(false);
            }
            finally
            {
                _gate.Release();
            }
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
        }
    }

    private async Task ReloadLatestLockedAsync(int generation)
    {
        if (_disposed || generation != Volatile.Read(ref _generation))
        {
            return;
        }

        if (!CanUseCore())
        {
            await LoadStashOnlyLockedAsync(generation).ConfigureAwait(false);
            return;
        }

        var language = CurrentLanguage;
        await SetBusyAsync(true).ConfigureAwait(false);
        try
        {
            List<LogRow> batch;
            try
            {
                // like 永远为 null：搜索在已加载窗口上按当前语言 DisplayMessage 客户端过滤，
                // 避免 SQL LIKE 命中非显示语言/原始 JSON。
                batch = await _coreHost
                    .QueryLogsLatestAsync(LevelMin, null, QueryPageSize, language)
                    .ConfigureAwait(false);
            }
            catch (Exception ex)
            {
                await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
                return;
            }

            if (_disposed || generation != Volatile.Read(ref _generation))
            {
                return;
            }

            var working = new LogViewState(_state.Capacity);
            working.AddDatabaseRows(batch, LogRetentionDirection.KeepNewestIds);
            var stashRows = await ReadStashRowsAsync(language).ConfigureAwait(false);
            if (stashRows.Count > 0)
            {
                working.MergeStashRows(stashRows);
            }

            var applied = await PublishExplicitWindowAsync(
                working,
                generation,
                newMaxId: MaxDatabaseId(batch),
                requestTail: false,
                requestScrollToBottom: !IsEffectivelyFrozen,
                live: false,
                pendingCountOnApplied: 0).ConfigureAwait(false);
            if (!applied)
            {
                // ACK Held/Unavailable：initial/latest 不推进游标/状态，下一次显式请求重试。
                return;
            }

            SetNeedsBaseline(false);
            SetHasLoadedFromCore(true);
        }
        finally
        {
            await SetBusyAsync(false).ConfigureAwait(false);
        }
    }

    /// <summary>
    /// 冻结/历史结束后恢复跟随：直接读最新有界窗口（最多 Capacity 条），以 ID 有界、
    /// 不重放中间画面；成功发表后 pending 才归零。若仍在浏览/暂停则不会调用。
    /// </summary>
    private async Task ReloadLatestWindowLockedAsync(int generation)
    {
        if (_disposed || generation != Volatile.Read(ref _generation) || !CanUseCore())
        {
            return;
        }

        var language = CurrentLanguage;
        await SetBusyAsync(true).ConfigureAwait(false);
        try
        {
            List<LogRow> batch;
            try
            {
                batch = await _coreHost
                    .QueryLogsLatestAsync(LevelMin, null, _state.Capacity, language)
                    .ConfigureAwait(false);
            }
            catch (Exception ex)
            {
                await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
                return;
            }

            if (_disposed || generation != Volatile.Read(ref _generation))
            {
                return;
            }

            var working = new LogViewState(_state.Capacity);
            working.AddDatabaseRows(batch, LogRetentionDirection.KeepNewestIds);
            var stashRows = await ReadStashRowsAsync(language).ConfigureAwait(false);
            if (stashRows.Count > 0)
            {
                working.MergeStashRows(stashRows);
            }

            var applied = await PublishWorkingWindowAsync(
                generation,
                working,
                MaxDatabaseId(batch),
                rowsReadForAbort: 0,
                countReadRowsOnAbort: false).ConfigureAwait(false);
            if (!applied)
            {
                // 重新暂停/选字/代次变化：保留原窗口、observed/pending，不提交 latest working。
                return;
            }

            SetNeedsBaseline(false);
            SetHasLoadedFromCore(true);
        }
        finally
        {
            await SetBusyAsync(false).ConfigureAwait(false);
        }
    }

    /// <summary>
    /// 语言切换只重读当前窗口已覆盖的数据库 ID 区间，不跳到最新；区间外行由后续 tail 处理。
    /// 暂存行按新语言重建，保持窗口 ID 范围和（数据库未变时的）行数。
    /// </summary>
    private async Task ReloadLanguageWindowLockedAsync(string language, int generation)
    {
        var minId = _state.FirstDatabaseId;
        var maxId = _state.LastDatabaseId;
        var replacement = new List<LogRow>();
        if (minId > 0 && maxId >= minId)
        {
            var after = minId - 1;
            var pages = 0;
            while (pages < MaxReadPagesPerDrain && after < maxId)
            {
                if (_disposed || generation != Volatile.Read(ref _generation))
                {
                    return;
                }

                List<LogRow> batch;
                try
                {
                    batch = await _coreHost
                        .QueryLogsAfterIdAsync(after, LevelMin, null, QueryPageSize, language)
                        .ConfigureAwait(false);
                }
                catch (Exception ex)
                {
                    await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
                    return;
                }

                if (_disposed || generation != Volatile.Read(ref _generation))
                {
                    return;
                }

                if (batch.Count == 0)
                {
                    break;
                }

                var progressed = false;
                foreach (var row in batch)
                {
                    if (row is null || row.Id <= after)
                    {
                        continue;
                    }

                    after = row.Id;
                    progressed = true;
                    if (row.Id <= maxId)
                    {
                        replacement.Add(row);
                    }
                }

                if (!progressed)
                {
                    break;
                }

                pages++;
                if (batch.Count < QueryPageSize)
                {
                    break;
                }
            }
        }

        if (_disposed || generation != Volatile.Read(ref _generation))
        {
            return;
        }

        var working = _state.Clone();
        if (minId > 0 && maxId >= minId)
        {
            working.ReplaceDatabaseRowsInRange(minId, maxId, replacement);
        }

        var stashRows = await ReadStashRowsAsync(language).ConfigureAwait(false);
        working.ClearTemporaryRows();
        if (stashRows.Count > 0)
        {
            working.MergeStashRows(stashRows);
        }

        await PublishExplicitWindowAsync(
            working,
            generation,
            newMaxId: null,
            requestTail: false,
            requestScrollToBottom: false,
            live: false,
            pendingCountOnApplied: null).ConfigureAwait(false);
    }

    private async Task LoadStashOnlyLockedAsync(int generation)
    {
        if (_disposed)
        {
            return;
        }

        var stashRows = await ReadStashRowsAsync(CurrentLanguage).ConfigureAwait(false);
        var working = new LogViewState(_state.Capacity);
        working.MergeStashRows(stashRows);

        var applied = await PublishExplicitWindowAsync(
            working,
            generation,
            newMaxId: 0,
            requestTail: false,
            requestScrollToBottom: !IsEffectivelyFrozen,
            live: false,
            pendingCountOnApplied: 0).ConfigureAwait(false);
        if (!applied)
        {
            return;
        }

        _observedId = 0;
        SetNeedsBaseline(false);
        SetHasLoadedFromCore(false);
    }

    private async Task TailOnceAsync()
    {
        if (_disposed || _suspended || Volatile.Read(ref _trackingStartedFlag) == 0)
        {
            return;
        }

        if (!await TryEnterGateAsync().ConfigureAwait(false))
        {
            return;
        }

        try
        {
            await TailOnceCoreAsync().ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
        }
        finally
        {
            _gate.Release();
        }
    }

    private async Task TailOnceCoreAsync()
    {
        if (_disposed)
        {
            return;
        }

        if (NeedsBaseline)
        {
            await PrimeBaselineAsync().ConfigureAwait(false);
        }

        if (!CanUseCore())
        {
            await MergeNewStashAsync().ConfigureAwait(false);
            return;
        }

        if (!HasLoadedFromCore)
        {
            var generation = Volatile.Read(ref _generation);
            await ReloadLatestLockedAsync(generation).ConfigureAwait(false);
            return;
        }

        await CatchUpAsync().ConfigureAwait(false);
    }

    /// <summary>
    /// 单次有界后台 drain。live 路径先把整段 after-ID 页读入隔离 buffer，
    /// 在克隆窗口上合并并只发表一次；发表回调内再次确认仍在跟随后才替换拥有者状态/游标。
    /// 冻结/浏览路径不读取进窗口，只推进观察游标并按行累计 pending。
    /// </summary>
    private async Task CatchUpAsync()
    {
        var generation = Volatile.Read(ref _generation);
        if (_projectionInvalid
            && _documentPublisher is null
            && !await RecoverProjectionAsync(generation).ConfigureAwait(false))
        {
            return;
        }

        if (!IsFollowingLiveView)
        {
            await CatchUpFrozenObservationAsync(generation).ConfigureAwait(false);
            return;
        }

        var cursor = _lastId;
        var pages = 0;
        var staged = new Queue<LogRow>();
        var stagedRowsRead = 0;
        var stagedMaxId = cursor;

        while (pages < MaxReadPagesPerDrain)
        {
            if (_disposed || generation != Volatile.Read(ref _generation))
            {
                return;
            }

            List<LogRow> batch;
            try
            {
                batch = await _coreHost
                    .QueryLogsAfterIdAsync(cursor, LevelMin, null, QueryPageSize, CurrentLanguage)
                    .ConfigureAwait(false);
            }
            catch (Exception ex)
            {
                // 查询失败：不提交任何已读页，下次 poll 从原游标重试。
                await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
                return;
            }

            if (_disposed || generation != Volatile.Read(ref _generation))
            {
                return;
            }

            if (batch.Count == 0)
            {
                break;
            }

            var pageStart = cursor;
            foreach (var row in batch)
            {
                if (row is null || row.Id <= 0 || row.Id <= cursor)
                {
                    continue;
                }

                staged.Enqueue(row);
                stagedRowsRead++;
                cursor = row.Id;
                if (row.Id > stagedMaxId)
                {
                    stagedMaxId = row.Id;
                }

                // only the highest-ID (newest) bounded window is needed; pages are ID-ordered.
                while (staged.Count > _state.Capacity)
                {
                    staged.Dequeue();
                }
            }

            if (cursor == pageStart)
            {
                break;
            }

            pages++;
            if (batch.Count < QueryPageSize)
            {
                break;
            }
        }

        if (_disposed || generation != Volatile.Read(ref _generation))
        {
            return;
        }

        if (staged.Count > 0)
        {
            await PublishLiveStagedAsync(
                generation,
                staged.ToList(),
                stagedMaxId,
                stagedRowsRead).ConfigureAwait(false);
        }

        if (pages >= MaxReadPagesPerDrain)
        {
            // 仍有积压：保持有界单次 drain，安排下一次合并发布。
            SignalTail();
        }
    }

    private async Task CatchUpFrozenObservationAsync(int generation)
    {
        if (!CanUseCore())
        {
            await CountPendingStashRowsAsync(generation).ConfigureAwait(false);
            await PublishPendingCountAsync(generation).ConfigureAwait(false);
            return;
        }

        var cursor = Math.Max(_lastId, _observedId);
        var pages = 0;
        var rowsRead = 0;
        while (pages < MaxReadPagesPerDrain)
        {
            if (_disposed || generation != Volatile.Read(ref _generation))
            {
                return;
            }

            List<LogRow> batch;
            try
            {
                batch = await _coreHost
                    .QueryLogsAfterIdAsync(cursor, LevelMin, null, QueryPageSize, CurrentLanguage)
                    .ConfigureAwait(false);
            }
            catch (Exception ex)
            {
                await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
                return;
            }

            if (_disposed || generation != Volatile.Read(ref _generation))
            {
                return;
            }

            if (batch.Count == 0)
            {
                break;
            }

            var progressed = false;
            foreach (var row in batch)
            {
                if (row is null || row.Id <= 0 || row.Id <= cursor)
                {
                    continue;
                }

                cursor = row.Id;
                progressed = true;
                rowsRead++;
            }

            if (!progressed)
            {
                break;
            }

            pages++;
            if (batch.Count < QueryPageSize)
            {
                break;
            }
        }

        if (_disposed || generation != Volatile.Read(ref _generation))
        {
            return;
        }

        if (rowsRead > 0)
        {
            _pendingRows += rowsRead;
        }

        _observedId = Math.Max(_observedId, cursor);
        await CountPendingStashRowsAsync(generation).ConfigureAwait(false);
        await PublishPendingCountAsync(generation).ConfigureAwait(false);

        if (pages >= MaxReadPagesPerDrain)
        {
            SignalTail();
        }
    }

    /// <summary>
    /// 在克隆窗口上合并 staged 行，然后走统一的 commit-with-rechecked-follow 发表原语。
    /// </summary>
    private async Task<bool> PublishLiveStagedAsync(
        int generation,
        List<LogRow> staged,
        long stagedMaxId,
        int rowsReadForAbort)
    {
        if (_disposed || generation != Volatile.Read(ref _generation))
        {
            return false;
        }

        var working = _state.Clone();
        working.AddDatabaseRows(staged, LogRetentionDirection.KeepNewestIds);
        return await PublishWorkingWindowAsync(
            generation,
            working,
            stagedMaxId,
            rowsReadForAbort,
            countReadRowsOnAbort: true).ConfigureAwait(false);
    }

    /// <summary>
    /// 唯一的状态+投影提交原语（live merge 与 latest replace 共用）：
    /// worker 已构造好 working 窗口；UI 回调内再次确认跟随/代次后才应用并提交。
    /// 冻结竞态时丢弃 working，可按需把已读行计入 pending；绝不改已发布窗口/游标。
    /// </summary>
    private async Task<bool> PublishWorkingWindowAsync(
        int generation,
        LogViewState working,
        long newMaxId,
        int rowsReadForAbort,
        bool countReadRowsOnAbort)
    {
        if (_disposed || generation != Volatile.Read(ref _generation))
        {
            return false;
        }

        if (_projectionInvalid && _documentPublisher is null)
        {
            if (!await RecoverProjectionAsync(generation).ConfigureAwait(false))
            {
                return false;
            }
        }

        var target = working.BuildVisible(_activeCriteria);
        var outcome = await PublishTargetAsync(
            target: target,
            generation: generation,
            live: true,
            follow: IsFollowingLiveView,
            loadedCount: working.Count,
            requestTail: true,
            requestScrollToBottom: false,
            pendingCountOnApplied: 0,
            cancellationToken: _lifetime.Token).ConfigureAwait(false);

        if (outcome.Result == LogProjectionResult.Applied)
        {
            _projectionInvalid = false;
            _state = working;
            _lastId = newMaxId;
            _observedId = Math.Max(_observedId, newMaxId);
            _committedRows = target;
            _pendingRows = 0;
            _pendingStashKeys.Clear();
            return true;
        }

        if (outcome.Result == LogProjectionResult.Held
            && !outcome.Stale
            && countReadRowsOnAbort)
        {
            _observedId = Math.Max(_observedId, newMaxId);
            _pendingRows += rowsReadForAbort;
            await PublishPendingCountAsync(generation).ConfigureAwait(false);
        }

        return false;
    }

    /// <summary>
    /// 显式换窗（initial/latest/older/locale/stash）的可回滚提交：
    /// 先在 working 窗口上构造目标，ACK Applied 后才替换拥有者状态。
    /// </summary>
    private async Task<bool> PublishExplicitWindowAsync(
        LogViewState working,
        int generation,
        long? newMaxId,
        bool requestTail,
        bool requestScrollToBottom,
        bool live,
        int? pendingCountOnApplied)
    {
        if (_projectionInvalid && _documentPublisher is null)
        {
            if (!await RecoverProjectionAsync(generation).ConfigureAwait(false))
            {
                return false;
            }
        }

        var target = working.BuildVisible(_activeCriteria);
        var outcome = await PublishTargetAsync(
            target: target,
            generation: generation,
            live: live,
            follow: IsFollowingLiveView,
            loadedCount: working.Count,
            requestTail: requestTail,
            requestScrollToBottom: requestScrollToBottom,
            pendingCountOnApplied: pendingCountOnApplied ?? _pendingRows,
            cancellationToken: _lifetime.Token).ConfigureAwait(false);

        if (outcome.Result != LogProjectionResult.Applied)
        {
            return false;
        }

        _projectionInvalid = false;
        _state = working;
        if (newMaxId is { } maxId)
        {
            _lastId = maxId;
            _observedId = Math.Max(_observedId, maxId);
        }

        _committedRows = target;
        if (pendingCountOnApplied is { } pending)
        {
            _pendingRows = pending;
            if (pending == 0)
            {
                _pendingStashKeys.Clear();
            }
        }

        return true;
    }

    /// <summary>UI 回调异常后，从真实 Items 重建“上次已提交投影”，再按状态差量恢复。</summary>
    private async Task<bool> RecoverProjectionAsync(int generation)
    {
        if (_documentPublisher is not null)
        {
            // 文档渲染器接管后 Items 不是显示投影，禁止用 Items 反推范围表。
            return false;
        }

        if (!await CaptureCommittedRowsAsync(generation).ConfigureAwait(false))
        {
            return false;
        }

        return await PublishProjectionAsync(
            generation,
            publishRows: true,
            requestTail: false,
            requestScrollToBottom: false).ConfigureAwait(false);
    }

    private async Task<bool> CaptureCommittedRowsAsync(int generation)
    {
        if (_documentPublisher is not null)
        {
            // 真实文档路径的 Items 不是显示来源，不能据此恢复范围表。
            return false;
        }

        List<LogRow>? captured = null;
        try
        {
            await _uiDispatcher.InvokeAsync(() =>
            {
                if (_disposed || generation != Volatile.Read(ref _generation))
                {
                    return;
                }

                captured = Items.ToList();
            }).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            _logger?.LogDebug(ex, "Failed to capture the published log projection.");
            return false;
        }

        if (captured is null || _disposed || generation != Volatile.Read(ref _generation))
        {
            return false;
        }

        _committedRows = captured;
        _projectionInvalid = false;
        return true;
    }

    private sealed class ProjectionDelta
    {
        public List<int> RemoveIndices { get; } = new();
        public List<(int Index, LogRow Row, bool Replace)> Operations { get; } = new();

        public bool HasChanges => RemoveIndices.Count > 0 || Operations.Count > 0;
    }

    private readonly struct PublicationOutcome
    {
        public PublicationOutcome(LogProjectionResult result, bool stale)
        {
            Result = result;
            Stale = stale;
        }

        public LogProjectionResult Result
        {
            get;
        }
        public bool Stale
        {
            get;
        }
    }

    /// <summary>
    /// 后台拥有者计算有序操作：先按旧投影索引降序移除，再按目标顺序插入/替换。
    /// 不对 UI 集合做 IndexOf/查找，也不 Reset；稳定键是数据库/临时行 ID。
    /// </summary>
    private static ProjectionDelta BuildProjectionDelta(
        IReadOnlyList<LogRow> oldRows,
        IReadOnlyList<LogRow> newRows)
    {
        var delta = new ProjectionDelta();
        var newById = new Dictionary<long, LogRow>(newRows.Count);
        foreach (var row in newRows)
        {
            if (!newById.TryAdd(row.Id, row))
            {
                throw new InvalidOperationException($"Duplicate log row id {row.Id} in projection.");
            }
        }

        // 稳定身份：正数据库 ID 可在同位置替换引用；负数临时 ID 只有同一对象才算保留。
        var retained = new List<LogRow>(oldRows.Count);
        var retainedSet = new HashSet<LogRow>();
        foreach (var row in oldRows)
        {
            if (!newById.TryGetValue(row.Id, out var target))
            {
                continue;
            }

            if (row.Id < 0 && !ReferenceEquals(row, target))
            {
                continue;
            }

            retained.Add(row);
            retainedSet.Add(row);
        }

        // 共同 ID 的相对顺序必须与目标一致；时间戳/临时 ID 重绑导致乱序时全量替换，
        // 避免中间 Insert 与同 ID 旧行并存造成重复。
        var retainedIndex = 0;
        for (var i = 0; i < newRows.Count && retainedIndex < retained.Count; i++)
        {
            if (newRows[i].Id == retained[retainedIndex].Id)
            {
                retainedIndex++;
            }
        }

        if (retainedIndex != retained.Count)
        {
            return BuildFullReplacementDelta(delta, oldRows, newRows);
        }

        for (var i = oldRows.Count - 1; i >= 0; i--)
        {
            if (!retainedSet.Contains(oldRows[i]))
            {
                delta.RemoveIndices.Add(i);
            }
        }

        var oldIndex = 0;
        for (var i = 0; i < newRows.Count; i++)
        {
            var target = newRows[i];
            if (oldIndex < retained.Count && retained[oldIndex].Id == target.Id)
            {
                if (!ReferenceEquals(retained[oldIndex], target))
                {
                    delta.Operations.Add((i, target, Replace: true));
                }

                oldIndex++;
            }
            else
            {
                delta.Operations.Add((i, target, Replace: false));
            }
        }

        var insertCount = 0;
        foreach (var operation in delta.Operations)
        {
            if (!operation.Replace)
            {
                insertCount++;
            }
        }

        if (oldRows.Count - delta.RemoveIndices.Count + insertCount != newRows.Count)
        {
            return BuildFullReplacementDelta(delta, oldRows, newRows);
        }

        return delta;
    }

    private static ProjectionDelta BuildFullReplacementDelta(
        ProjectionDelta delta,
        IReadOnlyList<LogRow> oldRows,
        IReadOnlyList<LogRow> newRows)
    {
        delta.RemoveIndices.Clear();
        delta.Operations.Clear();
        for (var i = oldRows.Count - 1; i >= 0; i--)
        {
            delta.RemoveIndices.Add(i);
        }

        for (var i = 0; i < newRows.Count; i++)
        {
            delta.Operations.Add((i, newRows[i], Replace: false));
        }

        return delta;
    }

    private static void ApplyProjectionDelta(
        ObservableCollection<LogRow> items,
        ProjectionDelta delta)
    {
        foreach (var index in delta.RemoveIndices)
        {
            items.RemoveAt(index);
        }

        foreach (var operation in delta.Operations)
        {
            if (operation.Replace)
            {
                items[operation.Index] = operation.Row;
            }
            else
            {
                items.Insert(operation.Index, operation.Row);
            }
        }
    }

    /// <summary>两类发表共用的目标提交入口：headless Items 或已附加文档发布器。</summary>
    private async Task<PublicationOutcome> PublishTargetAsync(
        List<LogRow> target,
        int generation,
        bool live,
        bool follow,
        int loadedCount,
        bool requestTail,
        bool requestScrollToBottom,
        int pendingCountOnApplied,
        CancellationToken cancellationToken,
        LogFilterCriteria? requestedFilter = null)
    {
        var publisher = _documentPublisher;
        return publisher is null
            ? await PublishTargetToItemsAsync(
                target,
                generation,
                live,
                loadedCount,
                requestTail,
                requestScrollToBottom,
                pendingCountOnApplied,
                requestedFilter).ConfigureAwait(false)
            : await PublishTargetToDocumentAsync(
                publisher,
                target,
                generation,
                live,
                follow,
                loadedCount,
                pendingCountOnApplied,
                cancellationToken,
                requestedFilter).ConfigureAwait(false);
    }

    private async Task<PublicationOutcome> PublishTargetToItemsAsync(
        List<LogRow> target,
        int generation,
        bool live,
        int loadedCount,
        bool requestTail,
        bool requestScrollToBottom,
        int pendingCountOnApplied,
        LogFilterCriteria? requestedFilter)
    {
        var delta = BuildProjectionDelta(_committedRows, target);
        var applied = false;
        var held = false;
        var stale = false;
        try
        {
            await _uiDispatcher.InvokeLowPriorityAsync(() =>
            {
                if (_disposed)
                {
                    return;
                }

                if (!IsCurrentProjection(generation, requestedFilter))
                {
                    stale = true;
                    return;
                }

                if (live && !IsFollowingLiveView)
                {
                    held = true;
                    return;
                }

                ApplyProjectionDelta(Items, delta);
                _uiProjectionSnapshot = target;
                _uiProjectionLanguage = CurrentLanguage;
                LoadedCount = loadedCount;
                VisibleCount = target.Count;
                PendingLogCount = pendingCountOnApplied;
                ErrorMessage = "";
                ErrorDetail = null;
                SelectAllCmd.NotifyCanExecuteChanged();
                DeselectAllCmd.NotifyCanExecuteChanged();

                if (delta.HasChanges && !IsEffectivelyFrozen)
                {
                    if (requestScrollToBottom)
                    {
                        ScrollToBottomRequested?.Invoke(this, EventArgs.Empty);
                    }
                    else if (requestTail)
                    {
                        TailRequested?.Invoke(this, EventArgs.Empty);
                    }
                }

                applied = true;
            }).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            _projectionInvalid = true;
            _logger?.LogDebug(ex, "Failed to publish the log projection to Items.");
            return new PublicationOutcome(LogProjectionResult.Unavailable, stale: false);
        }

        if (applied)
        {
            return new PublicationOutcome(LogProjectionResult.Applied, stale: false);
        }

        if (stale)
        {
            return new PublicationOutcome(LogProjectionResult.Held, stale: true);
        }

        return new PublicationOutcome(
            held ? LogProjectionResult.Held : LogProjectionResult.Unavailable,
            stale: false);
    }

    /// <summary>
    /// 文档发布：在 UI 线程重核代次/跟随并调用发布器，但 ACK 在 UI 回调外等待。
    /// ACK Applied 是显示线性化点：即使代次在途推进也提交；close/cancel 后不提交。
    /// </summary>
    private async Task<PublicationOutcome> PublishTargetToDocumentAsync(
        Func<LogDocumentPublication, CancellationToken, Task<LogProjectionResult>> publisher,
        List<LogRow> target,
        int generation,
        bool live,
        bool follow,
        int loadedCount,
        int pendingCountOnApplied,
        CancellationToken cancellationToken,
        LogFilterCriteria? requestedFilter)
    {
        if (_disposed)
        {
            return new PublicationOutcome(LogProjectionResult.Unavailable, stale: false);
        }

        var publication = new LogDocumentPublication(
            target,
            CurrentLanguage,
            generation,
            live,
            follow)
        {
            RequestedFilter = requestedFilter
        };
        Task<LogProjectionResult>? ack = null;
        var sent = false;
        var stale = false;
        var held = false;
        Exception? sendError = null;

        try
        {
            await _uiDispatcher.InvokeAsync(() =>
            {
                if (_disposed || cancellationToken.IsCancellationRequested)
                {
                    return;
                }

                if (!IsCurrentProjection(generation, requestedFilter))
                {
                    stale = true;
                    return;
                }

                var currentFollow = IsFollowingLiveView;
                if (live && !currentFollow)
                {
                    held = true;
                    return;
                }

                var effective = publication with { Follow = currentFollow };
                try
                {
                    ack = publisher(effective, cancellationToken);
                    sent = true;
                }
                catch (Exception ex)
                {
                    sendError = ex;
                }
            }).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            _logger?.LogDebug(ex, "Failed to invoke the log document publisher.");
            return new PublicationOutcome(LogProjectionResult.Unavailable, stale: false);
        }

        if (sendError is not null)
        {
            _logger?.LogDebug(sendError, "The log document publisher threw before returning an ACK.");
            return new PublicationOutcome(LogProjectionResult.Unavailable, stale: false);
        }

        if (!sent || ack is null)
        {
            if (stale)
            {
                return new PublicationOutcome(LogProjectionResult.Held, stale: true);
            }

            return new PublicationOutcome(
                held ? LogProjectionResult.Held : LogProjectionResult.Unavailable,
                stale: false);
        }

        LogProjectionResult result;
        try
        {
            result = await ack.ConfigureAwait(false);
        }
        catch (OperationCanceledException)
        {
            return new PublicationOutcome(LogProjectionResult.Unavailable, stale: false);
        }
        catch (Exception ex)
        {
            _logger?.LogDebug(ex, "The log document publisher ACK failed.");
            return new PublicationOutcome(LogProjectionResult.Unavailable, stale: false);
        }

        if (_disposed || cancellationToken.IsCancellationRequested)
        {
            // 关闭/取消后不能再用迟到的 ACK 推进游标或投影。
            return new PublicationOutcome(LogProjectionResult.Unavailable, stale: false);
        }

        if (result != LogProjectionResult.Applied)
        {
            return new PublicationOutcome(result, stale: false);
        }

        _projectionInvalid = false;
        _uiProjectionSnapshot = target;
        _uiProjectionLanguage = publication.Language;
        try
        {
            await _uiDispatcher.InvokeAsync(() =>
            {
                if (_disposed)
                {
                    return;
                }

                // 不按 generation 丢弃：Applied 是已开始显示的线性化点，后续请求在 gate 后发表。
                _uiProjectionSnapshot = target;
                _uiProjectionLanguage = publication.Language;
                LoadedCount = loadedCount;
                VisibleCount = target.Count;
                PendingLogCount = pendingCountOnApplied;
                ErrorMessage = "";
                ErrorDetail = null;
                SelectAllCmd.NotifyCanExecuteChanged();
                DeselectAllCmd.NotifyCanExecuteChanged();
            }).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            _logger?.LogDebug(ex, "Failed to update log counters after document ACK.");
        }

        return new PublicationOutcome(LogProjectionResult.Applied, stale: false);
    }

    /// <summary>
    /// 唯一 UI 发表入口：持 _gate 的后台拥有者已算好目标投影与有序操作，
    /// 一个 awaited 低优先级回调内应用；成功后 worker 才把 _committedRows 推进到目标。
    /// </summary>
    private async Task<bool> PublishProjectionAsync(
        int generation,
        bool publishRows,
        bool requestTail,
        bool requestScrollToBottom,
        bool live = false,
        bool invalidateOnFailure = false,
        LogFilterCriteria? requestedFilter = null)
    {
        if (!IsCurrentProjection(generation, requestedFilter))
        {
            return false;
        }

        if (_projectionInvalid)
        {
            if (_documentPublisher is null)
            {
                if (!await RecoverProjectionAsync(generation).ConfigureAwait(false))
                {
                    return false;
                }

                if (!publishRows)
                {
                    return true;
                }
            }
            else
            {
                // 真实文档路径不能从 Items 恢复；下一次完整目标 ACK Applied 才重新对齐。
            }
        }

        var loadedCount = _state.Count;
        var resetPending = publishRows && IsFollowingLiveView;
        var pendingCount = resetPending ? 0 : _pendingRows;

        if (!publishRows)
        {
            await PublishPendingCountAsync(generation).ConfigureAwait(false);
            return true;
        }

        var target = _state.BuildVisible(requestedFilter ?? _activeCriteria);
        var outcome = await PublishTargetAsync(
            target: target,
            generation: generation,
            live: live,
            follow: IsFollowingLiveView,
            loadedCount: loadedCount,
            requestTail: requestTail,
            requestScrollToBottom: requestScrollToBottom,
            pendingCountOnApplied: pendingCount,
            cancellationToken: _lifetime.Token,
            requestedFilter: requestedFilter).ConfigureAwait(false);

        if (outcome.Result != LogProjectionResult.Applied)
        {
            if (_documentPublisher is not null && !outcome.Stale && invalidateOnFailure)
            {
                // 删除/清空已写入权威数据库，但文档未确认；禁用记录型操作，
                // 下一次完整目标 Applied 再恢复对齐（不从 Items 猜测）。
                _projectionInvalid = true;
            }

            return false;
        }

        _projectionInvalid = false;
        _committedRows = target;
        if (resetPending)
        {
            // 只有正确提交到跟随中的实时投影才清 pending；冻结/历史/语言重读保留未读计数。
            _pendingRows = 0;
            _pendingStashKeys.Clear();
        }

        return true;
    }

    /// <summary>冻结/浏览时只更新计数，不触碰 Items 或视口。</summary>
    private async Task PublishPendingCountAsync(int generation)
    {
        var loadedCount = _state.Count;
        var pendingCount = _pendingRows;
        try
        {
            await _uiDispatcher.InvokeLowPriorityAsync(() =>
            {
                if (_disposed || generation != Volatile.Read(ref _generation))
                {
                    return;
                }

                LoadedCount = loadedCount;
                PendingLogCount = pendingCount;
            }).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            _logger?.LogDebug(ex, "Failed to publish pending log count.");
        }
    }

    private bool IsFollowingLiveView
        => AutoScroll && IsScrolledToBottom && !IsEffectivelyFrozen;


    /// <summary>冻结时只按内容身份累计尚未发布的暂存行，不改动固定窗口。</summary>
    private async Task CountPendingStashRowsAsync(int generation)
    {
        if (_stashManager is null || generation != Volatile.Read(ref _generation))
        {
            return;
        }

        var rows = await ReadStashRowsAsync(CurrentLanguage).ConfigureAwait(false);
        if (_disposed || generation != Volatile.Read(ref _generation))
        {
            return;
        }

        foreach (var row in rows)
        {
            if (_state.ContainsContent(row))
            {
                continue;
            }

            if (_pendingStashKeys.Add(LogRowIdentity.ContentKey(row)))
            {
                _pendingRows++;
            }
        }

    }

    private async Task MergeNewStashAsync()
    {
        if (_stashManager is null)
        {
            return;
        }

        var generation = Volatile.Read(ref _generation);
        if (!IsFollowingLiveView)
        {
            await CountPendingStashRowsAsync(generation).ConfigureAwait(false);
            await PublishPendingCountAsync(generation).ConfigureAwait(false);
            return;
        }

        var rows = await ReadStashRowsAsync(CurrentLanguage).ConfigureAwait(false);
        if (rows.Count == 0)
        {
            return;
        }

        var working = _state.Clone();
        var added = working.MergeStashRows(rows);
        if (added <= 0)
        {
            return;
        }

        var published = await PublishExplicitWindowAsync(
            working,
            generation,
            newMaxId: null,
            requestTail: true,
            requestScrollToBottom: false,
            live: true,
            pendingCountOnApplied: 0).ConfigureAwait(false);
        if (!published)
        {
            _pendingRows += added;
            await PublishPendingCountAsync(generation).ConfigureAwait(false);
        }
    }

    private async Task PrimeBaselineAsync()
    {
        if (!CanUseCore())
        {
            return;
        }

        var generation = Volatile.Read(ref _generation);
        var language = CurrentLanguage;
        List<LogRow> latest;
        try
        {
            latest = await _coreHost
                .QueryLogsLatestAsync(LevelMin, null, 1, language)
                .ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
            return;
        }

        if (_disposed || generation != Volatile.Read(ref _generation))
        {
            return;
        }

        var maxId = MaxDatabaseId(latest);
        if (maxId > _lastId)
        {
            _lastId = maxId;
        }

        if (_lastId > _observedId)
        {
            _observedId = _lastId;
        }

        SetNeedsBaseline(false);
        SetHasLoadedFromCore(true);
    }

    private async Task ClearViewEntryAsync(int generation)
    {
        try
        {
            if (!await TryEnterGateAsync().ConfigureAwait(false))
            {
                return;
            }

            try
            {
                if (_disposed || generation != Volatile.Read(ref _generation))
                {
                    return;
                }

                // 保留清空时已知的高水位：下一次 tail 只查询比它更新的日志，
                // 不会把刚清掉的历史重新水合回来。
                var highWater = Math.Max(_lastId, _observedId);
                var coreReady = CanUseCore();
                var baselineFailed = false;
                if (coreReady && highWater == 0)
                {
                    // 还没有任何已应用游标时，清空瞬间先静默读取最新一条把基线钉住：
                    // 之后到达的日志正常显示，清空前的历史不会被重新水合。
                    try
                    {
                        var latest = await _coreHost
                            .QueryLogsLatestAsync(LevelMin, null, 1, CurrentLanguage)
                            .ConfigureAwait(false);
                        highWater = MaxDatabaseId(latest);
                    }
                    catch (Exception ex)
                    {
                        baselineFailed = true;
                        await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
                    }
                }

                _state.Clear();
                _lastId = highWater;
                _observedId = highWater;
                SetNeedsBaseline(coreReady && highWater == 0 && baselineFailed);
                SetHasLoadedFromCore(coreReady);
                _pendingRows = 0;
                _pendingStashKeys.Clear();
                await _uiDispatcher.InvokeAsync(() =>
                {
                    if (!_disposed)
                    {
                        SelectedLogIds.Clear();
                    }
                }).ConfigureAwait(false);
                await PublishProjectionAsync(
                    generation,
                    publishRows: true,
                    requestTail: false,
                    requestScrollToBottom: false,
                    invalidateOnFailure: true).ConfigureAwait(false);
            }
            finally
            {
                _gate.Release();
            }
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
        }
    }

    private async Task DeleteRowsEntryAsync(
        long[] databaseIds,
        long[] temporaryIds,
        bool clearSelection,
        int generation)
    {
        try
        {
            if (databaseIds.Length == 0 && temporaryIds.Length == 0)
            {
                return;
            }

            if (databaseIds.Length > 0 && !CanUseCore())
            {
                await ReportErrorAsync(
                    ErrorDeleteKey,
                    new InvalidOperationException("Core is not ready; database logs cannot be deleted.")).ConfigureAwait(false);
                return;
            }

            if (!await TryEnterGateAsync().ConfigureAwait(false))
            {
                return;
            }

            try
            {
                if (_disposed || generation != Volatile.Read(ref _generation))
                {
                    return;
                }

                if (databaseIds.Length > 0)
                {
                    try
                    {
                        await _coreHost.DeleteLogsByIdsAsync(databaseIds).ConfigureAwait(false);
                    }
                    catch (Exception ex)
                    {
                        await ReportErrorAsync(ErrorDeleteKey, ex).ConfigureAwait(false);
                        return;
                    }
                }

                _state.RemoveDatabaseIds(databaseIds);
                _state.RemoveTemporaryIds(temporaryIds);
                if (clearSelection)
                {
                    await _uiDispatcher.InvokeAsync(() =>
                    {
                        if (!_disposed)
                        {
                            SelectedLogIds.Clear();
                        }
                    }).ConfigureAwait(false);
                }

                await PublishProjectionAsync(
                    generation,
                    publishRows: true,
                    requestTail: false,
                    requestScrollToBottom: false,
                    invalidateOnFailure: true).ConfigureAwait(false);
            }
            finally
            {
                _gate.Release();
            }
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorDeleteKey, ex).ConfigureAwait(false);
        }
    }

    private async Task DeleteAllEntryAsync(int generation)
    {
        if (!CanUseCore())
        {
            return;
        }

        try
        {
            bool cleared;
            try
            {
                cleared = await _coreHost.ClearLogsDbAsync().ConfigureAwait(false);
            }
            catch (Exception ex)
            {
                await ReportErrorAsync(ErrorDeleteKey, ex).ConfigureAwait(false);
                return;
            }

            if (!cleared)
            {
                await ReportErrorAsync(
                    ErrorDeleteKey,
                    new InvalidOperationException("Core refused to clear the logs database.")).ConfigureAwait(false);
                return;
            }

            if (!await TryEnterGateAsync().ConfigureAwait(false))
            {
                return;
            }

            try
            {
                if (_disposed || generation != Volatile.Read(ref _generation))
                {
                    return;
                }

                _state.Clear();
                _lastId = 0;
                _observedId = 0;
                SetNeedsBaseline(false);
                SetHasLoadedFromCore(true);
                _pendingRows = 0;
                _pendingStashKeys.Clear();
                await _uiDispatcher.InvokeAsync(() =>
                {
                    if (!_disposed)
                    {
                        SelectedLogIds.Clear();
                        ErrorMessage = "";
                        ErrorDetail = null;
                    }
                }).ConfigureAwait(false);
                await PublishProjectionAsync(
                    generation,
                    publishRows: true,
                    requestTail: false,
                    requestScrollToBottom: false,
                    invalidateOnFailure: true).ConfigureAwait(false);
            }
            finally
            {
                _gate.Release();
            }
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorDeleteKey, ex).ConfigureAwait(false);
        }
    }

    // Returns true only when a newer non-filter generation interrupted this request before publication.
    private async Task<bool> RefilterAsync(LogFilterCriteria requested)
    {
        try
        {
            if (_disposed || !await TryEnterGateAsync().ConfigureAwait(false))
            {
                return false;
            }

            try
            {
                if (_disposed || !ReferenceEquals(requested, Volatile.Read(ref _pendingCriteria))
                    || (ReferenceEquals(_activeCriteria, requested) && !_projectionInvalid))
                {
                    return false;
                }

                var generation = Volatile.Read(ref _generation);
                var applied = await PublishProjectionAsync(
                    generation,
                    publishRows: true,
                    requestTail: false,
                    requestScrollToBottom: false,
                    requestedFilter: requested).ConfigureAwait(false);

                if (applied || IsCurrentProjection(generation, requested))
                {
                    // Remember a still-current filter even if the document is not mounted yet;
                    // its next successful publication must also use this filter.
                    _activeCriteria = requested;
                    return false;
                }

                // A language/refresh/delete request may have invalidated the publication
                // without changing the keyword. Try again under the new generation.
                return !_disposed && ReferenceEquals(requested, Volatile.Read(ref _pendingCriteria));
            }
            finally
            {
                _gate.Release();
            }
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
            return false;
        }
    }

    private async Task RefreshStatsAsync()
    {
        if (!CanUseCore())
        {
            return;
        }

        try
        {
            var stats = await _coreHost.GetLogsStatsAsync().ConfigureAwait(false);
            await _uiDispatcher.InvokeAsync(() =>
            {
                if (!_disposed)
                {
                    Stats = stats;
                }
            }).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
        }
    }

    private async Task RefreshSourceStatsAsync()
    {
        if (!CanUseCore())
        {
            return;
        }

        try
        {
            var stats = await _coreHost.GetLogsSourceStatsAsync().ConfigureAwait(false);
            await _uiDispatcher.InvokeAsync(() =>
            {
                if (!_disposed)
                {
                    SourceStats = stats;
                }
            }).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
        }
    }

    // -------------------- 导出 --------------------

    private async Task ExportCsvAsync()
    {
        try
        {
            var mainWindow = App.MainWindow;
            if (mainWindow is null)
            {
                _logger?.LogWarning("MainWindow is null, cannot show file picker");
                await ReportErrorAsync(
                    ErrorExportKey,
                    new InvalidOperationException("MainWindow is not available.")).ConfigureAwait(false);
                return;
            }

            var savePicker = new FileSavePicker();
            var windowHandle = WindowNative.GetWindowHandle(mainWindow);
            InitializeWithWindow.Initialize(savePicker, windowHandle);
            savePicker.SuggestedStartLocation = PickerLocationId.DocumentsLibrary;
            savePicker.SuggestedFileName = $"logs_{DateTime.Now:yyyyMMdd_HHmmss}";
            savePicker.FileTypeChoices.Add(LocalizeResourceKey(ExportCsvFileTypeKey), new List<string> { ".csv" });
            savePicker.FileTypeChoices.Add(LocalizeResourceKey(ExportAllFileTypesKey), new List<string> { "." });

            var file = await savePicker.PickSaveFileAsync();
            if (file is null)
            {
                return;
            }

            // 文档宿主不会填充 Items；导出必须使用最后一次成功发表的投影及语言。
            var csv = BuildCsvContent(_uiProjectionSnapshot);
            var utf8WithBom = new UTF8Encoding(encoderShouldEmitUTF8Identifier: true);
            await File.WriteAllTextAsync(file.Path, csv, utf8WithBom);

            _logger?.LogInformation("Logs exported to: {Path}", file.Path);
            await _uiDispatcher.InvokeAsync(() =>
            {
                if (!_disposed)
                {
                    ErrorMessage = "";
                    ErrorDetail = null;
                }
            }).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            _logger?.LogError(ex, "Failed to export logs to CSV");
            await ReportErrorAsync(ErrorExportKey, ex).ConfigureAwait(false);
        }
    }

    /// <summary>
    /// 取简单本地化资源值（无格式化参数）。键缺失时返回键本身，绝不回退硬编码中英文。
    /// </summary>
    private static string LocalizeResourceKey(string key)
    {
        try
        {
            var value = Localizer.Get().GetLocalizedString(key);
            return string.IsNullOrWhiteSpace(value) || string.Equals(value, key, StringComparison.Ordinal)
                ? key
                : value;
        }
        catch
        {
            return key;
        }
    }

    /// <summary>导出当前可见行；消息使用当前语言的 DisplayMessage，并带 component 列。</summary>
    internal static string BuildCsvContent(IEnumerable<LogRow> rows)
    {
        var builder = new StringBuilder();
        builder.AppendLine("id,time,level,component,category,message,exception");
        foreach (var row in rows)
        {
            builder.AppendLine(string.Join(
                ",",
                row.Id.ToString(CultureInfo.InvariantCulture),
                row.Time.ToString("yyyy-MM-dd HH:mm:ss.fff", CultureInfo.InvariantCulture),
                row.LevelName,
                CsvEscape(row.Component),
                CsvEscape(row.Category),
                CsvEscape(row.DisplayMessage),
                CsvEscape(row.Exception ?? "")));
        }

        return builder.ToString();
    }

    private static string CsvEscape(string? value)
    {
        value ??= string.Empty;
        if (value.Contains('"') || value.Contains(',') || value.Contains('\n') || value.Contains('\r'))
        {
            return "\"" + value.Replace("\"", "\"\"") + "\"";
        }

        return value;
    }

    // -------------------- 语言 / 设置 --------------------

    private async Task InitializeLanguageFromSettingsAsync()
    {
        if (_localSettings is null)
        {
            return;
        }

        try
        {
            var requestVersion = Volatile.Read(ref _explicitLanguageRequests);
            var saved = await _localSettings.ReadSettingAsync<string>("PreferredLanguage").ConfigureAwait(false);
            if (!string.IsNullOrWhiteSpace(saved)
                && requestVersion == Volatile.Read(ref _explicitLanguageRequests))
            {
                await RefreshLanguageFromSettingsAsync(saved, requestVersion).ConfigureAwait(false);
            }
        }
        catch (Exception ex)
        {
            _logger?.LogDebug(ex, "Failed to read PreferredLanguage for the logs page.");
        }
    }

    private void OnLocalSettingChanged(object? sender, string key)
    {
        if (_disposed || _suspended || !string.Equals(key, "PreferredLanguage", StringComparison.Ordinal))
        {
            return;
        }

        _ = RunCommandAsync(async () =>
        {
            var requestVersion = Volatile.Read(ref _explicitLanguageRequests);
            var saved = await _localSettings!.ReadSettingAsync<string>("PreferredLanguage").ConfigureAwait(false);
            if (!string.IsNullOrWhiteSpace(saved))
            {
                await RefreshLanguageFromSettingsAsync(saved, requestVersion).ConfigureAwait(false);
            }
        }, ErrorLoadKey);
    }

    internal static string NormalizeLanguageTag(string? language)
    {
        if (string.IsNullOrWhiteSpace(language))
        {
            return "en-US";
        }

        var trimmed = language.Trim();
        if (trimmed.Equals("en", StringComparison.OrdinalIgnoreCase)
            || trimmed.StartsWith("en-", StringComparison.OrdinalIgnoreCase))
        {
            return "en-US";
        }

        // 与 Rust 侧 normalize_lang_code 保持一致：zh / zh-Hans / zh-* 都落到 zh-CN。
        if (trimmed.Equals("zh", StringComparison.OrdinalIgnoreCase)
            || trimmed.StartsWith("zh-", StringComparison.OrdinalIgnoreCase))
        {
            return "zh-CN";
        }

        return trimmed;
    }

    /// <summary>
    /// 暂存日志按当前语言选择显示消息（纯函数，便于 headless 测试）。
    /// 中文优先 zh-CN，缺失时回退 Message；英文优先 en，缺失时回退 Message。
    /// </summary>
    internal static string SelectStashMessage(LogEntry entry, string language)
    {
        ArgumentNullException.ThrowIfNull(entry);
        if (language.StartsWith("zh", StringComparison.OrdinalIgnoreCase))
        {
            return string.IsNullOrEmpty(entry.GetMessageZhCn())
                ? entry.Message ?? string.Empty
                : entry.GetMessageZhCn()!;
        }

        return entry.GetMessageEn() ?? entry.Message ?? string.Empty;
    }

    // -------------------- 暂存日志 --------------------

    private Task<List<LogRow>> ReadStashRowsAsync(string language) => _stashManager is null
        ? Task.FromResult(new List<LogRow>())
        : Task.Run(() => ReadStashRows(language));

    private List<LogRow> ReadStashRows(string language)
    {
        if (_stashManager is null)
        {
            return new List<LogRow>();
        }

        try
        {
            var entries = _stashManager.ReadAllLogs();
            var rows = new List<LogRow>(entries.Count);
            foreach (var entry in entries)
            {
                rows.Add(new LogRow
                {
                    Id = entry.Id,
                    Time_Unix = entry.TsUtc,
                    Level = entry.Level,
                    Component = entry.Component,
                    Category = entry.Category,
                    Message = SelectStashMessage(entry, language),
                    Exception = entry.Exception,
                    Props_Json = entry.PropsJson
                });
            }

            return rows;
        }
        catch (Exception ex)
        {
            _logger?.LogDebug(ex, "Failed to read stashed logs.");
            return new List<LogRow>();
        }
    }

    // -------------------- 状态更新辅助 --------------------

    private LogFilterCriteria BuildFilterCriteria()
    {
        return new LogFilterCriteria(
            _filterText,
            _filterStartTime,
            _filterEndTime,
            _filterLevels,
            _filterComponents,
            _filterCategories);
    }

    /// <summary>UI setter 只发布不可变筛选快照；后台 Refilter 读取快照，绝不读取 UI 可变集合。</summary>
    private void SnapshotFilterCriteria()
    {
        Volatile.Write(ref _pendingCriteria, BuildFilterCriteria());
    }

    private Task ScheduleRefilter()
    {
        lock (_filterPumpLock)
        {
            if (_disposed)
            {
                return Task.CompletedTask;
            }

            // A single worker owns the in-flight filter. Setters only replace the pending snapshot.
            return _filterPump ??= Task.Run(DrainFiltersAsync);
        }
    }

    private async Task DrainFiltersAsync()
    {
        while (true)
        {
            var requested = Volatile.Read(ref _pendingCriteria);
            var retry = await RefilterAsync(requested).ConfigureAwait(false);

            lock (_filterPumpLock)
            {
                // Closing this worker and scheduling the next one share the same lock;
                // a request arriving here is either observed by this worker or starts a new one.
                if (_disposed || (!retry && ReferenceEquals(requested, Volatile.Read(ref _pendingCriteria))))
                {
                    _filterPump = null;
                    return;
                }
            }
        }
    }

    private async Task SetBusyAsync(bool busy)
    {
        try
        {
            await _uiDispatcher.InvokeAsync(() =>
            {
                if (!_disposed)
                {
                    IsBusy = busy;
                }
            }).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            _logger?.LogDebug(ex, "Failed to update IsBusy.");
        }
    }

    private async Task ReportErrorAsync(string resourceKey, Exception exception)
    {
        _logger?.LogWarning(exception, "LogsViewModel operation failed: {ResourceKey}", resourceKey);
        System.Diagnostics.Debug.WriteLine($"[LogsViewModel] {resourceKey}: {exception}");
        try
        {
            await _uiDispatcher.InvokeAsync(() =>
            {
                if (_disposed)
                {
                    return;
                }

                ErrorMessage = resourceKey;
                ErrorDetail = exception.Message;
            }).ConfigureAwait(false);
        }
        catch (Exception dispatchException)
        {
            System.Diagnostics.Debug.WriteLine($"[LogsViewModel] Failed to report error: {dispatchException}");
        }
    }

    private async Task NotifyCommandStatesAsync()
    {
        try
        {
            await _uiDispatcher.InvokeAsync(() =>
            {
                if (_disposed)
                {
                    return;
                }

                StartTailCmd.NotifyCanExecuteChanged();
                RefreshLogsCmd.NotifyCanExecuteChanged();
                RefreshStatsCmd.NotifyCanExecuteChanged();
                RefreshSourceStatsCmd.NotifyCanExecuteChanged();
                DeleteAllCmd.NotifyCanExecuteChanged();
                DeleteSelectedCmd.NotifyCanExecuteChanged();
            }).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            _logger?.LogDebug(ex, "Failed to update command states.");
        }
    }

    private async Task RunCommandAsync(Func<Task> operation, string errorKey)
    {
        try
        {
            await operation().ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(errorKey, ex).ConfigureAwait(false);
        }
    }

    private async Task<bool> TryEnterGateAsync()
    {
        try
        {
            await _gate.WaitAsync(_lifetime.Token).ConfigureAwait(false);
            return true;
        }
        catch (OperationCanceledException)
        {
            return false;
        }
        catch (ObjectDisposedException)
        {
            return false;
        }
    }

    private bool CanUseCore() => !_disposed && _coreHost.State == CoreState.Ready;

    private bool CanStartTail() => !_disposed;

    private bool IsPausedFlag => Volatile.Read(ref _pausedFlag) != 0;

    /// <summary>文本选择瞬态冻结；与用户显式 <see cref="IsPaused"/> 相互独立。</summary>
    private bool IsSelectionHeld => Volatile.Read(ref _textSelectionHoldFlag) != 0;

    /// <summary>实时视图冻结：显式暂停或文本选择拖选期间都不写入 Items、不自动跟随。</summary>
    private bool IsEffectivelyFrozen => IsPausedFlag || IsSelectionHeld;

    private bool HasLoadedFromCore => Volatile.Read(ref _hasLoadedFromCoreFlag) != 0;

    private bool NeedsBaseline => Volatile.Read(ref _needsBaselineFlag) != 0;

    private void SetHasLoadedFromCore(bool value) => Volatile.Write(ref _hasLoadedFromCoreFlag, value ? 1 : 0);

    private void SetNeedsBaseline(bool value) => Volatile.Write(ref _needsBaselineFlag, value ? 1 : 0);

    private void ApplyPausedFromUi(bool paused)
    {
        if (_disposed)
        {
            return;
        }

        _isPaused = paused;
        Volatile.Write(ref _pausedFlag, paused ? 1 : 0);

        OnPropertyChanged(nameof(IsPaused));
        StopTailCmd.NotifyCanExecuteChanged();
        StartTailCmd.NotifyCanExecuteChanged();
    }

    private void UnpauseFromUi() => ApplyPausedFromUi(false);

    private void OnSelectedLogIdsChanged(object? sender, NotifyCollectionChangedEventArgs e)
    {
        DeleteSelectedCmd.NotifyCanExecuteChanged();
        SelectAllCmd.NotifyCanExecuteChanged();
        DeselectAllCmd.NotifyCanExecuteChanged();
    }

    // -------------------- 事件 / 定时器 / 生命周期 --------------------

    private void OnPollTimer(object? state) => SignalTail();

    private void EnsureTrackingStarted()
    {
        if (Interlocked.CompareExchange(ref _trackingStartedFlag, 1, 0) != 0)
        {
            return;
        }

        EnsurePollTimer();
    }

    private void EnsurePollTimer()
    {
        lock (_timerLock)
        {
            if (_pollTimer is null && !_disposed && !_suspended && _pollInterval > TimeSpan.Zero)
            {
                _pollTimer = new Timer(OnPollTimer, null, _pollInterval, _pollInterval);
            }
        }
    }

    /// <summary>
    /// 页面离开可视树（但页面实例与 WebView2 文档被保留）时暂停后台读取：
    /// 停掉 1 s 轮询与 200 ms 合并窗口、丢弃在途结果，不销毁宿主/文档。
    /// 恢复后由 <see cref="ResumeTrackingAsync"/> 只补一次最新窗口，不重放离开期间的中间画面。
    /// </summary>
    internal void SuspendTracking()
    {
        _suspended = true;

        var timer = Interlocked.Exchange(ref _pollTimer, null);
        timer?.Dispose();

        lock (_coalesceLock)
        {
            _coalesceTimer?.Dispose();
            _coalesceTimer = null;
            Volatile.Write(ref _coalesceArmed, 0);
        }

        Interlocked.Exchange(ref _tailSignal, 0);
        Interlocked.Increment(ref _generation);
    }

    /// <summary>页面重新可见：恢复轮询并读一次最新窗口（宿主与 Monaco 文档仍存活）。</summary>
    internal Task ResumeTrackingAsync()
    {
        _suspended = false;
        EnsureTrackingStarted();
        EnsurePollTimer();
        return StartTrackingCoreAsync();
    }

    /// <summary>
    /// 生产事件信号按固定 200 ms 窗口合并：首个信号安排一次 drain，窗口内信号只置位；
    /// 每个 drain 只消费一次信号，trailing 信号再安排下一窗口，不无限推迟。
    /// PollOnceAsync 测试接缝仍可立即执行一次 drain。
    /// </summary>
    private void SignalTail()
    {
        if (_disposed || _suspended || Volatile.Read(ref _trackingStartedFlag) == 0)
        {
            return;
        }

        Interlocked.Exchange(ref _tailSignal, 1);
        ArmCoalesceTimer();
    }

    private void ArmCoalesceTimer()
    {
        lock (_coalesceLock)
        {
            if (_disposed || _suspended || Volatile.Read(ref _trackingStartedFlag) == 0)
            {
                return;
            }

            if (Interlocked.CompareExchange(ref _coalesceArmed, 1, 0) != 0)
            {
                return;
            }

            _coalesceTimer?.Dispose();
            _coalesceTimer = new Timer(OnCoalesceTimer, null, CoalesceWindow, Timeout.InfiniteTimeSpan);
        }
    }

    private void OnCoalesceTimer(object? state)
    {
        lock (_coalesceLock)
        {
            _coalesceTimer?.Dispose();
            _coalesceTimer = null;
            Volatile.Write(ref _coalesceArmed, 0);
        }

        if (_disposed)
        {
            return;
        }

        EnsurePumpRunning();
    }

    private void EnsurePumpRunning()
    {
        if (Interlocked.CompareExchange(ref _pumpRunning, 1, 0) != 0)
        {
            return;
        }

        _ = Task.Run(PumpAsync);
    }

    private async Task PumpAsync()
    {
        try
        {
            if (_disposed || _suspended)
            {
                return;
            }

            Interlocked.Exchange(ref _tailSignal, 0);
            await TailOnceAsync().ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"[LogsViewModel] tail pump error: {ex}");
        }
        finally
        {
            Volatile.Write(ref _pumpRunning, 0);
            if (!_disposed && Volatile.Read(ref _tailSignal) == 1)
            {
                ArmCoalesceTimer();
            }
        }
    }

    private void OnCoreStateChanged(CoreState state)
    {
        if (_disposed)
        {
            return;
        }

        if (_suspended)
        {
            // 挂起期间只作废在途查询，不触发新的 Core 读取；恢复时补一次最新窗口。
            Interlocked.Increment(ref _generation);
            return;
        }

        var previous = (CoreState)Interlocked.Exchange(ref _coreStateCode, (int)state);
        _ = NotifyCommandStatesAsync();

        if (state == CoreState.Ready && previous != CoreState.Ready)
        {
            _ = RunCommandAsync(HandleCoreReadyAsync, ErrorLoadKey);
        }
        else if (state != CoreState.Ready)
        {
            // 核心不可用时丢弃所有在途查询结果，避免旧核心数据覆盖当前窗口。
            Interlocked.Increment(ref _generation);
        }
    }

    private async Task HandleCoreReadyAsync()
    {
        if (_suspended)
        {
            return;
        }

        try
        {
            if (!await TryEnterGateAsync().ConfigureAwait(false))
            {
                return;
            }

            try
            {
                if (_disposed)
                {
                    return;
                }

                // 冻结/浏览中不改变已发布视图；回到跟随时再读最新有界窗口。
                if (!IsFollowingLiveView)
                {
                    return;
                }

                var generation = Volatile.Read(ref _generation);
                await ReloadLatestWindowLockedAsync(generation).ConfigureAwait(false);
            }
            finally
            {
                _gate.Release();
            }
        }
        catch (Exception ex)
        {
            await ReportErrorAsync(ErrorLoadKey, ex).ConfigureAwait(false);
        }
    }

    private static long MaxDatabaseId(IEnumerable<LogRow> rows)
    {
        long max = 0;
        foreach (var row in rows)
        {
            if (row.Id > max)
            {
                max = row.Id;
            }
        }

        return max;
    }

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposedFlag, 1) != 0)
        {
            return;
        }

        _disposed = true;
        _lifetime.Cancel();
        Interlocked.Increment(ref _generation);

        // 日志不走事件：没有“日志写入事件”订阅需要解绑（核心文档 4.5.6 约束 1）。

        _coreHost.StateChanged -= OnCoreStateChanged;

        if (_localSettings is not null)
        {
            _localSettings.SettingChanged -= OnLocalSettingChanged;
        }

        SelectedLogIds.CollectionChanged -= OnSelectedLogIdsChanged;

        var timer = Interlocked.Exchange(ref _pollTimer, null);
        timer?.Dispose();

        lock (_coalesceLock)
        {
            _coalesceTimer?.Dispose();
            _coalesceTimer = null;
            Volatile.Write(ref _coalesceArmed, 0);
        }

        TailRequested = null;
        ScrollToBottomRequested = null;
        LoadOlderLogsRequested = null;
    }
}

/// <summary>加载更早日志的事件参数（保留原页面契约）。</summary>
public class LoadOlderLogsEventArgs : EventArgs
{
    public long? OldFirstId
    {
        get; set;
    }

    public long NewFirstId
    {
        get; set;
    }

    public int AddedCount
    {
        get; set;
    }
}
