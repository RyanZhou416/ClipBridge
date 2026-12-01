using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Text;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.ViewModels;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Navigation;
using Windows.ApplicationModel.DataTransfer;
using Windows.System;
using WinUI3Localizer;

namespace ClipBridgeShell_CS.Views;

public sealed partial class LogsPage : Page
{
    private static readonly string[] LevelKeys = ["Trace", "Debug", "Info", "Warn", "Error", "Critical", "Unknown"];
    private readonly ILocalizer _localizer;
    private readonly Action<string> _writeClipboard;
    private readonly CancellationTokenSource _lifetime = new();
    private readonly string _profileDirectory;
    private LogDocumentHost? _host;
    private LogDocumentProjection _document = LogDocumentProjection.Empty;
    private LogDocumentInteraction? _pendingInteraction;
    // 页面实例由 Frame 缓存、存活到进程退出：不存在“已拆解”状态。
    // 离开可见区域时的读取/发布由 _suspendedForHide 控制。
    private bool _suspendedForHide;
    private bool _starting;
    private bool _ready;
    private bool _publishing;
    private bool _documentFailed;
    private bool _webHeld;
    private bool _detailHeld;
    private bool _confirming;
    private int _start;
    private int _end;
    private int _caret;
    private long? _anchorId;
    private int _anchorLine;
    private double _anchorOffset;
    private LogRow? _detailsRow;
    private string? _detailsLanguage;

    // 挂起期间发生的语言切换：恢复可见时再补一次读取，避免在后台查询 Core。
    private string? _pendingLanguageWhileSuspended;

    // 页面不可见（导航离开 / 窗口隐藏）后多久释放 WebView2；页面实例与 VM 保留，返回时按需重建。
    private static readonly TimeSpan IdleReclaimAfter = TimeSpan.FromMinutes(5);
    private readonly Microsoft.UI.Dispatching.DispatcherQueueTimer _idleReclaimTimer;
    private readonly LogsPageGate _logsPageGate;
    private bool _isPageVisible;

    public LogsViewModel VM
    {
        get;
    }

    public LogsPage() : this(App.GetService<LogsViewModel>())
    {
    }

    internal LogsPage(LogsViewModel viewModel) : this(viewModel, WriteSystemClipboard)
    {
    }

    internal LogsPage(LogsViewModel viewModel, Action<string> writeClipboard, string? profileDirectory = null)
    {
        VM = viewModel ?? throw new ArgumentNullException(nameof(viewModel));
        _writeClipboard = writeClipboard ?? throw new ArgumentNullException(nameof(writeClipboard));
        _profileDirectory = profileDirectory ?? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
            "ClipBridge", "WebView2", "Logs");
        InitializeComponent();
        // 日志页实例由 Frame 缓存：WebView2 环境/浏览器进程与已加载的 Monaco 文档在会话内常驻。
        // 首开要 0.6–0.8 s，重建一次很贵；代价是常驻内存（页面视觉树 + 浏览器进程 + 文档模型）。
        // 离开页面时只暂停后台读取（见 SuspendForHide），不销毁宿主。
        NavigationCacheMode = NavigationCacheMode.Required;

        // 日志页开关（默认开启）：关闭后隐藏导航项、拒绝导航，并释放本页常驻的 WebView2。
        _logsPageGate = App.GetService<LogsPageGate>();
        _logsPageGate.Changed += OnLogsPageGateChanged;

        // 空闲回收：页面不可见超过 IdleReclaimAfter 后释放浏览器进程（页面/VM 保留）。
        _idleReclaimTimer = DispatcherQueue.CreateTimer();
        _idleReclaimTimer.Interval = IdleReclaimAfter;
        _idleReclaimTimer.IsRepeating = false;
        _idleReclaimTimer.Tick += OnIdleReclaimTick;

        if (App.MainWindow is { } window)
        {
            window.AppWindow.Changed += OnAppWindowChanged;
        }

        _localizer = Localizer.Get();
        LevelFilterFlyout.ViewModel = VM;
        ComponentFilterFlyout.ViewModel = VM;
        CategoryFilterFlyout.ViewModel = VM;
        TimestampFilterFlyout.ViewModel = VM;
        VM.AttachDocumentPublisher(PublishDocumentAsync);
        VM.PropertyChanged += OnViewModelChanged;
        _localizer.LanguageChanged += OnLanguageChanged;
        Loaded += OnPageLoaded;
        Unloaded += OnPageUnloaded;
        SizeChanged += OnPageSizeChanged;
        ActualThemeChanged += OnActualThemeChanged;
        PreviewKeyDown += OnPreviewKeyDown;
        ApplyLocalizedText();
    }

    protected override void OnNavigatedFrom(NavigationEventArgs e)
    {
        base.OnNavigatedFrom(e);
        SuspendForHide();
    }

    private async void OnPageLoaded(object sender, RoutedEventArgs e)
    {
        _isPageVisible = true;
        _idleReclaimTimer.Stop();
        await EnsureHostAndResumeAsync();
    }

    /// <summary>
    /// 确保宿主可用并恢复后台读取。会话内重复进入时宿主与 Monaco 文档仍在，直接复用；
    /// 首次进入、宿主失效或被空闲回收后走 EnsureHostAsync 重建。
    /// </summary>
    private async Task EnsureHostAndResumeAsync()
    {
        _suspendedForHide = false;

        var hostReady = _host is { IsReady: true } || await EnsureHostAsync();
        if (!hostReady)
        {
            return;
        }

        await VM.ResumeTrackingAsync();

        if (_pendingLanguageWhileSuspended is { } pendingLanguage)
        {
            _pendingLanguageWhileSuspended = null;
            await VM.RefreshLanguageAsync(pendingLanguage);
        }
    }

    private void OnPageUnloaded(object sender, RoutedEventArgs e) => SuspendForHide();

    /// <summary>
    /// 页面离开可视树（导航离开或被移出可视树）时暂停后台读取：
    /// 停掉轮询与合并窗口、作废在途结果，但保留 WebView2 宿主与已加载文档，返回时直接复用。
    /// </summary>
    private void SuspendForHide()
    {
        if (_suspendedForHide)
        {
            return;
        }

        _suspendedForHide = true;
        _isPageVisible = false;
        VM.SuspendTracking();

        if (_host is not null)
        {
            _idleReclaimTimer.Stop();
            _idleReclaimTimer.Start();
        }
    }

    /// <summary>空闲回收：页面持续不可见时释放 WebView2（浏览器进程/文档模型），返回时按需重建。</summary>
    private void OnIdleReclaimTick(Microsoft.UI.Dispatching.DispatcherQueueTimer sender, object args)
    {
        if (_isPageVisible || _host is null)
        {
            return;
        }

        CloseHost();
        VM.SuspendTracking();
    }

    /// <summary>设置切换为“禁用日志页”时立即停读并释放常驻宿主（页面实例保留，重新启用后按需重建）。</summary>
    private void OnLogsPageGateChanged(object? sender, bool enabled)
    {
        if (enabled)
        {
            return;
        }

        if (!DispatcherQueue.HasThreadAccess)
        {
            DispatcherQueue.TryEnqueue(() => OnLogsPageGateChanged(sender, enabled));
            return;
        }

        _idleReclaimTimer.Stop();
        SuspendForHide();
        if (_host is not null)
        {
            CloseHost();
        }
    }

    /// <summary>窗口隐藏/最小化时同样暂停读取并安排回收；窗口恢复且本页仍是当前页时再恢复。</summary>
    private void OnAppWindowChanged(AppWindow sender, AppWindowChangedEventArgs args)
    {
        if (!args.DidVisibilityChange && !args.DidPresenterChange)
        {
            return;
        }

        var window = App.MainWindow;
        if (window is null)
        {
            return;
        }

        var windowVisible = window.AppWindow.IsVisible
            && window.AppWindow.Presenter is not OverlappedPresenter { State: OverlappedPresenterState.Minimized };

        if (!windowVisible)
        {
            SuspendForHide();
            return;
        }

        if (!_isPageVisible && ReferenceEquals(Frame?.Content, this))
        {
            _isPageVisible = true;
            _idleReclaimTimer.Stop();
            _ = EnsureHostAndResumeAsync();
        }
    }

    private void CloseHost()
    {
        _ready = false;
        if (_host is not null)
        {
            _host.InteractionReceived -= OnDocumentInteraction;
            _host.IntentReceived -= OnDocumentIntent;
            _host.ErrorReceived -= OnDocumentError;
            _host.Dispose();
            _host = null;
        }
        DocumentSlot.Children.Clear();
        _document = LogDocumentProjection.Empty;
        ClearSelection();
        _anchorId = null;
        _anchorLine = 0;
        _anchorOffset = 0;
        _detailsRow = null;
        _detailsLanguage = null;
    }

    private async Task<bool> EnsureHostAsync()
    {
        if (_ready) return true;
        if (_starting) return false;
        _starting = true;
        _documentFailed = false;
        CloseHost();
        UpdateStatus();
        try
        {
            var browser = new WebView2();
            var host = new LogDocumentHost(browser, Path.Combine(AppContext.BaseDirectory, "Assets", "LogDocument"), _profileDirectory);
            _host = host;
            host.InteractionReceived += OnDocumentInteraction;
            host.IntentReceived += OnDocumentIntent;
            host.ErrorReceived += OnDocumentError;
            var loaded = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            void OnBrowserLoaded(object sender, RoutedEventArgs args) => loaded.TrySetResult();
            browser.Loaded += OnBrowserLoaded;
            try
            {
                DocumentSlot.Children.Add(browser);
                if (!browser.IsLoaded)
                {
                    await loaded.Task.WaitAsync(TimeSpan.FromSeconds(10), _lifetime.Token);
                }
            }
            finally
            {
                browser.Loaded -= OnBrowserLoaded;
            }

            await host.InitializeAsync(_lifetime.Token);
            _ready = ReferenceEquals(host, _host);
            return _ready;
        }
        catch (OperationCanceledException)
        {
            return false;
        }
        catch (Exception ex)
        {
            Debug.WriteLine($"Log document startup failed: {ex.GetType().Name} (0x{ex.HResult:X8})");
            SetDocumentFailure();
            return false;
        }
        finally
        {
            _starting = false;
            UpdateStatus();
        }
    }

    private async Task<LogProjectionResult> PublishDocumentAsync(LogDocumentPublication publication, CancellationToken token)
    {
        var host = _host;
        if (host is null || !_ready || _suspendedForHide || _documentFailed) return LogProjectionResult.Unavailable;
        var old = _document;
        var initialized = host.IsDocumentInitialized;
        var anchorId = _anchorId;
        var levels = LevelKeys.Select(key => L("LogsLevel_" + key)).ToArray();
        _publishing = true;
        try
        {
            var prepared = await Task.Run(() =>
            {
                var projection = LogDocumentProjection.Build(publication.Target, publication.Language, levels, old);
                if (initialized && publication.Live && old.TryGetTailPatch(projection, out var trim, out var append))
                    return (Projection: projection, Lines: append, Patch: true, Trim: trim, AnchorLine: 0);
                return (Projection: projection, Lines: projection.GetLines(), Patch: false, Trim: 0,
                    AnchorLine: anchorId is long id ? projection.FindLine(id) : 0);
            }, token);
            var next = prepared.Projection;
            if (_documentFailed || !ReferenceEquals(_host, host) || !VM.IsCurrentPublication(publication))
                return LogProjectionResult.Unavailable;
            if (publication.Live && (_webHeld || _detailHeld || !VM.AutoScroll || !VM.IsScrolledToBottom || VM.IsPaused))
                return LogProjectionResult.Held;

            var locale = ToEditorLocale(publication.Language);
            LogDocumentUpdate CaptureUpdate()
            {
                var follow = publication.Follow && VM.AutoScroll && VM.IsScrolledToBottom && !VM.IsPaused;
                var anchorLine = follow ? 0 : prepared.AnchorLine;
                if (!follow && anchorLine == 0 && _anchorLine != 0 && next.Count != 0)
                    anchorLine = Math.Clamp(_anchorLine, 1, next.Count);

                return !initialized
                    ? new LogDocumentInitial(prepared.Lines, locale, EditorTheme, follow)
                    : prepared.Patch ? new LogDocumentPatch(prepared.Trim, prepared.Lines, follow, Live: true)
                    : new LogDocumentReplace(prepared.Lines, follow, publication.Live,
                        anchorLine > 0 ? anchorLine : null, anchorLine > 0 ? _anchorOffset : null, locale, EditorTheme);
            }

            var ack = await host.PublishAsync(CaptureUpdate(), token, update =>
            {
                if (_documentFailed || !ReferenceEquals(_host, host) || !VM.IsCurrentPublication(publication))
                    return (update, LogDocumentAck.Unavailable("publish-superseded"));
                if (publication.Live && (_webHeld || _detailHeld || !VM.AutoScroll || !VM.IsScrolledToBottom || VM.IsPaused))
                    return (update, LogDocumentAck.Held(host.Version, "held-before-post"));

                var latest = CaptureUpdate();
                return (latest == update ? update : latest, null);
            });
            if (_documentFailed || !ReferenceEquals(_host, host)) return LogProjectionResult.Unavailable;
            if (ack.Status == LogDocumentAckStatus.Held) return LogProjectionResult.Held;
            if (ack is { Status: LogDocumentAckStatus.Unavailable, Reason: "publish-superseded" })
                return LogProjectionResult.Unavailable;
            if (ack.Status != LogDocumentAckStatus.Applied)
            {
                SetDocumentFailure();
                return LogProjectionResult.Unavailable;
            }

            _document = next;
            if (!prepared.Patch) ClearSelection();
            UpdateDetails();
            return LogProjectionResult.Applied;
        }
        catch (OperationCanceledException) when (token.IsCancellationRequested)
        {
            return LogProjectionResult.Unavailable;
        }
        catch (Exception ex)
        {
            Debug.WriteLine($"Log document publish failed: {ex.GetType().Name} (0x{ex.HResult:X8})");
            SetDocumentFailure();
            return LogProjectionResult.Unavailable;
        }
        finally
        {
            _publishing = false;
            var pending = _pendingInteraction;
            _pendingInteraction = null;
            if (ReferenceEquals(_host, host))
            {
                if (pending is not null && pending.Version == host.Version)
                    OnDocumentInteraction(host, pending);
                UpdateStatus();
            }
        }
    }

    private void OnDocumentError(object? sender, LogDocumentError e)
    {
        if (e.IsFatal) SetDocumentFailure();
    }

    private void SetDocumentFailure()
    {
        _documentFailed = true;
        _ready = false;
        ClearSelection();
        UpdateStatus();
    }

    private void OnDocumentInteraction(object? sender, LogDocumentInteraction selection)
    {
        if (!_ready || _documentFailed) return;
        _webHeld = selection.Held;
        // Install a newly reported hold before returning to the tail. When a hold
        // ends, apply the new scroll intent before allowing catch-up.
        if (_webHeld) ApplyHold();
        VM.IsScrolledToBottom = selection.Following;
        if (!_webHeld) ApplyHold();
        if (_publishing)
        {
            _pendingInteraction = selection;
            return;
        }
        if (!_document.IsValidSelection(selection.Start, selection.End)) return;
        _start = selection.Start;
        _end = selection.End;
        _caret = selection.Caret;
        if (_document.GetRowAtLine(selection.AnchorLine) is LogRow anchor)
        {
            _anchorId = anchor.Id;
            _anchorLine = selection.AnchorLine;
            _anchorOffset = selection.AnchorOffset;
        }
        UpdateStatus();
        UpdateDetails();
    }

    private void ClearSelection()
    {
        _start = _end = _caret = 0;
        _webHeld = false;
        _detailHeld = false;
        ApplyHold();
    }

    private void ApplyHold()
    {
        _ = VM.SetTextSelectionHold(_webHeld || _detailHeld);
    }

    private async void OnDocumentIntent(object? sender, LogDocumentIntent intent)
    {
        if (!CanUseSelection || !_document.IsValidSelection(intent.Start, intent.End)) return;
        switch (intent.Action)
        {
            case LogDocumentIntentAction.CopySelection:
                CopyText(_document.GetSelectedText(intent.Start, intent.End));
                break;
            case LogDocumentIntentAction.CopyRecords:
            case LogDocumentIntentAction.CopyMessages:
                CopyRecords(_document.GetSelectedRows(intent.Start, intent.End, intent.PointerOffset ?? intent.Caret),
                    intent.Action == LogDocumentIntentAction.CopyMessages);
                break;
            case LogDocumentIntentAction.Inspect:
                DetailsExpander.IsExpanded = true;
                UpdateDetails(force: true, pointedRecord: _document.GetRowAtCaret(intent.PointerOffset ?? intent.Caret));
                break;
            case LogDocumentIntentAction.DeleteSelected:
                await ConfirmAndDeleteAsync(_document.GetSelectedRows(intent.Start, intent.End, intent.PointerOffset ?? intent.Caret));
                break;
        }
    }

    private bool CanUseSelection => _ready && !_documentFailed && !_publishing;
    private string EditorTheme => ActualTheme == ElementTheme.Dark ? "dark" : "light";
    private static string ToEditorLocale(string locale) => locale.StartsWith("zh", StringComparison.OrdinalIgnoreCase) ? "zh-CN" : "en-US";
    private string L(string key) => _localizer.GetLocalizedString(key);

    private void OnActualThemeChanged(FrameworkElement sender, object args)
    {
        if (_ready && _host is { IsDocumentInitialized: true } host)
            host.UpdateView(theme: EditorTheme);
    }

    private void OnPageSizeChanged(object sender, SizeChangedEventArgs e) => DetailsScroll.MaxHeight = Math.Min(220, e.NewSize.Height * 0.25);

    private async void OnLanguageChanged(object? sender, LanguageChangedEventArgs e)
    {
        if (!DispatcherQueue.HasThreadAccess)
        {
            DispatcherQueue.TryEnqueue(() => OnLanguageChanged(sender, e));
            return;
        }
        ApplyLocalizedText();
        if (_suspendedForHide)
        {
            // 页面不在可视树时只记住语言，恢复时再查 Core（挂起期间零查询）。
            _pendingLanguageWhileSuspended = e.CurrentLanguage;
            return;
        }

        await VM.RefreshLanguageAsync(e.CurrentLanguage);
    }

    private void ApplyLocalizedText()
    {
        RefreshButton.Label = L("LogsPage_Refresh");
        CopyButton.Label = L("LogsPage_CopySelectedText");
        CopyRecordsButton.Label = L("LogsPage_CopyFullRecords");
        LoadOlderButton.Label = L("LogsPage_LoadOlder");
        ExportButton.Label = L("LogsPage_ExportCsv");
        ClearViewButton.Label = L("LogsPage_ClearView");
        DeleteSelectedButton.Label = L("LogsPage_DeleteSelected");
        DeleteAllButton.Label = L("LogsPage_DeleteAll");
        FollowButton.Content = L("LogsPage_Follow");
        DetailsExpander.Header = L("LogsPage_Details");
        UpdateStatus();
        UpdateDetails(force: true);
    }

    private void OnViewModelChanged(object? sender, PropertyChangedEventArgs e)
    {
        if (e.PropertyName is nameof(VM.PendingLogCount) or nameof(VM.IsPaused) or nameof(VM.IsBusy) or nameof(VM.ErrorMessage))
            UpdateStatus();
    }

    private void UpdateStatus()
    {
        PauseButton.Label = L(VM.IsPaused ? "LogsPage_Resume" : "LogsPage_Pause");
        LoadingIndicator.IsActive = _starting || VM.IsBusy;
        LoadingIndicator.Visibility = LoadingIndicator.IsActive ? Visibility.Visible : Visibility.Collapsed;
        EmptyText.Text = L(_documentFailed ? "LogsPage_EditorUnavailable" : "LogsPage_NoLogs");
        EmptyText.Visibility = _documentFailed || _ready && !VM.IsBusy && _document.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        DocumentSlot.Visibility = _documentFailed ? Visibility.Collapsed : Visibility.Visible;
        NewLogsButton.Content = string.Format(CultureInfo.CurrentCulture, L("LogsPage_PendingFormat"), VM.PendingLogCount);
        NewLogsButton.Visibility = VM.PendingLogCount > 0 ? Visibility.Visible : Visibility.Collapsed;
        ShowFeedbackError(VM.ErrorMessage);
        CopyButton.IsEnabled = CanUseSelection && _start != _end || _detailHeld;
        CopyRecordsButton.IsEnabled = CanUseSelection && _document.Count > 0;
        DeleteSelectedButton.IsEnabled = CanUseSelection && _document.Count > 0 && !VM.IsBusy && !_confirming;
        DeleteAllButton.IsEnabled = !VM.IsBusy && !_confirming;
    }

    private void ShowFeedbackError(string errorKey)
    {
        StatusText.Text = string.IsNullOrEmpty(errorKey) ? string.Empty : L(errorKey);
        StatusText.Visibility = StatusText.Text.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        FeedbackBar.Visibility = LoadingIndicator.IsActive || StatusText.Visibility == Visibility.Visible
            || NewLogsButton.Visibility == Visibility.Visible ? Visibility.Visible : Visibility.Collapsed;
    }

    private void OnDetailsExpanding(Expander sender, ExpanderExpandingEventArgs args) => UpdateDetails(force: true);
    private void OnDetailsCollapsed(Expander sender, ExpanderCollapsedEventArgs args)
    {
        _detailHeld = false;
        ApplyHold();
        UpdateStatus();
    }
    private void OnTextSelectionChanged(object sender, RoutedEventArgs e)
    {
        _detailHeld = DetailsExpander.IsExpanded && !string.IsNullOrEmpty(DetailsText.SelectedText);
        ApplyHold();
        UpdateStatus();
    }

    private void UpdateDetails(bool force = false, LogRow? pointedRecord = null)
    {
        if (!force && !DetailsExpander.IsExpanded) return;
        var row = pointedRecord ?? _document.GetRowAtCaret(_caret);
        var language = _document.Language;
        if (!force && ReferenceEquals(row, _detailsRow) && language == _detailsLanguage) return;
        _detailsRow = row;
        _detailsLanguage = language;
        if (row is null)
        {
            DetailsText.Text = L("LogsPage_DetailsEmpty");
            return;
        }
        var text = new StringBuilder();
        text.AppendLine($"{row.TimeStrFull}  {_document.GetLevelName(row)}  {row.Component}");
        text.AppendLine($"{L("LogsPage_ColumnCategory")}: {row.Category}");
        text.AppendLine().AppendLine(L("LogsPage_DetailMessage")).AppendLine(row.GetMessageForLanguage(language));
        if (!string.IsNullOrWhiteSpace(row.Exception)) text.AppendLine().AppendLine(L("LogsPage_DetailException")).AppendLine(row.Exception);
        if (!string.IsNullOrWhiteSpace(row.Props_Json))
        {
            text.AppendLine().AppendLine(L("LogsPage_DetailProperties"));
            try
            {
                using var properties = JsonDocument.Parse(row.Props_Json);
                text.AppendLine(JsonSerializer.Serialize(properties.RootElement, new JsonSerializerOptions { WriteIndented = true }));
            }
            catch (JsonException)
            {
                text.AppendLine(row.Props_Json);
            }
        }
        DetailsText.Text = text.ToString();
    }

    private void OnCopyClick(object sender, RoutedEventArgs e)
    {
        if (_detailHeld) CopyText(DetailsText.SelectedText);
        else if (CanUseSelection) CopyText(_document.GetSelectedText(_start, _end));
    }

    private void OnCopyRecordsClick(object sender, RoutedEventArgs e)
    {
        if (CanUseSelection) CopyRecords(_document.GetSelectedRows(_start, _end, _caret), messagesOnly: false);
    }

    private void CopyRecords(IReadOnlyList<LogRow> rows, bool messagesOnly)
    {
        if (rows.Count == 0) return;
        var output = new StringBuilder();
        foreach (var row in rows)
        {
            if (!messagesOnly)
                output.Append(row.TimeStrFull).Append('\t').Append(_document.GetLevelName(row)).Append('\t')
                    .Append(row.Component).Append('\t').Append(row.Category).Append('\t');
            output.Append(row.GetMessageForLanguage(_document.Language));
            if (!messagesOnly && !string.IsNullOrWhiteSpace(row.Exception))
                output.Append('\t').Append(L("LogsPage_ExceptionPrefix")).Append(row.Exception);
            output.AppendLine();
        }
        CopyText(output.ToString());
    }

    private void CopyText(string text)
    {
        if (text.Length == 0) return;
        try { _writeClipboard(text); }
        catch (Exception) { ShowFeedbackError("LogsPage_ErrorCopyFailed"); }
    }

    private static void WriteSystemClipboard(string text)
    {
        var data = new DataPackage();
        data.SetText(text);
        Clipboard.SetContent(data);
    }

    private void OnPreviewKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key != VirtualKey.F ||
            (Microsoft.UI.Input.InputKeyboardSource.GetKeyStateForCurrentThread(VirtualKey.Control) & Windows.UI.Core.CoreVirtualKeyStates.Down) == 0) return;
        SearchBox.Focus(FocusState.Programmatic);
        e.Handled = true;
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e)
    {
        var hadHost = _ready;
        if (!await EnsureHostAsync()) return;
        if (!hadHost) await VM.StartTrackingAsync();
        await VM.RefreshLogsAsync();
    }

    private void OnScrollToBottomClick(object sender, RoutedEventArgs e) => JumpToLatest();
    private void OnFollowClick(object sender, RoutedEventArgs e)
    {
        if (VM.AutoScroll) JumpToLatest();
        else
        {
            VM.IsScrolledToBottom = false;
            if (_ready) _host?.UpdateView(follow: false);
        }
    }

    private void JumpToLatest()
    {
        if (!_ready) return;
        _host?.UpdateView(follow: true, clearSelection: true);
        VM.AutoScroll = true;
        VM.IsScrolledToBottom = true;
        ClearSelection();
        VM.ScrollToBottom();
    }

    private async void OnLoadOlderClick(object sender, RoutedEventArgs e)
    {
        if (!_ready) return;
        VM.IsScrolledToBottom = false;
        _host?.UpdateView(follow: false, clearSelection: true);
        ClearSelection();
        await VM.LoadOlderLogsAsync();
    }

    private void OnResetFiltersClick(object sender, RoutedEventArgs e)
    {
        VM.FilterText = "";
        VM.FilterStartTime = null;
        VM.FilterEndTime = null;
        VM.FilterLevels = new HashSet<int> { 0, 1, 2, 3, 4, 5 };
        VM.FilterComponents = [];
        VM.FilterCategories = [];
    }

    private async void OnDeleteAllClick(object sender, RoutedEventArgs e)
    {
        if (await ConfirmDeleteAsync("LogsPage_DeleteAllTitle", "LogsPage_DeleteAllContent"))
            await VM.DeleteAllAsync();
    }

    private async void OnDeleteSelectedClick(object sender, RoutedEventArgs e)
    {
        if (CanUseSelection) await ConfirmAndDeleteAsync(_document.GetSelectedRows(_start, _end, _caret));
    }

    private async Task ConfirmAndDeleteAsync(IReadOnlyList<LogRow> rows)
    {
        var ids = rows.Select(row => row.Id).Where(id => id > 0).Distinct().ToArray();
        if (ids.Length > 0 && await ConfirmDeleteAsync("LogsPage_DeleteSelectedTitle", "LogsPage_DeleteSelectedContent"))
            await VM.DeleteDocumentRowsAsync(ids);
    }

    private async Task<bool> ConfirmDeleteAsync(string title, string message)
    {
        if (_confirming || XamlRoot is null) return false;
        _confirming = true;
        UpdateStatus();
        try
        {
            var dialog = new ContentDialog
            {
                XamlRoot = XamlRoot,
                Title = L(title),
                Content = L(message),
                PrimaryButtonText = L("LogsPage_DeleteConfirm"),
                CloseButtonText = L("LogsPage_Cancel"),
                DefaultButton = ContentDialogButton.Close
            };
            return await dialog.ShowAsync() == ContentDialogResult.Primary;
        }
        finally
        {
            _confirming = false;
            UpdateStatus();
        }
    }
}
