using System.Text.Json;

using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.Web.WebView2.Core;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Owns the bundled offline Monaco WebView2 for the Logs page: lazy creation in the
/// page container, a private user-data folder, the virtual-host mapping, AOT-safe
/// JSON protocol transport with session/version bookkeeping, and the 5-minute
/// inactive recycle timer. Recycling closes the control so the browser process
/// exits; the next activation lazily creates a fresh one.
/// </summary>
public sealed partial class LogWebViewHost : IDisposable
{
    public const string VirtualHostName = "clipbridge-log.invalid";
    public const string DocumentUrl = "https://clipbridge-log.invalid/index.html";
    private static readonly TimeSpan RecycleDelay = TimeSpan.FromMinutes(5);

    private readonly string _userDataDir;
    private readonly string _documentDir;
    private readonly System.Threading.Timer _recycleTimer;
    private DispatcherQueue? _dispatcher;
    private Grid? _container;
    private WebView2? _webView;
    private CoreWebView2? _core;
    private bool _initializing, _pageReady, _initialized, _inFlight, _held, _following, _available;
    private string? _failure;
    private string _session = string.Empty;
    private int _pageActive;
    private int _version;
    private int _disposed;

    public LogWebViewHost(AppPaths paths)
    {
        ArgumentNullException.ThrowIfNull(paths);
        _userDataDir = Path.Combine(paths.AppDataDir, "webview2-logs");
        _documentDir = Path.Combine(AppContext.BaseDirectory, "Assets", "LogDocument");
        _dispatcher = DispatcherQueue.GetForCurrentThread();
        _recycleTimer = new System.Threading.Timer(
            _ => OnRecycleTimer(), null, Timeout.InfiniteTimeSpan, Timeout.InfiniteTimeSpan);
    }

    public event EventHandler? PageReady;
    public event EventHandler<int>? Applied;
    public event EventHandler<LogHostRejection>? Rejected;
    public event EventHandler<LogHostInteraction>? Interaction;
    public event EventHandler<LogHostIntent>? IntentReceived;
    public event EventHandler? AvailabilityChanged;

    public bool IsReady => _pageReady;
    public bool IsInitialized => _initialized;
    public bool IsInFlight => _inFlight;
    public bool IsHeld => _held;
    public bool Following => _following;
    public bool IsAvailable => _available;
    public string? FailureMessage => _failure;
    public int Version => _version;
    public string SessionId => _session;

    /// <summary>Attaches the page's editor container; the host owns the WebView2 control.</summary>
    public void Attach(Grid container)
    {
        ArgumentNullException.ThrowIfNull(container);
        if (ReferenceEquals(_container, container)) return;
        if (_webView is not null) CloseWebView();
        _container = container;
        _dispatcher ??= DispatcherQueue.GetForCurrentThread();
    }

    public void OnPageActivated()
    {
        if (Volatile.Read(ref _disposed) != 0) return;
        Volatile.Write(ref _pageActive, 1);
        _recycleTimer.Change(Timeout.InfiniteTimeSpan, Timeout.InfiniteTimeSpan);
    }

    public void OnPageDeactivated()
    {
        if (Volatile.Read(ref _disposed) != 0) return;
        Volatile.Write(ref _pageActive, 0);
        if (_webView is not null) _recycleTimer.Change(RecycleDelay, Timeout.InfiniteTimeSpan);
    }

    /// <summary>Lazily creates the WebView2 and navigates to the bundled document.</summary>
    public async Task<bool> EnsureInitializedAsync()
    {
        if (Volatile.Read(ref _disposed) != 0) return false;
        if (_core is not null) return true;
        if (_container is null) return false;
        if (_initializing) return true;
        _initializing = true;
        try
        {
            if (!Directory.Exists(_documentDir))
            {
                SetFailure("离线日志文档目录不存在: " + _documentDir);
                return false;
            }

            Directory.CreateDirectory(_userDataDir);
            var webView = new WebView2
            {
                HorizontalAlignment = HorizontalAlignment.Stretch,
                VerticalAlignment = VerticalAlignment.Stretch,
            };
            _container.Children.Add(webView);
            _webView = webView;
            try
            {
                var environment = await CoreWebView2Environment.CreateWithOptionsAsync(
                    string.Empty,
                    _userDataDir,
                    null);
                await webView.EnsureCoreWebView2Async(environment);
            }
            catch (Exception error)
            {
                CloseWebView();
                SetFailure("WebView2 Runtime 不可用或初始化失败: " + error.Message);
                return false;
            }

            var core = webView.CoreWebView2;
            if (core is null)
            {
                CloseWebView();
                SetFailure("WebView2 CoreWebView2 未初始化。");
                return false;
            }

            _core = core;
            _pageReady = _initialized = _inFlight = false;
            _version = 0;
            _session = string.Empty;
            _held = false;
            _following = true;

            try
            {
                var settings = core.Settings;
                settings.AreDefaultContextMenusEnabled = false;
                settings.AreDevToolsEnabled = false;
                settings.IsStatusBarEnabled = false;
                settings.AreBrowserAcceleratorKeysEnabled = false;
                settings.IsZoomControlEnabled = false;
            }
            catch (Exception)
            {
                // Hardening is best effort; the page CSP remains the primary boundary.
            }

            core.SetVirtualHostNameToFolderMapping(
                VirtualHostName, _documentDir, CoreWebView2HostResourceAccessKind.Allow);
            core.WebMessageReceived += (_, args) => OnWebMessageReceived(args);
            core.NavigationCompleted += (_, args) => OnNavigationCompleted(args);
            core.Navigate(DocumentUrl);
            _available = true;
            _failure = null;
            AvailabilityChanged?.Invoke(this, EventArgs.Empty);
            return true;
        }
        catch (Exception error)
        {
            CloseWebView();
            SetFailure("日志编辑器初始化失败: " + error.Message);
            return false;
        }
        finally
        {
            _initializing = false;
        }
    }

    public bool TrySendInit(string[] lines, bool follow, string locale, string theme)
    {
        if (_core is null || !_pageReady || _initialized || _inFlight) return false;
        if (string.IsNullOrEmpty(_session)) _session = NewSessionId();
        return Send(BuildInitJson(_session, lines, follow, locale, theme));
    }

    public bool TrySendReplace(
        string[] lines, bool follow, string locale, string theme, bool live)
    {
        if (_core is null || !_pageReady || !_initialized || _inFlight) return false;
        var next = _version + 1;
        return Send(BuildReplaceJson(_session, _version, next, lines, follow, live, locale, theme));
    }

    public bool TrySendPatch(int removeHead, string[] append, bool follow, string locale, string theme)
    {
        if (_core is null || !_pageReady || !_initialized || _inFlight) return false;
        var next = _version + 1;
        return Send(BuildPatchJson(_session, _version, next, removeHead, append, follow));
    }

    public bool TrySendView(bool? follow = null, bool? clearSelection = null, string? locale = null, string? theme = null)
    {
        if (_core is null || !_pageReady || !_initialized || _inFlight) return false;
        if (follow is null && clearSelection is null && locale is null && theme is null) return false;
        return Post(BuildViewJson(_session, _version, follow, clearSelection, locale, theme));
    }

    /// <summary>Immediately releases the WebView2 and its browser process.</summary>
    public void RecycleNow()
    {
        if (Volatile.Read(ref _disposed) != 0) return;
        CloseWebViewOnUi();
    }

    private void CloseWebViewOnUi()
    {
        var dispatcher = _dispatcher;
        if (dispatcher is not null && !dispatcher.HasThreadAccess)
        {
            dispatcher.TryEnqueue(CloseWebView);
            return;
        }

        CloseWebView();
    }

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0) return;
        CloseWebViewOnUi();
        _recycleTimer.Dispose();
        GC.SuppressFinalize(this);
    }

    private void OnRecycleTimer()
    {
        if (Volatile.Read(ref _disposed) != 0 || Volatile.Read(ref _pageActive) != 0) return;
        var dispatcher = _dispatcher;
        if (dispatcher is null) return;
        if (dispatcher.HasThreadAccess) CloseWebView();
        else dispatcher.TryEnqueue(CloseWebView);
    }

    private void CloseWebView()
    {
        try
        {
            _recycleTimer.Change(Timeout.InfiniteTimeSpan, Timeout.InfiniteTimeSpan);
        }
        catch (ObjectDisposedException)
        {
            // Dispose already released the timer.
        }

        _pageReady = _initialized = _inFlight = _held = _following = false;
        _version = 0;
        _session = string.Empty;
        _core = null;
        var webView = _webView;
        _webView = null;
        if (webView is null) return;
        try
        {
            webView.Close();
        }
        catch (Exception)
        {
            // Recycle/shutdown is best effort.
        }

        _container?.Children.Remove(webView);
    }

    private void OnNavigationCompleted(CoreWebView2NavigationCompletedEventArgs args)
    {
        if (args.IsSuccess) return;
        SetFailure($"日志编辑器导航失败: {args.WebErrorStatus}");
        RecycleNow();
    }

    private void OnWebMessageReceived(CoreWebView2WebMessageReceivedEventArgs args)
    {
        string json;
        try
        {
            json = args.WebMessageAsJson;
        }
        catch (Exception)
        {
            return;
        }

        if (string.IsNullOrWhiteSpace(json)) return;
        try
        {
            using var document = JsonDocument.Parse(json);
            HandleMessage(document.RootElement);
        }
        catch (JsonException)
        {
            // Malformed page messages are ignored; the page is local/offline.
        }
    }

    private bool Send(string json)
    {
        _inFlight = true;
        if (Post(json)) return true;
        _inFlight = false;
        return false;
    }

    private bool Post(string json)
    {
        var core = _core;
        if (core is null) return false;
        try
        {
            core.PostWebMessageAsJson(json);
            return true;
        }
        catch (Exception error)
        {
            SetFailure("日志编辑器消息发送失败: " + error.Message);
            return false;
        }
    }

    private void SetFailure(string message)
    {
        _available = false;
        _failure = message;
        AvailabilityChanged?.Invoke(this, EventArgs.Empty);
    }
}
