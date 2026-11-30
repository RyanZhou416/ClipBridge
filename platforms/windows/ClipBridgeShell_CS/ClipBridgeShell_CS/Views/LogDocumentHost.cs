using System;
using System.Collections.Generic;
using System.IO;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml.Controls;
using Microsoft.Web.WebView2.Core;

namespace ClipBridgeShell_CS.Views;

/// <summary>
/// Production bridge between the WinUI log page and the packaged offline Monaco
/// document. The host owns the page session, the applied projection version and
/// the one-in-flight publish contract. It never exposes record text or record IDs
/// to the page and never executes page-authored script.
/// </summary>
internal sealed class LogDocumentHost : IDisposable
{
    private const string HostName = "clipbridge-log.invalid";
    private const string DocumentUrl = "https://clipbridge-log.invalid/index.html";
    private const int ProtocolVersion = 1;
    private const int MaxLineCount = 5000;
    private const int MaxLineUtf16Units = 1024;
    private const int MaxInboundJsonChars = 64 * 1024;
    private const double MinAnchorOffsetDip = -512d;
    private const double MaxAnchorOffsetDip = 8192d;

    private static readonly string[] RequiredAssets =
    {
        "index.html",
        "editor.js",
        "editor.css",
        "page.css",
        "worker.js"
    };

    private static readonly TimeSpan InitializeTimeout = TimeSpan.FromSeconds(30);
    private static readonly TimeSpan InitialPublishTimeout = TimeSpan.FromSeconds(15);
    private static readonly TimeSpan PublishTimeout = TimeSpan.FromSeconds(10);

    private static readonly JsonSerializerOptions JsonOptions = new()
    {
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
        PropertyNamingPolicy = JsonNamingPolicy.CamelCase
    };

    private static readonly string[] ReadyFields = { "type", "protocol" };
    private static readonly string[] AppliedFields = { "type", "session", "version", "lineCount", "chars", "commitMs" };
    private static readonly string[] RejectedFields = { "type", "session", "version", "reason" };
    private static readonly string[] InteractionFields =
    {
        "type", "session", "version", "start", "end", "caret", "held", "following", "anchorLine", "anchorOffset"
    };
    private static readonly string[] IntentFields =
    {
        "type", "session", "version", "action", "start", "end", "caret", "pointerOffset"
    };
    private static readonly string[] VisibleFields =
    {
        "type", "session", "version", "lastLine", "targetLine", "visible", "reason", "top", "bottom",
        "clipHeight", "scrollTop", "scrollHeight", "scrollWidth", "viewportWidth", "horizontalOverflow", "lastRange"
    };

    private readonly WebView2 _view;
    private readonly DispatcherQueue _dispatcher;
    private readonly string _assetsDirectory;
    private readonly string _userDataDirectory;
    private readonly string _session = Guid.NewGuid().ToString("N");
    private Dictionary<string, string> _allowedAssets = new(StringComparer.OrdinalIgnoreCase);
    private readonly TaskCompletionSource<LogDocumentError?> _ready =
        new(TaskCreationOptions.RunContinuationsAsynchronously);
    private readonly CancellationTokenSource _lifetime = new();
    private readonly SemaphoreSlim _publishGate = new(1, 1);
    private string[] _lines = Array.Empty<string>();

    private CoreWebView2? _core;
    private HostState _state = HostState.Created;
    private int _disposeSignaled;
    private bool _readyReceived;
    private bool _sealed;
    private bool _initialNavigationStarted;
    private ulong _initialNavigationId;
    private int _version;
    private int _lineCount;
    private int _chars;
    private PendingPublish? _pending;
    private ViewRequest? _deferredView;
    private bool _deferredFlushScheduled;
    private LogDocumentError? _lastError;
    private LogDocumentErrorKind _faultKind = LogDocumentErrorKind.Unavailable;
    private string _faultCode = "";

    public LogDocumentHost(WebView2 view, string assetsDirectory, string userDataDirectory)
    {
        ArgumentNullException.ThrowIfNull(view);
        _view = view;
        _dispatcher = view.DispatcherQueue
                      ?? throw new ArgumentException("The WebView2 control has no UI DispatcherQueue.", nameof(view));

        if (string.IsNullOrWhiteSpace(assetsDirectory))
        {
            throw new ArgumentException("An assets directory is required.", nameof(assetsDirectory));
        }

        if (string.IsNullOrWhiteSpace(userDataDirectory))
        {
            throw new ArgumentException("A user data directory is required.", nameof(userDataDirectory));
        }

        _assetsDirectory = NormalizeDirectory(assetsDirectory);
        _userDataDirectory = NormalizeDirectory(userDataDirectory);
        if (IsSameOrSubPath(_assetsDirectory, _userDataDirectory)
            || IsSameOrSubPath(_userDataDirectory, _assetsDirectory))
        {
            throw new ArgumentException(
                "The log document assets directory and the WebView2 user data directory must be separate.",
                nameof(userDataDirectory));
        }
    }

    /// <summary>The browser acknowledged the ready message for protocol 1.</summary>
    public bool IsReady => _state == HostState.Ready;

    /// <summary>The initial document projection was applied by the browser.</summary>
    public bool IsDocumentInitialized => _version > 0;

    public bool IsFaulted => _state == HostState.Faulted;

    public bool IsDisposed => Volatile.Read(ref _disposeSignaled) != 0;

    /// <summary>Last fatal or dropped-message error; never contains log text or record IDs.</summary>
    public LogDocumentError? LastError => _lastError;

    /// <summary>Current browser projection version; 0 before the initial publish is applied.</summary>
    public int Version => _version;

    public int LineCount => _lineCount;

    public int CharCount => _chars;

    public event EventHandler<LogDocumentInteraction>? InteractionReceived;

    public event EventHandler<LogDocumentIntent>? IntentReceived;

    public event EventHandler<LogDocumentVisibility>? VisibilityReceived;

    public event EventHandler<LogDocumentError>? ErrorReceived;

    /// <summary>
    /// Creates the WebView2 environment with the dedicated profile, installs the
    /// local asset host and the exact security policy, navigates the exact document
    /// URL and waits for the single protocol-1 <c>ready</c> message. The first
    /// successful <see cref="PublishAsync"/> must be a <see cref="LogDocumentInitial"/>.
    /// </summary>
    public async Task InitializeAsync(CancellationToken cancellationToken)
    {
        VerifyUiThread();
        ThrowIfDisposed();

        if (_state != HostState.Created)
        {
            throw new InvalidOperationException("The log document host is already initialized or faulted.");
        }

        if (!_view.IsLoaded)
        {
            throw new InvalidOperationException("The WebView2 control must be loaded before initialization.");
        }

        _state = HostState.Initializing;

        try
        {
            using var linked = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken, _lifetime.Token);
            var assets = await Task.Run(PrepareAssets, linked.Token).ConfigureAwait(true);
            linked.Token.ThrowIfCancellationRequested();
            ThrowIfDisposed();
            _allowedAssets = assets;
            var core = await EnsureCoreAsync().ConfigureAwait(true);
            linked.Token.ThrowIfCancellationRequested();
            ThrowIfDisposed();
            _core = core;
            ConfigureCore(core);
            core.SetVirtualHostNameToFolderMapping(
                HostName, _assetsDirectory, CoreWebView2HostResourceAccessKind.DenyCors);
            core.AddWebResourceRequestedFilter(
                "*", CoreWebView2WebResourceContext.All, CoreWebView2WebResourceRequestSourceKinds.All);
            core.Navigate(DocumentUrl);

            LogDocumentError? readyError;
            try
            {
                readyError = await _ready.Task.WaitAsync(InitializeTimeout, linked.Token).ConfigureAwait(true);
            }
            catch (TimeoutException)
            {
                if (_ready.Task.IsCompletedSuccessfully)
                {
                    readyError = _ready.Task.Result;
                }
                else
                {
                    FaultUnavailable("initialize-timeout", "The log document did not become ready before the deadline.");
                    throw new TimeoutException("The offline log document did not become ready in time.");
                }
            }
            catch (OperationCanceledException ex)
            {
                if (_ready.Task.IsCompletedSuccessfully)
                {
                    readyError = _ready.Task.Result;
                }
                else
                {
                    FaultUnavailable("initialize-cancelled", "Initialization was cancelled.", ex);
                    throw new OperationCanceledException("Log document initialization was cancelled.", ex, cancellationToken);
                }
            }

            if (readyError is not null)
            {
                throw new InvalidOperationException(readyError.Code + ": " + readyError.Detail, readyError.Exception);
            }

            ThrowIfDisposed();
            if (_state != HostState.Ready)
            {
                throw new InvalidOperationException("The log document host is not ready.");
            }

            string source;
            try
            {
                source = core.Source;
            }
            catch (Exception ex)
            {
                FaultUnavailable("initialize-source", "The WebView2 document source could not be read.", ex);
                throw new InvalidOperationException("The WebView2 document source could not be read.", ex);
            }

            if (!string.Equals(source, DocumentUrl, StringComparison.Ordinal))
            {
                Fault(LogDocumentErrorKind.Protocol, "initialize-source", "The active document is not the exact local log document.");
                throw new InvalidOperationException("The active document is not the exact local log document.");
            }
        }
        catch (Exception ex) when (!IsDisposed && _state == HostState.Initializing)
        {
            FaultUnavailable("initialize-failed", "The offline log document could not be initialized.", ex);
            throw;
        }
    }

    /// <summary>
    /// Publishes exactly one projection update and waits for its matching applied or
    /// rejected acknowledgement. Calls are serialized by the host; a second caller
    /// waits for the in-flight publish. Local shape/sequence errors throw before a
    /// message is posted. Wire failures are returned as <see cref="LogDocumentAck"/>.
    /// Must be called on the UI thread.
    /// </summary>
    public async Task<LogDocumentAck> PublishAsync(
        LogDocumentUpdate update,
        CancellationToken cancellationToken,
        Func<LogDocumentUpdate, (LogDocumentUpdate Update, LogDocumentAck? Rejection)>? reviewBeforePost = null)
    {
        VerifyUiThread();
        ArgumentNullException.ThrowIfNull(update);

        if (IsDisposed)
        {
            return LogDocumentAck.Unavailable("disposed");
        }

        if (_state == HostState.Faulted)
        {
            return FaultedAck();
        }

        if (_state != HostState.Ready)
        {
            return LogDocumentAck.Unavailable("not-ready");
        }

        using var linked = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken, _lifetime.Token);
        var timeout = update is LogDocumentInitial ? InitialPublishTimeout : PublishTimeout;

        bool acquired;
        try
        {
            acquired = await _publishGate.WaitAsync(timeout, linked.Token).ConfigureAwait(true);
        }
        catch (OperationCanceledException)
        {
            return CancelledOrDisposedAck(cancellationToken);
        }

        if (!acquired)
        {
            return LogDocumentAck.Unavailable("publish-busy-timeout", timedOut: true);
        }

        try
        {
            if (IsDisposed)
            {
                return LogDocumentAck.Unavailable("disposed");
            }

            if (_state == HostState.Faulted)
            {
                return FaultedAck();
            }

            if (_state != HostState.Ready)
            {
                return LogDocumentAck.Unavailable("not-ready");
            }

            if (_pending is not null)
            {
                return LogDocumentAck.Unavailable("publish-in-flight");
            }

            if (_deferredView is not null)
            {
                FlushDeferredView();
                if (_state == HostState.Faulted)
                {
                    return FaultedAck();
                }
            }

            // The gate serializes document publications. Capture the applied snapshot in O(1);
            // its array is never mutated, and the worker does not read UI/host state.
            var basis = new PublishBasis(_session, _version, _lineCount, _lines);
            PlannedPublish plan;
            while (true)
            {
                try
                {
                    plan = await PreparePublishAsync(basis, update, linked.Token).ConfigureAwait(true);
                }
                catch (OperationCanceledException) when (linked.IsCancellationRequested)
                {
                    return CancelledOrDisposedAck(cancellationToken);
                }

                if (IsDisposed || linked.IsCancellationRequested)
                {
                    return CancelledOrDisposedAck(cancellationToken);
                }

                if (_state == HostState.Faulted)
                {
                    return FaultedAck();
                }

                if (_state != HostState.Ready || _version != basis.Version || _pending is not null)
                {
                    return LogDocumentAck.Unavailable("publish-basis-changed");
                }

                if (reviewBeforePost is null)
                {
                    break;
                }

                var (reviewed, rejection) = reviewBeforePost(update);
                if (rejection is not null)
                {
                    return rejection;
                }

                if (ReferenceEquals(reviewed, update))
                {
                    break;
                }

                // View options changed while preparing JSON. Rebuild off-thread rather than
                // posting an old theme/follow command or doing the serialization on the UI.
                update = reviewed;
            }

            var pending = plan.Pending;
            _pending = pending;

            try
            {
                PostToDocument(plan.Json);
            }
            catch (Exception ex)
            {
                Fault(LogDocumentErrorKind.Protocol, "post-failed", "The WebView2 message could not be posted.", ex);
                return LogDocumentAck.Fault("post-failed");
            }

            try
            {
                return await pending.Completion.Task.WaitAsync(timeout, linked.Token).ConfigureAwait(true);
            }
            catch (TimeoutException)
            {
                if (pending.Completion.Task.IsCompletedSuccessfully)
                {
                    return pending.Completion.Task.Result;
                }

                Fault(LogDocumentErrorKind.Protocol, "publish-timeout",
                    "No matching acknowledgement arrived before the publish deadline.");
                return LogDocumentAck.Fault("publish-timeout");
            }
            catch (OperationCanceledException)
            {
                if (pending.Completion.Task.IsCompletedSuccessfully)
                {
                    return pending.Completion.Task.Result;
                }

                if (IsDisposed)
                {
                    return LogDocumentAck.Unavailable("disposed");
                }

                Fault(LogDocumentErrorKind.Protocol, "publish-cancelled",
                    "The publish was cancelled after the message was posted; the outcome is unknown.");
                return LogDocumentAck.Fault("publish-cancelled");
            }
        }
        finally
        {
            try
            {
                if (_state == HostState.Ready && _pending is null)
                {
                    FlushDeferredView();
                }
            }
            finally
            {
                _publishGate.Release();
            }
        }
    }

    /// <summary>
    /// One-way display-state command. No acknowledgement is expected and the
    /// projection version does not change. If a publish is in flight the request is
    /// validated against the pending projection, coalesced with any earlier deferred
    /// request and posted immediately after the matching applied acknowledgement,
    /// before the next publish can start.
    /// </summary>
    public void UpdateView(
        bool? follow = null,
        string? locale = null,
        string? theme = null,
        int? anchorLine = null,
        double? anchorOffset = null,
        bool? clearSelection = null)
    {
        VerifyUiThread();
        ThrowIfDisposed();

        if (_state == HostState.Faulted)
        {
            throw new InvalidOperationException("The log document host is faulted.");
        }

        if (_state != HostState.Ready)
        {
            throw new InvalidOperationException("The log document host is not ready.");
        }

        if (_version == 0 && _pending is null && _publishGate.CurrentCount != 0)
        {
            throw new InvalidOperationException("The initial document projection has not been applied.");
        }

        var request = CaptureViewRequest(follow, locale, theme, anchorLine, anchorOffset, clearSelection);
        if (!request.HasAny)
        {
            return;
        }

        if (_deferredView is not null || _pending is not null || _publishGate.CurrentCount == 0)
        {
            MergeDeferredView(request);
            ScheduleDeferredFlush();
            return;
        }

        if (!TryPostView(request, out var failure))
        {
            Fault(LogDocumentErrorKind.Protocol, "view-post-failed", "The view message could not be posted.", failure);
            throw new InvalidOperationException("The view message could not be posted.", failure);
        }
    }

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposeSignaled, 1) != 0)
        {
            return;
        }

        _lifetime.Cancel();
        var pending = Interlocked.Exchange(ref _pending, null);
        pending?.Completion.TrySetResult(LogDocumentAck.Unavailable("disposed"));
        Interlocked.Exchange(ref _deferredView, null);
        _ready.TrySetResult(new LogDocumentError(
            LogDocumentErrorKind.Unavailable, "disposed", "The log document host was disposed.", false));

        if (_dispatcher.HasThreadAccess)
        {
            DisposeCore();
        }
        else
        {
            _dispatcher.TryEnqueue(DisposeCore);
        }
    }

    private void DisposeCore()
    {
        _state = HostState.Disposed;
        UnsubscribeCore();
        _deferredView = null;
        try
        {
            _view.Close();
        }
        catch
        {
            // The harness is already shutting down.
        }

        _core = null;
    }

    private async Task<CoreWebView2> EnsureCoreAsync()
    {
        CoreWebView2? existing;
        try
        {
            existing = _view.CoreWebView2;
        }
        catch
        {
            existing = null;
        }

        if (existing is not null)
        {
            if (!PathsEqual(existing.Environment.UserDataFolder, _userDataDirectory))
            {
                throw new InvalidOperationException(
                    "The WebView2 control is already initialized with a different user data directory.");
            }

            return existing;
        }

        var options = new CoreWebView2EnvironmentOptions
        {
            AreBrowserExtensionsEnabled = false,
            Language = "en-US",
            EnableTrackingPrevention = false
        };
        var environment = await CoreWebView2Environment
            .CreateWithOptionsAsync(null, _userDataDirectory, options);
        await _view.EnsureCoreWebView2Async(environment);

        var core = _view.CoreWebView2
                   ?? throw new InvalidOperationException("CoreWebView2 was not created.");
        if (!PathsEqual(core.Environment.UserDataFolder, _userDataDirectory))
        {
            throw new InvalidOperationException("WebView2 did not use the requested user data directory.");
        }

        return core;
    }

    private void ConfigureCore(CoreWebView2 core)
    {
        var settings = core.Settings;
        settings.AreHostObjectsAllowed = false;
        settings.AreDefaultContextMenusEnabled = false;
        settings.AreDefaultScriptDialogsEnabled = false;
        settings.AreDevToolsEnabled = false;
        settings.IsStatusBarEnabled = false;
        settings.IsZoomControlEnabled = false;
        settings.AreBrowserAcceleratorKeysEnabled = false;
        settings.IsScriptEnabled = true;
        settings.IsWebMessageEnabled = true;
        settings.IsGeneralAutofillEnabled = false;
        settings.IsPasswordAutosaveEnabled = false;
        settings.IsSwipeNavigationEnabled = false;

        core.NavigationStarting += OnNavigationStarting;
        core.FrameNavigationStarting += OnFrameNavigationStarting;
        core.NewWindowRequested += OnNewWindowRequested;
        core.DownloadStarting += OnDownloadStarting;
        core.PermissionRequested += OnPermissionRequested;
        core.WebResourceRequested += OnWebResourceRequested;
        core.ProcessFailed += OnProcessFailed;
        core.NavigationCompleted += OnNavigationCompleted;
        core.SourceChanged += OnSourceChanged;
        core.WebMessageReceived += OnWebMessageReceived;
    }

    private void UnsubscribeCore()
    {
        var core = _core;
        if (core is null)
        {
            return;
        }

        core.NavigationStarting -= OnNavigationStarting;
        core.FrameNavigationStarting -= OnFrameNavigationStarting;
        core.NewWindowRequested -= OnNewWindowRequested;
        core.DownloadStarting -= OnDownloadStarting;
        core.PermissionRequested -= OnPermissionRequested;
        core.WebResourceRequested -= OnWebResourceRequested;
        core.ProcessFailed -= OnProcessFailed;
        core.NavigationCompleted -= OnNavigationCompleted;
        core.SourceChanged -= OnSourceChanged;
        core.WebMessageReceived -= OnWebMessageReceived;
    }

    private Dictionary<string, string> PrepareAssets()
    {
        var assets = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        foreach (var name in RequiredAssets)
        {
            var candidate = Path.GetFullPath(Path.Combine(_assetsDirectory, name));
            if (!IsSameOrSubPath(candidate, _assetsDirectory) || !File.Exists(candidate))
            {
                throw new InvalidOperationException("A required offline log document asset is missing: " + name);
            }

            assets[name] = candidate;
        }

        Directory.CreateDirectory(_userDataDirectory);
        return assets;
    }

    private void OnNavigationStarting(CoreWebView2 sender, CoreWebView2NavigationStartingEventArgs args)
    {
        if (IsDisposed || _state == HostState.Faulted)
        {
            args.Cancel = true;
            return;
        }

        if (_sealed)
        {
            args.Cancel = true;
            return;
        }

        if (_initialNavigationStarted)
        {
            args.Cancel = true;
            return;
        }

        if (!string.Equals(args.Uri, DocumentUrl, StringComparison.Ordinal))
        {
            args.Cancel = true;
            return;
        }

        _initialNavigationStarted = true;
        _initialNavigationId = args.NavigationId;
    }

    private void OnFrameNavigationStarting(CoreWebView2 sender, CoreWebView2NavigationStartingEventArgs args)
    {
        args.Cancel = true;
    }

    private void OnNewWindowRequested(CoreWebView2 sender, CoreWebView2NewWindowRequestedEventArgs args)
    {
        args.Handled = true;
    }

    private void OnDownloadStarting(CoreWebView2 sender, CoreWebView2DownloadStartingEventArgs args)
    {
        args.Cancel = true;
        args.Handled = true;
    }

    private void OnPermissionRequested(CoreWebView2 sender, CoreWebView2PermissionRequestedEventArgs args)
    {
        args.State = CoreWebView2PermissionState.Deny;
        args.Handled = true;
    }

    private async void OnWebResourceRequested(CoreWebView2 sender, CoreWebView2WebResourceRequestedEventArgs args)
    {
        if (TryResolveLocalAsset(args.Request.Uri) is { } path)
        {
            // Keep the request deferred, not the UI thread, while probing the bundled file.
            var deferral = args.GetDeferral();
            try
            {
                if (!IsDisposed && await Task.Run(() => File.Exists(path)).ConfigureAwait(true) && !IsDisposed)
                {
                    return;
                }

                DenyResource(sender, args);
            }
            finally
            {
                deferral.Complete();
            }

            return;
        }

        DenyResource(sender, args);
    }

    private static void DenyResource(CoreWebView2 sender, CoreWebView2WebResourceRequestedEventArgs args)
    {
        try
        {
            args.Response = sender.Environment.CreateWebResourceResponse(
                null, 403, "Forbidden", "Content-Type: text/plain; charset=utf-8");
        }
        catch
        {
            // The core is shutting down; no response object can be created.
        }
    }

    private string? TryResolveLocalAsset(string uri)
    {
        if (!Uri.TryCreate(uri, UriKind.Absolute, out var parsed))
        {
            return null;
        }

        if (!string.Equals(parsed.Scheme, "https", StringComparison.OrdinalIgnoreCase)
            || !string.Equals(parsed.Host, HostName, StringComparison.OrdinalIgnoreCase)
            || !parsed.IsDefaultPort
            || !string.IsNullOrEmpty(parsed.Query)
            || !string.IsNullOrEmpty(parsed.Fragment)
            || !string.IsNullOrEmpty(parsed.UserInfo))
        {
            return null;
        }

        var path = parsed.AbsolutePath;
        if (path.Length < 2 || path[0] != '/')
        {
            return null;
        }

        var name = path.Substring(1);
        if (!_allowedAssets.TryGetValue(name, out var boundPath))
        {
            return null;
        }

        var resolved = Path.GetFullPath(Path.Combine(_assetsDirectory, name));
        return string.Equals(resolved, boundPath, StringComparison.OrdinalIgnoreCase)
               && IsSameOrSubPath(resolved, _assetsDirectory) ? resolved : null;
    }

    private void OnNavigationCompleted(CoreWebView2 sender, CoreWebView2NavigationCompletedEventArgs args)
    {
        if (IsDisposed || _state == HostState.Faulted || _initialNavigationId == 0)
        {
            return;
        }

        if (args.NavigationId < _initialNavigationId)
        {
            // The control's initial about:blank setup can finish after our exact navigation starts.
            return;
        }

        if (args.NavigationId == _initialNavigationId)
        {
            if (!args.IsSuccess)
            {
                FaultUnavailable("navigation-failed", "The exact offline log document failed to load.");
                return;
            }

            _sealed = true;
            return;
        }

        if (args.IsSuccess)
        {
            Fault(LogDocumentErrorKind.Protocol, "unexpected-navigation",
                "The log document attempted a navigation that was not permitted.");
            return;
        }

        if (args.WebErrorStatus != CoreWebView2WebErrorStatus.OperationCanceled)
        {
            Fault(LogDocumentErrorKind.Protocol, "navigation-failed",
                "The log document navigation failed unexpectedly.");
        }
    }

    private void OnSourceChanged(CoreWebView2 sender, CoreWebView2SourceChangedEventArgs args)
    {
        if (IsDisposed || _state == HostState.Faulted || !_sealed)
        {
            return;
        }

        string source;
        try
        {
            source = sender.Source;
        }
        catch
        {
            return;
        }

        if (!string.Equals(source, DocumentUrl, StringComparison.Ordinal))
        {
            Fault(LogDocumentErrorKind.Protocol, "source-lost", "The active document left the exact local log document.");
        }
    }

    private void OnProcessFailed(CoreWebView2 sender, CoreWebView2ProcessFailedEventArgs args)
    {
        Fault(LogDocumentErrorKind.Protocol, "process-failed",
            "The WebView2 process failed; the in-flight projection outcome is unknown.");
    }

    private void OnWebMessageReceived(CoreWebView2 sender, CoreWebView2WebMessageReceivedEventArgs args)
    {
        if (IsDisposed || _state == HostState.Faulted)
        {
            return;
        }

        if (!string.Equals(args.Source, DocumentUrl, StringComparison.Ordinal))
        {
            Fault(LogDocumentErrorKind.Protocol, "message-source", "The WebView2 message source is not the exact local document.");
            return;
        }

        string? activeSource;
        try
        {
            activeSource = sender.Source;
        }
        catch
        {
            activeSource = null;
        }

        if (!string.Equals(activeSource, DocumentUrl, StringComparison.Ordinal))
        {
            Fault(LogDocumentErrorKind.Protocol, "message-active-source",
                "The WebView2 message was sent while another document was active.");
            return;
        }

        var json = args.WebMessageAsJson;
        if (string.IsNullOrEmpty(json))
        {
            Fault(LogDocumentErrorKind.Protocol, "message-empty", "The WebView2 message was empty.");
            return;
        }

        OnWebMessage(json);
    }

    private void OnWebMessage(string json)
    {
        if (IsDisposed || _state == HostState.Faulted)
        {
            return;
        }

        if (json.Length > MaxInboundJsonChars)
        {
            Fault(LogDocumentErrorKind.Protocol, "message-too-large", "The WebView2 message exceeded the protocol limit.");
            return;
        }

        JsonDocument document;
        try
        {
            document = JsonDocument.Parse(json, new JsonDocumentOptions { MaxDepth = 8 });
        }
        catch (JsonException ex)
        {
            Fault(LogDocumentErrorKind.Protocol, "message-json", "The WebView2 message was not valid JSON.", ex);
            return;
        }

        using (document)
        {
            var root = document.RootElement;
            if (root.ValueKind != JsonValueKind.Object)
            {
                Fault(LogDocumentErrorKind.Protocol, "message-root", "The WebView2 message root was not an object.");
                return;
            }

            if (!root.TryGetProperty("type", out var typeElement)
                || typeElement.ValueKind != JsonValueKind.String)
            {
                Fault(LogDocumentErrorKind.Protocol, "message-type", "The WebView2 message had no string type.");
                return;
            }

            var type = typeElement.GetString() ?? "";
            if (type.Length == 0 || type.Length > 32)
            {
                Fault(LogDocumentErrorKind.Protocol, "message-type", "The WebView2 message type was invalid.");
                return;
            }

            if (!string.Equals(type, "ready", StringComparison.Ordinal) && _state != HostState.Ready)
            {
                Fault(LogDocumentErrorKind.Protocol, "message-before-ready",
                    "The WebView2 message arrived before the ready handshake.");
                return;
            }

            try
            {
                switch (type)
                {
                    case "ready":
                        OnReady(root);
                        break;
                    case "applied":
                        OnApplied(root);
                        break;
                    case "rejected":
                        OnRejected(root);
                        break;
                    case "interaction":
                        OnInteraction(root);
                        break;
                    case "intent":
                        OnIntent(root);
                        break;
                    case "visible":
                        OnVisible(root);
                        break;
                    default:
                        Fault(LogDocumentErrorKind.Protocol, "message-unknown-type",
                            "The WebView2 message type is not part of protocol 1.");
                        break;
                }
            }
            catch (Exception ex)
            {
                Fault(LogDocumentErrorKind.Protocol, "message-handler",
                    "The WebView2 message could not be handled.", ex);
            }
        }
    }

    private void OnReady(JsonElement root)
    {
        if (!TryBind(root, ReadyFields, out var fields))
        {
            Fault(LogDocumentErrorKind.Protocol, "ready-shape", "The ready message had an unexpected shape.");
            return;
        }

        if (!TryGetRequiredInt(fields, "protocol", out var protocol) || protocol != ProtocolVersion)
        {
            Fault(LogDocumentErrorKind.Protocol, "ready-protocol", "The browser did not announce protocol 1.");
            return;
        }

        if (_readyReceived || _state != HostState.Initializing)
        {
            Fault(LogDocumentErrorKind.Protocol, "duplicate-ready", "The browser sent more than one ready message.");
            return;
        }

        _readyReceived = true;
        _sealed = true;
        _state = HostState.Ready;
        _ready.TrySetResult(null);
    }

    private void OnApplied(JsonElement root)
    {
        if (!TryBind(root, AppliedFields, out var fields))
        {
            Fault(LogDocumentErrorKind.Protocol, "applied-shape", "The applied message had an unexpected shape.");
            return;
        }

        if (!TryGetRequiredString(fields, "session", out var session)
            || !string.Equals(session, _session, StringComparison.Ordinal))
        {
            Fault(LogDocumentErrorKind.Protocol, "applied-session", "The applied message did not belong to this session.");
            return;
        }

        if (!TryGetRequiredInt(fields, "version", out var version)
            || !TryGetRequiredInt(fields, "lineCount", out var lineCount)
            || lineCount < 0
            || !TryGetRequiredInt(fields, "chars", out var chars)
            || chars < 0)
        {
            Fault(LogDocumentErrorKind.Protocol, "applied-fields", "The applied message fields were invalid.");
            return;
        }

        double? commitMs;
        if (!TryGetOptionalDouble(fields, "commitMs", out commitMs)
            || (commitMs is double commit && (!double.IsFinite(commit) || commit < 0)))
        {
            Fault(LogDocumentErrorKind.Protocol, "applied-commit", "The applied commit time was invalid.");
            return;
        }

        var pending = _pending;
        if (pending is null)
        {
            Fault(LogDocumentErrorKind.Protocol, "unexpected-applied", "An applied message had no matching publish.");
            return;
        }

        if (pending.Version != version)
        {
            Fault(LogDocumentErrorKind.Protocol, "applied-version", "The applied message version did not match the publish.");
            return;
        }

        if (pending.ExpectedLineCount != lineCount || pending.ExpectedChars != chars)
        {
            Fault(LogDocumentErrorKind.Protocol, "applied-shape",
                "The applied line count or character count did not match the expected projection.");
            return;
        }

        if (pending.Kind == PendingKind.Initial)
        {
            if (_version != 0)
            {
                Fault(LogDocumentErrorKind.Protocol, "applied-state", "The initial projection was applied in an unexpected state.");
                return;
            }
        }
        else if (_version < 1 || version != _version + 1)
        {
            Fault(LogDocumentErrorKind.Protocol, "applied-state", "The applied version did not follow the current projection.");
            return;
        }

        _pending = null;
        _version = version;
        _lineCount = lineCount;
        _chars = chars;
        _lines = pending.ResultLines;

        var deferred = _deferredView;
        Exception? deferredFailure = null;
        if (deferred is not null)
        {
            _deferredView = null;
            if (IsViewRequestValid(deferred))
            {
                if (!TryPostView(deferred, out deferredFailure))
                {
                    deferredFailure ??= new InvalidOperationException("The deferred view message could not be posted.");
                }
            }
            else
            {
                ReportDropped("deferred-view-invalid", "The deferred view request no longer fits the applied projection.");
            }
        }

        var ack = LogDocumentAck.Applied(version, lineCount, chars, commitMs);
        pending.Completion.TrySetResult(ack);

        if (deferredFailure is not null)
        {
            Fault(LogDocumentErrorKind.Protocol, "view-post-failed",
                "The deferred view message could not be posted.", deferredFailure);
        }
    }

    private void OnRejected(JsonElement root)
    {
        if (!TryBind(root, RejectedFields, out var fields))
        {
            Fault(LogDocumentErrorKind.Protocol, "rejected-shape", "The rejected message had an unexpected shape.");
            return;
        }

        if (!TryGetRequiredString(fields, "session", out var session)
            || !string.Equals(session, _session, StringComparison.Ordinal))
        {
            Fault(LogDocumentErrorKind.Protocol, "rejected-session", "The rejected message did not belong to this session.");
            return;
        }

        if (!TryGetRequiredInt(fields, "version", out var version)
            || !TryGetRequiredString(fields, "reason", out var reason)
            || !IsReasonCode(reason))
        {
            Fault(LogDocumentErrorKind.Protocol, "rejected-fields", "The rejected message fields were invalid.");
            return;
        }

        var pending = _pending;
        if ((pending is null || pending.Version != version)
            && IsViewRejectionReason(reason)
            && version <= _version)
        {
            ReportDropped("view-rejected-" + reason, "The browser rejected a view command.");
            return;
        }

        if (pending is null)
        {
            Fault(LogDocumentErrorKind.Protocol, "unexpected-rejected", "A rejected message had no matching publish.");
            return;
        }

        if (pending.Version != version)
        {
            Fault(LogDocumentErrorKind.Protocol, "rejected-version", "The rejected message version did not match the publish.");
            return;
        }

        if (string.Equals(reason, "held", StringComparison.Ordinal)
            || string.Equals(reason, "not-following", StringComparison.Ordinal))
        {
            _pending = null;
            pending.Completion.TrySetResult(LogDocumentAck.Held(version, reason));
            return;
        }

        Fault(LogDocumentErrorKind.Protocol, "rejected-" + reason,
            "The browser rejected the publish for a reason the host did not expect.");
    }

    private void OnInteraction(JsonElement root)
    {
        if (!TryBind(root, InteractionFields, out var fields))
        {
            Fault(LogDocumentErrorKind.Protocol, "interaction-shape", "The interaction message had an unexpected shape.");
            return;
        }

        if (!TryGetRequiredString(fields, "session", out var session)
            || !string.Equals(session, _session, StringComparison.Ordinal))
        {
            Fault(LogDocumentErrorKind.Protocol, "interaction-session", "The interaction message did not belong to this session.");
            return;
        }

        if (!TryGetRequiredInt(fields, "version", out var version)
            || !TryGetRequiredInt(fields, "start", out var start)
            || !TryGetRequiredInt(fields, "end", out var end)
            || !TryGetRequiredInt(fields, "caret", out var caret)
            || !TryGetRequiredBool(fields, "held", out var held)
            || !TryGetRequiredBool(fields, "following", out var following))
        {
            Fault(LogDocumentErrorKind.Protocol, "interaction-fields", "The interaction message fields were invalid.");
            return;
        }

        if (!TryResolveEventProjection(version, out var lineCount, out var chars))
        {
            ReportDropped("stale-interaction", "A stale interaction message did not match the current projection.");
            return;
        }

        if (!IsValidPositionRange(start, end, caret, chars))
        {
            Fault(LogDocumentErrorKind.Protocol, "interaction-range", "The interaction offsets were outside the projection.");
            return;
        }

        if (!TryGetOptionalInt(fields, "anchorLine", out var anchorLine)
            || !anchorLine.HasValue
            || !TryGetOptionalDouble(fields, "anchorOffset", out var anchorOffset)
            || !anchorOffset.HasValue)
        {
            Fault(LogDocumentErrorKind.Protocol, "interaction-anchor", "The interaction anchor fields were invalid.");
            return;
        }

        if (!IsValidAnchor(anchorLine.Value, anchorOffset.Value, lineCount))
        {
            Fault(LogDocumentErrorKind.Protocol, "interaction-anchor", "The interaction anchor was outside the projection.");
            return;
        }

        RaiseInteraction(new LogDocumentInteraction(
            version, start, end, caret, held, following, anchorLine.Value, anchorOffset.Value));
    }

    private void OnIntent(JsonElement root)
    {
        if (!TryBind(root, IntentFields, out var fields))
        {
            Fault(LogDocumentErrorKind.Protocol, "intent-shape", "The intent message had an unexpected shape.");
            return;
        }

        if (!TryGetRequiredString(fields, "session", out var session)
            || !string.Equals(session, _session, StringComparison.Ordinal))
        {
            Fault(LogDocumentErrorKind.Protocol, "intent-session", "The intent message did not belong to this session.");
            return;
        }

        if (!TryGetRequiredInt(fields, "version", out var version)
            || !TryGetRequiredString(fields, "action", out var actionText)
            || !TryGetRequiredInt(fields, "start", out var start)
            || !TryGetRequiredInt(fields, "end", out var end)
            || !TryGetRequiredInt(fields, "caret", out var caret)
            || !TryGetOptionalInt(fields, "pointerOffset", out var pointerOffset))
        {
            Fault(LogDocumentErrorKind.Protocol, "intent-fields", "The intent message fields were invalid.");
            return;
        }

        if (!TryResolveEventProjection(version, out _, out var chars))
        {
            ReportDropped("stale-intent", "A stale intent message did not match the current projection.");
            return;
        }

        if (!IsValidPositionRange(start, end, caret, chars))
        {
            Fault(LogDocumentErrorKind.Protocol, "intent-range", "The intent offsets were outside the projection.");
            return;
        }

        if (!TryMapIntentAction(actionText, out var action))
        {
            Fault(LogDocumentErrorKind.Protocol, "intent-action", "The intent action is not part of protocol 1.");
            return;
        }

        if (pointerOffset is int pointer && (pointer < 0 || pointer > chars || start != end))
        {
            Fault(LogDocumentErrorKind.Protocol, "intent-pointer", "The intent pointer offset was invalid.");
            return;
        }

        if (action == LogDocumentIntentAction.CopySelection && start == end)
        {
            Fault(LogDocumentErrorKind.Protocol, "intent-empty", "A copy-selection intent was sent for an empty range.");
            return;
        }

        RaiseIntent(new LogDocumentIntent(version, action, start, end, caret, pointerOffset));
    }

    private void OnVisible(JsonElement root)
    {
        if (!TryBind(root, VisibleFields, out var fields))
        {
            Fault(LogDocumentErrorKind.Protocol, "visible-shape", "The visible message had an unexpected shape.");
            return;
        }

        if (!TryGetRequiredString(fields, "session", out var session)
            || !string.Equals(session, _session, StringComparison.Ordinal))
        {
            Fault(LogDocumentErrorKind.Protocol, "visible-session", "The visible message did not belong to this session.");
            return;
        }

        if (!TryGetRequiredInt(fields, "version", out var version))
        {
            Fault(LogDocumentErrorKind.Protocol, "visible-fields", "The visible message fields were invalid.");
            return;
        }

        if (!TryResolveEventProjection(version, out var lineCount, out _))
        {
            return;
        }

        if (!TryGetRequiredInt(fields, "lastLine", out var lastLine)
            || lastLine < 0
            || lastLine > lineCount
            || !TryGetRequiredInt(fields, "targetLine", out var targetLine)
            || targetLine < 0
            || targetLine > lineCount
            || !TryGetRequiredBool(fields, "visible", out var visible)
            || !TryGetRequiredString(fields, "reason", out var reason)
            || reason.Length > 128
            || ContainsForbiddenCharacter(reason)
            || !TryGetOptionalDouble(fields, "top", out var top)
            || (top is double topValue && !double.IsFinite(topValue))
            || !TryGetOptionalDouble(fields, "bottom", out var bottom)
            || (bottom is double bottomValue && !double.IsFinite(bottomValue))
            || !TryGetOptionalDouble(fields, "clipHeight", out var clipHeight)
            || (clipHeight is double clipValue && !double.IsFinite(clipValue))
            || !TryGetRequiredDouble(fields, "scrollTop", out var scrollTop)
            || !TryGetRequiredDouble(fields, "scrollHeight", out var scrollHeight)
            || !TryGetOptionalDouble(fields, "scrollWidth", out var scrollWidth)
            || (scrollWidth is double widthValue && !double.IsFinite(widthValue))
            || !TryGetOptionalDouble(fields, "viewportWidth", out var viewportWidth)
            || (viewportWidth is double viewportValue && !double.IsFinite(viewportValue))
            || !TryGetOptionalBool(fields, "horizontalOverflow", out var horizontalOverflow)
            || !TryGetOptionalInt(fields, "lastRange", out var lastRange)
            || (lastRange is int range && (range < 0 || range > lineCount)))
        {
            Fault(LogDocumentErrorKind.Protocol, "visible-fields", "The visible message fields were invalid.");
            return;
        }

        RaiseVisibility(new LogDocumentVisibility(
            version, lastLine, targetLine, visible, reason, top, bottom,
            clipHeight, lastRange, scrollTop, scrollHeight, scrollWidth, viewportWidth, horizontalOverflow));
    }

    internal static Task<PlannedPublish> PreparePublishAsync(
        PublishBasis basis, LogDocumentUpdate update, CancellationToken cancellationToken)
        => Task.Run(() => BuildPlan(basis, update), cancellationToken);

    private static PlannedPublish BuildPlan(PublishBasis basis, LogDocumentUpdate update)
    {
        switch (update)
        {
            case LogDocumentInitial initial:
                return PlanInitial(basis, initial);
            case LogDocumentPatch patch:
                return PlanPatch(basis, patch);
            case LogDocumentReplace replace:
                return PlanReplace(basis, replace);
            default:
                throw new ArgumentException("Unknown log document update type.", nameof(update));
        }
    }

    private static PlannedPublish PlanInitial(PublishBasis basis, LogDocumentInitial initial)
    {
        if (basis.Version != 0 || basis.LineCount != 0 || basis.Lines.Length != 0)
        {
            throw new InvalidOperationException("The initial projection was already published.");
        }

        var lines = ValidateLines(initial.Lines, nameof(initial.Lines));
        if (string.IsNullOrEmpty(initial.Locale) || string.IsNullOrEmpty(initial.Theme))
        {
            throw new ArgumentException("The initial locale and theme are required.", nameof(initial));
        }

        ValidateLocale(initial.Locale);
        ValidateTheme(initial.Theme);
        var count = lines.Length;
        var chars = ComputeChars(lines);
        var wire = new InitWire
        {
            Type = "init",
            Protocol = ProtocolVersion,
            Session = basis.Session,
            Version = 1,
            Lines = lines,
            Locale = initial.Locale,
            Theme = initial.Theme,
            Follow = initial.Follow
        };
        var pending = new PendingPublish(PendingKind.Initial, 1, count, chars, lines);
        return new PlannedPublish(SerializeWire(wire), pending);
    }

    private static PlannedPublish PlanPatch(PublishBasis basis, LogDocumentPatch patch)
    {
        if (basis.Version < 1)
        {
            throw new InvalidOperationException("The initial projection must be published before a patch.");
        }

        if (basis.Lines.Length != basis.LineCount)
        {
            throw new InvalidOperationException("The host projection is inconsistent.");
        }

        if (patch.RemoveHead < 0 || patch.RemoveHead > basis.LineCount)
        {
            throw new ArgumentOutOfRangeException(
                nameof(patch), "removeHead must be within the current projection.");
        }

        var append = ValidateLines(patch.Append, nameof(patch.Append));
        var kept = basis.LineCount - patch.RemoveHead;
        if (kept + append.Length > MaxLineCount)
        {
            throw new ArgumentException("The patch would exceed the projection line capacity.", nameof(patch));
        }

        var result = new string[kept + append.Length];
        for (var i = 0; i < kept; i++)
        {
            result[i] = basis.Lines[patch.RemoveHead + i];
        }

        if (append.Length > 0)
        {
            Array.Copy(append, 0, result, kept, append.Length);
        }

        var count = result.Length;
        var chars = ComputeChars(result);
        var version = basis.Version + 1;
        var wire = new PatchWire
        {
            Type = "patch",
            Session = basis.Session,
            BaseVersion = basis.Version,
            Version = version,
            RemoveHead = patch.RemoveHead,
            Append = append,
            Follow = patch.Follow,
            Live = patch.Live
        };
        var pending = new PendingPublish(PendingKind.Patch, version, count, chars, result);
        return new PlannedPublish(SerializeWire(wire), pending);
    }

    private static PlannedPublish PlanReplace(PublishBasis basis, LogDocumentReplace replace)
    {
        if (basis.Version < 1)
        {
            throw new InvalidOperationException("The initial projection must be published before a replacement.");
        }

        var lines = ValidateLines(replace.Lines, nameof(replace.Lines));
        ValidateLocale(replace.Locale);
        ValidateTheme(replace.Theme);
        if ((replace.AnchorLine.HasValue || replace.AnchorOffset.HasValue)
            && (replace.Live || replace.Follow))
        {
            throw new ArgumentException(
                "An anchored replacement must be an explicit non-live, non-following replacement.", nameof(replace));
        }

        ResolveAnchor(replace.AnchorLine, replace.AnchorOffset, lines.Length, omitEmptyAnchor: false,
            out var anchorLine, out var anchorOffset);
        var count = lines.Length;
        var chars = ComputeChars(lines);
        var version = basis.Version + 1;
        var wire = new ReplaceWire
        {
            Type = "replace",
            Session = basis.Session,
            BaseVersion = basis.Version,
            Version = version,
            Lines = lines,
            Follow = replace.Follow,
            Live = replace.Live,
            AnchorLine = anchorLine,
            AnchorOffset = anchorOffset,
            Locale = replace.Locale,
            Theme = replace.Theme
        };
        var pending = new PendingPublish(PendingKind.Replace, version, count, chars, lines);
        return new PlannedPublish(SerializeWire(wire), pending);
    }

    private ViewRequest CaptureViewRequest(
        bool? follow,
        string? locale,
        string? theme,
        int? anchorLine,
        double? anchorOffset,
        bool? clearSelection)
    {
        if (follow is null && locale is null && theme is null && anchorLine is null
            && anchorOffset is null && clearSelection is null)
        {
            throw new ArgumentException("At least one view field is required.");
        }

        ValidateLocale(locale);
        ValidateTheme(theme);
        var lineCount = _pending?.ExpectedLineCount ?? _lineCount;
        ResolveAnchor(anchorLine, anchorOffset, lineCount, omitEmptyAnchor: true,
            out var resolvedLine, out var resolvedOffset);
        return new ViewRequest
        {
            Follow = follow,
            Locale = locale,
            Theme = theme,
            AnchorLine = resolvedLine,
            AnchorOffset = resolvedOffset,
            ClearSelection = clearSelection
        };
    }

    private void MergeDeferredView(ViewRequest request)
    {
        var target = _deferredView;
        if (target is null)
        {
            _deferredView = request;
            return;
        }

        target.Follow = request.Follow ?? target.Follow;
        target.Locale = request.Locale ?? target.Locale;
        target.Theme = request.Theme ?? target.Theme;
        target.ClearSelection = request.ClearSelection ?? target.ClearSelection;
        if (request.AnchorLine.HasValue)
        {
            target.AnchorLine = request.AnchorLine;
            target.AnchorOffset = request.AnchorOffset;
        }
    }

    private void ScheduleDeferredFlush()
    {
        if (_deferredFlushScheduled)
        {
            return;
        }

        _deferredFlushScheduled = true;
        _dispatcher.TryEnqueue(() =>
        {
            _deferredFlushScheduled = false;
            if (_state == HostState.Ready && _pending is null && _publishGate.CurrentCount != 0)
            {
                FlushDeferredView();
            }
        });
    }

    private void FlushDeferredView()
    {
        var request = _deferredView;
        if (request is null)
        {
            return;
        }

        _deferredView = null;
        if (IsDisposed || _state != HostState.Ready || _version < 1)
        {
            return;
        }

        if (!IsViewRequestValid(request))
        {
            ReportDropped("deferred-view-invalid", "The deferred view request no longer fits the current projection.");
            return;
        }

        if (!TryPostView(request, out var failure))
        {
            Fault(LogDocumentErrorKind.Protocol, "view-post-failed",
                "The deferred view message could not be posted.", failure);
        }
    }

    private bool IsViewRequestValid(ViewRequest request)
    {
        if (request.AnchorLine is int line)
        {
            if (_lineCount == 0 || line < 1 || line > _lineCount)
            {
                return false;
            }

            return request.AnchorOffset is double offset
                   && double.IsFinite(offset)
                   && offset >= MinAnchorOffsetDip
                   && offset <= MaxAnchorOffsetDip;
        }

        return request.AnchorOffset is null;
    }

    private bool TryPostView(ViewRequest request, out Exception? failure)
    {
        failure = null;
        if (IsDisposed || _state != HostState.Ready || _version < 1 || _core is null)
        {
            failure = new InvalidOperationException("The log document host is not available for a view message.");
            return false;
        }

        try
        {
            var wire = new ViewWire
            {
                Type = "view",
                Session = _session,
                Version = _version,
                Follow = request.Follow,
                AnchorLine = request.AnchorLine,
                AnchorOffset = request.AnchorOffset,
                Locale = request.Locale,
                Theme = request.Theme,
                ClearSelection = request.ClearSelection
            };
            PostToDocument(SerializeWire(wire));
            return true;
        }
        catch (Exception ex)
        {
            failure = ex;
            return false;
        }
    }

    private void PostToDocument(string json)
    {
        var core = _core;
        if (core is null || !string.Equals(core.Source, DocumentUrl, StringComparison.Ordinal))
        {
            throw new InvalidOperationException("The active document is not the local log view.");
        }

        core.PostWebMessageAsJson(json);
    }

    private void Fault(LogDocumentErrorKind kind, string code, string detail, Exception? exception = null)
    {
        if (IsDisposed || _state == HostState.Faulted)
        {
            return;
        }

        _state = HostState.Faulted;
        _faultKind = kind;
        _faultCode = code;
        _deferredView = null;
        var pending = _pending;
        _pending = null;
        var error = new LogDocumentError(kind, code, detail, true, exception);
        _lastError = error;
        _ready.TrySetResult(error);
        UnsubscribeCore();
        try
        {
            _core?.Stop();
        }
        catch
        {
            // The core may already be gone.
        }

        if (pending is not null)
        {
            pending.Completion.TrySetResult(kind == LogDocumentErrorKind.Protocol
                ? LogDocumentAck.Fault(code)
                : LogDocumentAck.Unavailable(code));
        }

        RaiseError(error);
    }

    private void FaultUnavailable(string code, string detail, Exception? exception = null)
    {
        Fault(LogDocumentErrorKind.Unavailable, code, detail, exception);
    }

    private LogDocumentAck FaultedAck()
    {
        return _faultKind == LogDocumentErrorKind.Protocol
            ? LogDocumentAck.Fault(_faultCode)
            : LogDocumentAck.Unavailable(_faultCode);
    }

    private LogDocumentAck CancelledOrDisposedAck(CancellationToken cancellationToken)
    {
        if (IsDisposed)
        {
            return LogDocumentAck.Unavailable("disposed");
        }

        if (cancellationToken.IsCancellationRequested)
        {
            return LogDocumentAck.Unavailable("cancelled", cancelled: true);
        }

        return LogDocumentAck.Unavailable("cancelled");
    }

    private void ReportDropped(string code, string detail)
    {
        if (IsDisposed || _state == HostState.Faulted)
        {
            return;
        }

        var error = new LogDocumentError(LogDocumentErrorKind.Protocol, code, detail, false);
        _lastError = error;
        RaiseError(error);
    }

    private void RaiseInteraction(LogDocumentInteraction interaction)
    {
        var handler = InteractionReceived;
        if (handler is null)
        {
            return;
        }

        try
        {
            handler(this, interaction);
        }
        catch
        {
            // A page-level subscriber must not break the bridge.
        }
    }

    private void RaiseIntent(LogDocumentIntent intent)
    {
        var handler = IntentReceived;
        if (handler is null)
        {
            return;
        }

        try
        {
            handler(this, intent);
        }
        catch
        {
            // A page-level subscriber must not break the bridge.
        }
    }

    private void RaiseVisibility(LogDocumentVisibility visibility)
    {
        var handler = VisibilityReceived;
        if (handler is null)
        {
            return;
        }

        try
        {
            handler(this, visibility);
        }
        catch
        {
            // A page-level subscriber must not break the bridge.
        }
    }

    private void RaiseError(LogDocumentError error)
    {
        var handler = ErrorReceived;
        if (handler is null)
        {
            return;
        }

        try
        {
            handler(this, error);
        }
        catch
        {
            // Error reporting must not break the bridge.
        }
    }

    private void VerifyUiThread()
    {
        if (!_dispatcher.HasThreadAccess)
        {
            throw new InvalidOperationException("LogDocumentHost must be used from the UI thread.");
        }
    }

    private void ThrowIfDisposed()
    {
        if (IsDisposed)
        {
            throw new ObjectDisposedException(nameof(LogDocumentHost));
        }
    }

    private bool TryResolveEventProjection(int version, out int lineCount, out int chars)
    {
        if (version == _version)
        {
            lineCount = _lineCount;
            chars = _chars;
            return true;
        }

        var pending = _pending;
        if (pending is not null && pending.Version == version)
        {
            lineCount = pending.ExpectedLineCount;
            chars = pending.ExpectedChars;
            return true;
        }

        lineCount = 0;
        chars = 0;
        return false;
    }

    private static bool IsValidPositionRange(int start, int end, int caret, int chars)
    {
        return start >= 0
               && end >= 0
               && caret >= 0
               && start <= end
               && start <= chars
               && end <= chars
               && caret <= chars;
    }

    private static bool IsValidAnchor(int anchorLine, double anchorOffset, int lineCount)
    {
        if (!double.IsFinite(anchorOffset)
            || anchorOffset < MinAnchorOffsetDip
            || anchorOffset > MaxAnchorOffsetDip)
        {
            return false;
        }

        if (lineCount == 0)
        {
            return anchorLine == 0 && anchorOffset == 0d;
        }

        return anchorLine >= 1 && anchorLine <= lineCount;
    }

    private static bool TryMapIntentAction(string value, out LogDocumentIntentAction action)
    {
        switch (value)
        {
            case "copySelection":
                action = LogDocumentIntentAction.CopySelection;
                return true;
            case "copyRecords":
                action = LogDocumentIntentAction.CopyRecords;
                return true;
            case "copyMessages":
                action = LogDocumentIntentAction.CopyMessages;
                return true;
            case "inspect":
                action = LogDocumentIntentAction.Inspect;
                return true;
            case "deleteSelected":
                action = LogDocumentIntentAction.DeleteSelected;
                return true;
            default:
                action = default;
                return false;
        }
    }

    private static void ResolveAnchor(
        int? anchorLine,
        double? anchorOffset,
        int lineCount,
        bool omitEmptyAnchor,
        out int? resolvedLine,
        out double? resolvedOffset)
    {
        if (!anchorLine.HasValue)
        {
            if (anchorOffset.HasValue)
            {
                throw new ArgumentException("anchorOffset requires anchorLine.");
            }

            resolvedLine = null;
            resolvedOffset = null;
            return;
        }

        if (lineCount == 0)
        {
            if (omitEmptyAnchor && anchorLine.Value == 0 && (!anchorOffset.HasValue || anchorOffset.Value == 0d))
            {
                resolvedLine = null;
                resolvedOffset = null;
                return;
            }

            throw new ArgumentOutOfRangeException(nameof(anchorLine), "An anchor requires a non-empty projection.");
        }

        if (anchorLine.Value < 1 || anchorLine.Value > lineCount)
        {
            throw new ArgumentOutOfRangeException(nameof(anchorLine), "anchorLine must be within the projection.");
        }

        var offset = anchorOffset ?? 0d;
        ValidateAnchorOffset(offset);
        resolvedLine = anchorLine;
        resolvedOffset = offset;
    }

    private static void ValidateAnchorOffset(double offset)
    {
        if (!double.IsFinite(offset) || offset < MinAnchorOffsetDip || offset > MaxAnchorOffsetDip)
        {
            throw new ArgumentOutOfRangeException(nameof(offset),
                "anchorOffset must be a finite DIP value in the protocol range.");
        }
    }

    private static void ValidateLocale(string? locale)
    {
        if (locale is not null
            && !string.Equals(locale, "en-US", StringComparison.Ordinal)
            && !string.Equals(locale, "zh-CN", StringComparison.Ordinal))
        {
            throw new ArgumentException("locale must be en-US or zh-CN.", nameof(locale));
        }
    }

    private static void ValidateTheme(string? theme)
    {
        if (theme is not null
            && !string.Equals(theme, "light", StringComparison.Ordinal)
            && !string.Equals(theme, "dark", StringComparison.Ordinal))
        {
            throw new ArgumentException("theme must be light or dark.", nameof(theme));
        }
    }

    private static string[] ValidateLines(IReadOnlyList<string>? lines, string parameterName)
    {
        if (lines is null)
        {
            throw new ArgumentNullException(parameterName);
        }

        if (lines.Count > MaxLineCount)
        {
            throw new ArgumentOutOfRangeException(parameterName, "The projection exceeds the line capacity.");
        }

        var copy = new string[lines.Count];
        for (var i = 0; i < lines.Count; i++)
        {
            var line = lines[i];
            if (line is null)
            {
                throw new ArgumentException("A projection line is null.", parameterName);
            }

            if (line.Length == 0 || line.Length > MaxLineUtf16Units)
            {
                throw new ArgumentException("A projection line is outside the UTF-16 length bounds.", parameterName);
            }

            if (ContainsForbiddenCharacter(line))
            {
                throw new ArgumentException("A projection line contains a forbidden control character.", parameterName);
            }

            copy[i] = line;
        }

        return copy;
    }

    private static bool ContainsForbiddenCharacter(string line)
    {
        foreach (var character in line)
        {
            if (character <= '\u001f'
                || (character >= '\u007f' && character <= '\u009f')
                || character == '\u2028'
                || character == '\u2029')
            {
                return true;
            }
        }

        return false;
    }

    private static int ComputeChars(string[] lines)
    {
        long total = lines.Length == 0 ? 0 : lines.Length - 1;
        foreach (var line in lines)
        {
            total += line.Length;
        }

        if (total > int.MaxValue)
        {
            throw new ArgumentOutOfRangeException(nameof(lines), "The projection character count is too large.");
        }

        return (int)total;
    }

    private static string SerializeWire(object wire)
    {
        return JsonSerializer.Serialize(wire, wire.GetType(), JsonOptions);
    }

    private static bool TryBind(JsonElement root, string[] allowed, out Dictionary<string, JsonElement> fields)
    {
        fields = new Dictionary<string, JsonElement>(StringComparer.Ordinal);
        foreach (var property in root.EnumerateObject())
        {
            if (!fields.TryAdd(property.Name, property.Value))
            {
                return false;
            }

            if (Array.IndexOf(allowed, property.Name) < 0)
            {
                return false;
            }
        }

        return true;
    }

    private static bool TryGetRequiredString(
        Dictionary<string, JsonElement> fields,
        string name,
        out string value)
    {
        value = "";
        if (!fields.TryGetValue(name, out var element) || element.ValueKind != JsonValueKind.String)
        {
            return false;
        }

        value = element.GetString() ?? "";
        return true;
    }

    private static bool TryGetRequiredInt(
        Dictionary<string, JsonElement> fields,
        string name,
        out int value)
    {
        value = 0;
        return fields.TryGetValue(name, out var element)
               && element.ValueKind == JsonValueKind.Number
               && element.TryGetInt32(out value);
    }

    private static bool TryGetRequiredBool(
        Dictionary<string, JsonElement> fields,
        string name,
        out bool value)
    {
        value = false;
        if (!fields.TryGetValue(name, out var element)
            || (element.ValueKind != JsonValueKind.True && element.ValueKind != JsonValueKind.False))
        {
            return false;
        }

        value = element.GetBoolean();
        return true;
    }

    private static bool TryGetOptionalInt(
        Dictionary<string, JsonElement> fields,
        string name,
        out int? value)
    {
        value = null;
        if (!fields.TryGetValue(name, out var element) || element.ValueKind == JsonValueKind.Null)
        {
            return true;
        }

        if (element.ValueKind != JsonValueKind.Number || !element.TryGetInt32(out var parsed))
        {
            return false;
        }

        value = parsed;
        return true;
    }

    private static bool TryGetOptionalDouble(
        Dictionary<string, JsonElement> fields,
        string name,
        out double? value)
    {
        value = null;
        if (!fields.TryGetValue(name, out var element) || element.ValueKind == JsonValueKind.Null)
        {
            return true;
        }

        if (element.ValueKind != JsonValueKind.Number || !element.TryGetDouble(out var parsed))
        {
            return false;
        }

        value = parsed;
        return true;
    }

    private static bool TryGetRequiredDouble(
        Dictionary<string, JsonElement> fields,
        string name,
        out double value)
    {
        value = 0d;
        if (!TryGetOptionalDouble(fields, name, out var optional)
            || optional is not double parsed
            || !double.IsFinite(parsed))
        {
            return false;
        }

        value = parsed;
        return true;
    }

    private static bool TryGetOptionalBool(
        Dictionary<string, JsonElement> fields,
        string name,
        out bool? value)
    {
        value = null;
        if (!fields.TryGetValue(name, out var element) || element.ValueKind == JsonValueKind.Null)
        {
            return true;
        }

        if (element.ValueKind != JsonValueKind.True && element.ValueKind != JsonValueKind.False)
        {
            return false;
        }

        value = element.GetBoolean();
        return true;
    }

    private static bool IsReasonCode(string value)
    {
        if (value.Length == 0 || value.Length > 64)
        {
            return false;
        }

        foreach (var character in value)
        {
            var valid = (character >= 'a' && character <= 'z')
                        || (character >= 'A' && character <= 'Z')
                        || (character >= '0' && character <= '9')
                        || character == '-';
            if (!valid)
            {
                return false;
            }
        }

        return true;
    }

    private static bool IsViewRejectionReason(string reason)
    {
        return string.Equals(reason, "bad-message", StringComparison.Ordinal)
               || string.Equals(reason, "bad-session", StringComparison.Ordinal)
               || string.Equals(reason, "stale-view", StringComparison.Ordinal)
               || string.Equals(reason, "bad-anchor", StringComparison.Ordinal)
               || string.Equals(reason, "bad-locale", StringComparison.Ordinal)
               || string.Equals(reason, "bad-theme", StringComparison.Ordinal)
               || string.Equals(reason, "not-initialized", StringComparison.Ordinal);
    }

    private static string NormalizeDirectory(string path)
    {
        return Path.TrimEndingDirectorySeparator(Path.GetFullPath(path));
    }

    private static bool PathsEqual(string? left, string? right)
    {
        if (string.IsNullOrEmpty(left) || string.IsNullOrEmpty(right))
        {
            return false;
        }

        try
        {
            return string.Equals(
                NormalizeDirectory(left), NormalizeDirectory(right), StringComparison.OrdinalIgnoreCase);
        }
        catch
        {
            return false;
        }
    }

    private static bool IsSameOrSubPath(string path, string root)
    {
        if (string.IsNullOrEmpty(path) || string.IsNullOrEmpty(root))
        {
            return false;
        }

        if (string.Equals(path, root, StringComparison.OrdinalIgnoreCase))
        {
            return true;
        }

        var prefix = root.EndsWith(Path.DirectorySeparatorChar)
            ? root
            : root + Path.DirectorySeparatorChar;
        return path.StartsWith(prefix, StringComparison.OrdinalIgnoreCase);
    }

    private enum HostState
    {
        Created,
        Initializing,
        Ready,
        Faulted,
        Disposed
    }

    internal enum PendingKind
    {
        Initial,
        Patch,
        Replace
    }

    internal readonly record struct PublishBasis(string Session, int Version, int LineCount, string[] Lines);

    internal sealed class PlannedPublish
    {
        public PlannedPublish(string json, PendingPublish pending)
        {
            Json = json;
            Pending = pending;
        }

        public string Json
        {
            get;
        }

        public PendingPublish Pending
        {
            get;
        }
    }

    internal sealed class PendingPublish
    {
        public PendingPublish(PendingKind kind, int version, int expectedLineCount, int expectedChars, string[] resultLines)
        {
            Kind = kind;
            Version = version;
            ExpectedLineCount = expectedLineCount;
            ExpectedChars = expectedChars;
            ResultLines = resultLines;
            Completion = new TaskCompletionSource<LogDocumentAck>(TaskCreationOptions.RunContinuationsAsynchronously);
        }

        public PendingKind Kind
        {
            get;
        }

        public int Version
        {
            get;
        }

        public int ExpectedLineCount
        {
            get;
        }

        public int ExpectedChars
        {
            get;
        }

        public string[] ResultLines
        {
            get;
        }

        public TaskCompletionSource<LogDocumentAck> Completion
        {
            get;
        }
    }

    private sealed class ViewRequest
    {
        public bool? Follow
        {
            get; set;
        }

        public string? Locale
        {
            get; set;
        }

        public string? Theme
        {
            get; set;
        }

        public int? AnchorLine
        {
            get; set;
        }

        public double? AnchorOffset
        {
            get; set;
        }

        public bool? ClearSelection
        {
            get; set;
        }

        public bool HasAny =>
            Follow.HasValue
            || Locale is not null
            || Theme is not null
            || AnchorLine.HasValue
            || ClearSelection.HasValue;
    }

    private sealed class InitWire
    {
        public string Type { get; init; } = "init";

        public int Protocol
        {
            get; init;
        }

        public string Session { get; init; } = "";

        public int Version
        {
            get; init;
        }

        public string[] Lines { get; init; } = Array.Empty<string>();

        public string Locale { get; init; } = "";

        public string Theme { get; init; } = "";

        public bool Follow
        {
            get; init;
        }
    }

    private sealed class PatchWire
    {
        public string Type { get; init; } = "patch";

        public string Session { get; init; } = "";

        public int BaseVersion
        {
            get; init;
        }

        public int Version
        {
            get; init;
        }

        public int RemoveHead
        {
            get; init;
        }

        public string[] Append { get; init; } = Array.Empty<string>();

        public bool Follow
        {
            get; init;
        }

        public bool? Live
        {
            get; init;
        }
    }

    private sealed class ReplaceWire
    {
        public string Type { get; init; } = "replace";

        public string Session { get; init; } = "";

        public int BaseVersion
        {
            get; init;
        }

        public int Version
        {
            get; init;
        }

        public string[] Lines { get; init; } = Array.Empty<string>();

        public bool Follow
        {
            get; init;
        }

        public bool Live
        {
            get; init;
        }

        public int? AnchorLine
        {
            get; init;
        }

        public double? AnchorOffset
        {
            get; init;
        }

        public string? Locale
        {
            get; init;
        }

        public string? Theme
        {
            get; init;
        }
    }

    private sealed class ViewWire
    {
        public string Type { get; init; } = "view";

        public string Session { get; init; } = "";

        public int Version
        {
            get; init;
        }

        public bool? Follow
        {
            get; init;
        }

        public int? AnchorLine
        {
            get; init;
        }

        public double? AnchorOffset
        {
            get; init;
        }

        public string? Locale
        {
            get; init;
        }

        public string? Theme
        {
            get; init;
        }

        public bool? ClearSelection
        {
            get; init;
        }
    }
}

internal abstract record LogDocumentUpdate;

internal sealed record LogDocumentInitial(
    IReadOnlyList<string> Lines,
    string Locale,
    string Theme,
    bool Follow = true) : LogDocumentUpdate;

internal sealed record LogDocumentPatch(
    int RemoveHead,
    IReadOnlyList<string> Append,
    bool Follow = true,
    bool? Live = null) : LogDocumentUpdate;

internal sealed record LogDocumentReplace(
    IReadOnlyList<string> Lines,
    bool Follow = true,
    bool Live = true,
    int? AnchorLine = null,
    double? AnchorOffset = null,
    string? Locale = null,
    string? Theme = null) : LogDocumentUpdate;

internal enum LogDocumentAckStatus
{
    Applied,
    Held,
    Unavailable,
    ProtocolFault
}

internal sealed record LogDocumentAck(
    LogDocumentAckStatus Status,
    int Version,
    int LineCount,
    int CharCount,
    string Reason,
    bool IsFatal = false,
    bool IsCancelled = false,
    bool IsTimeout = false,
    double? BrowserCommitMilliseconds = null)
{
    public bool IsApplied => Status == LogDocumentAckStatus.Applied;

    public static LogDocumentAck Applied(int version, int lineCount, int charCount, double? commitMs = null)
    {
        return new LogDocumentAck(
            LogDocumentAckStatus.Applied, version, lineCount, charCount, "applied", false, false, false, commitMs);
    }

    public static LogDocumentAck Held(int version, string reason)
    {
        return new LogDocumentAck(LogDocumentAckStatus.Held, version, 0, 0, reason);
    }

    public static LogDocumentAck Unavailable(string reason, bool cancelled = false, bool timedOut = false)
    {
        return new LogDocumentAck(
            LogDocumentAckStatus.Unavailable, 0, 0, 0, reason, false, cancelled, timedOut, null);
    }

    public static LogDocumentAck Fault(string reason, bool fatal = true)
    {
        return new LogDocumentAck(LogDocumentAckStatus.ProtocolFault, 0, 0, 0, reason, fatal, false, false, null);
    }
}

internal enum LogDocumentErrorKind
{
    Unavailable,
    Protocol
}

internal sealed record LogDocumentError(
    LogDocumentErrorKind Kind,
    string Code,
    string Detail,
    bool IsFatal,
    Exception? Exception = null);

internal sealed record LogDocumentInteraction(
    int Version,
    int Start,
    int End,
    int Caret,
    bool Held,
    bool Following,
    int AnchorLine,
    double AnchorOffset);

internal enum LogDocumentIntentAction
{
    CopySelection,
    CopyRecords,
    CopyMessages,
    Inspect,
    DeleteSelected
}

internal sealed record LogDocumentIntent(
    int Version,
    LogDocumentIntentAction Action,
    int Start,
    int End,
    int Caret,
    int? PointerOffset);

internal sealed record LogDocumentVisibility(
    int Version,
    int LastLine,
    int TargetLine,
    bool Visible,
    string Reason,
    double? Top,
    double? Bottom,
    double? ClipHeight,
    int? LastRange,
    double ScrollTop,
    double ScrollHeight,
    double? ScrollWidth,
    double? ViewportWidth,
    bool? HorizontalOverflow);
