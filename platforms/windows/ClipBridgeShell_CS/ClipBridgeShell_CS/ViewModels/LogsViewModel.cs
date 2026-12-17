using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Services;

using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;

using NativeLog = global::ClipBridge.Native.LogStore;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Logs page ViewModel: filters, current-window commands and the document state.
/// All data is read from the independent <c>cb_log_store</c>; Core is never
/// queried from this page. Copied text always goes through internal clipboard
/// writes, so log copy never loops back into history.
/// </summary>
public sealed partial class LogsViewModel : CoreAwareViewModel
{
    private enum FrameKind
    {
        None,
        Patch,
        Replace,
    }

    private readonly LogStoreBridge _logs;
    private readonly LogWebViewHost _host;
    private readonly ClipboardAdapter _adapter;
    private readonly PolicyStore _policy;
    private readonly LocalSettingsService _settings;
    private readonly LogDocumentProjection _projection = new();
    private readonly DispatcherQueue? _dispatcher;
    private readonly List<NativeLog.StoredLogEntry> _buffer = new();

    private DispatcherQueueTimer? _tailTimer;
    private int _levelIndex;
    private int _sourceIndex;
    private string _modulePrefix = string.Empty;
    private string _keyword = string.Empty;
    private bool _followTail = true;
    private bool _isActive;
    private bool _isLoaded;
    private bool _isTailing;
    private bool _isFallbackVisible;
    private string _fallbackNotice = string.Empty;
    private string _fallbackText = string.Empty;
    private string _statusText = string.Empty;
    private string _statsText = "日志统计不可用。";
    private bool _pendingFollowView;
    private FrameKind _frameKind;
    private int _frameRemoveHead;
    private string[] _frameAppend = [];
    private bool _needsResync;
    private int _generation;
    private int _resyncAttempts;
    private int _disposed;

    public LogsViewModel(
        CoreLifecycleHost core,
        LogStoreBridge logs,
        LogWebViewHost host,
        ClipboardAdapter adapter,
        PolicyStore policy,
        LocalSettingsService settings)
        : base(core)
    {
        _logs = logs ?? throw new ArgumentNullException(nameof(logs));
        _host = host ?? throw new ArgumentNullException(nameof(host));
        _adapter = adapter ?? throw new ArgumentNullException(nameof(adapter));
        _policy = policy ?? throw new ArgumentNullException(nameof(policy));
        _settings = settings ?? throw new ArgumentNullException(nameof(settings));
        _dispatcher = DispatcherQueue.GetForCurrentThread();
        _host.PageReady += OnHostPageReady;
        _host.Applied += OnHostApplied;
        _host.Rejected += OnHostRejected;
        _host.Interaction += OnHostInteraction;
        _host.IntentReceived += OnHostIntent;
        _host.AvailabilityChanged += OnHostAvailabilityChanged;
        _settings.Changed += OnSettingsChanged;
    }

    /// <summary>Raised for an inspect request; the page shows the read-only detail dialog.</summary>
    public event EventHandler<NativeLog.StoredLogEntry>? InspectRequested;

    /// <summary>Raised for a delete request; the page confirms before calling <see cref="DeleteEntriesAsync"/>.</summary>
    public event EventHandler<IReadOnlyList<long>>? DeleteRequested;

    public string Title => "Logs";

    public int LevelIndex
    {
        get => _levelIndex;
        set => SetProperty(ref _levelIndex, value);
    }

    public int SourceIndex
    {
        get => _sourceIndex;
        set => SetProperty(ref _sourceIndex, value);
    }

    public string ModulePrefix
    {
        get => _modulePrefix;
        set => SetProperty(ref _modulePrefix, value);
    }

    public string Keyword
    {
        get => _keyword;
        set => SetProperty(ref _keyword, value);
    }

    public bool FollowTail
    {
        get => _followTail;
        set
        {
            if (!SetProperty(ref _followTail, value)) return;
            OnPropertyChanged(nameof(FollowingText));
            UpdateTailTimer();
            _pendingFollowView = true;
            TryFlushView();
        }
    }

    public string StatusText
    {
        get => _statusText;
        private set => SetProperty(ref _statusText, value);
    }

    public string StatsText
    {
        get => _statsText;
        private set => SetProperty(ref _statsText, value);
    }

    public string FollowingText => !_followTail
        ? "已暂停跟随（不读取新日志）"
        : _host.IsHeld
            ? "选区冻结实时更新"
            : _host.Following ? "跟随最新日志" : "正在浏览历史";

    public Visibility FallbackVisibility => _isFallbackVisible ? Visibility.Visible : Visibility.Collapsed;

    public string FallbackNotice => _fallbackNotice;

    public string FallbackText => _fallbackText;

    protected override void DisposeCore()
    {
        Interlocked.Exchange(ref _disposed, 1);
        _isActive = false;
        StopTailTimer();
        if (_tailTimer is not null)
        {
            _tailTimer.Tick -= OnTailTick;
            _tailTimer = null;
        }

        _host.PageReady -= OnHostPageReady;
        _host.Applied -= OnHostApplied;
        _host.Rejected -= OnHostRejected;
        _host.Interaction -= OnHostInteraction;
        _host.IntentReceived -= OnHostIntent;
        _host.AvailabilityChanged -= OnHostAvailabilityChanged;
        _settings.Changed -= OnSettingsChanged;
        _host.OnPageDeactivated();
        base.DisposeCore();
    }

    private void OnSettingsChanged(object? sender, HostPreferences preferences)
    {
        if (Volatile.Read(ref _disposed) != 0) return;
        RunOnUi(() =>
        {
            _pendingFollowView = true;
            TryFlushView();
        });
    }

    private void SetStatus(string message) => StatusText = message;
}
