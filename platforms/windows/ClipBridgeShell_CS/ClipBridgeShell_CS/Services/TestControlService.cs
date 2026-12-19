using System.IO.Pipes;
using System.Text;
using System.Text.Json.Nodes;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;
using ClipBridgeShell_CS.ViewModels;
using ClipBridgeShell_CS.Views;

using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Named-pipe JSON-RPC control server active ONLY when launched with
/// <c>--test-mode --test-pipe &lt;name&gt;</c>. Drives page navigation, theme/language
/// switching, non-activating resize, fixture seeding, QuickPaste preview, and
/// visual-tree layout inspection for automated UI verification.
/// </summary>
public sealed class TestControlService : IDisposable
{
    private readonly LaunchOptions _options;
    private readonly CoreLifecycleHost _coreHost;
    private readonly NavigationService _navigation;
    private readonly ThemeSelectorService _themeSelector;
    private readonly LocalizationService _localization;
    private readonly LocalSettingsService _settings;
    private readonly ClipboardIngestionService _ingestion;
    private readonly HistoryStore _history;
    private readonly HistoryViewModel _historyViewModel;
    private readonly QuickPasteViewModel _quickPasteViewModel;

    private CancellationTokenSource? _cts;
    private Task? _serverLoop;
    private DispatcherQueue? _dispatcher;
    private Action? _shutdownCallback;
    private QuickPasteWindow? _testQuickPasteWindow;

    public TestControlService(
        LaunchOptions options,
        CoreLifecycleHost coreHost,
        NavigationService navigation,
        ThemeSelectorService themeSelector,
        LocalizationService localization,
        LocalSettingsService settings,
        ClipboardIngestionService ingestion,
        HistoryStore history,
        HistoryViewModel historyViewModel,
        QuickPasteViewModel quickPasteViewModel)
    {
        _options = options ?? throw new ArgumentNullException(nameof(options));
        _coreHost = coreHost ?? throw new ArgumentNullException(nameof(coreHost));
        _navigation = navigation ?? throw new ArgumentNullException(nameof(navigation));
        _themeSelector = themeSelector ?? throw new ArgumentNullException(nameof(themeSelector));
        _localization = localization ?? throw new ArgumentNullException(nameof(localization));
        _settings = settings ?? throw new ArgumentNullException(nameof(settings));
        _ingestion = ingestion ?? throw new ArgumentNullException(nameof(ingestion));
        _history = history ?? throw new ArgumentNullException(nameof(history));
        _historyViewModel = historyViewModel ?? throw new ArgumentNullException(nameof(historyViewModel));
        _quickPasteViewModel = quickPasteViewModel ?? throw new ArgumentNullException(nameof(quickPasteViewModel));
    }

    public void Start(DispatcherQueue dispatcher, Action shutdownCallback)
    {
        if (!_options.TestMode || string.IsNullOrWhiteSpace(_options.TestPipe))
        {
            return;
        }

        _dispatcher = dispatcher;
        _shutdownCallback = shutdownCallback;
        _cts = new CancellationTokenSource();
        _serverLoop = Task.Run(() => RunServerLoopAsync(_options.TestPipe!, _cts.Token));
    }

    public void Dispose()
    {
        try
        {
            _cts?.Cancel();
        }
        catch (Exception)
        {
        }

        if (_testQuickPasteWindow is not null)
        {
            try { _testQuickPasteWindow.Close(); }
            catch (Exception) { }
            _testQuickPasteWindow = null;
        }

        _cts?.Dispose();
        _cts = null;
    }

    private async Task RunServerLoopAsync(string pipeName, CancellationToken ct)
    {
        while (!ct.IsCancellationRequested)
        {
            try
            {
                using var pipe = new NamedPipeServerStream(
                    pipeName,
                    PipeDirection.InOut,
                    1,
                    PipeTransmissionMode.Byte,
                    PipeOptions.Asynchronous);

                await pipe.WaitForConnectionAsync(ct).ConfigureAwait(false);
                using var reader = new StreamReader(pipe, Encoding.UTF8, detectEncodingFromByteOrderMarks: false, bufferSize: 4096, leaveOpen: true);
                using var writer = new StreamWriter(pipe, new UTF8Encoding(false), bufferSize: 4096, leaveOpen: true) { AutoFlush = true };

                while (!ct.IsCancellationRequested && pipe.IsConnected)
                {
                    var line = await reader.ReadLineAsync(ct).ConfigureAwait(false);
                    if (line is null)
                    {
                        break;
                    }

                    if (string.IsNullOrWhiteSpace(line))
                    {
                        continue;
                    }

                    var response = await HandleLineAsync(line).ConfigureAwait(false);
                    await writer.WriteLineAsync(response.ToJsonString()).ConfigureAwait(false);
                }
            }
            catch (OperationCanceledException)
            {
                break;
            }
            catch (Exception)
            {
                await Task.Delay(50, ct).ConfigureAwait(false);
            }
        }
    }

    private async Task<JsonObject> HandleLineAsync(string line)
    {
        try
        {
            var req = JsonNode.Parse(line)?.AsObject();
            var cmd = req?["cmd"]?.GetValue<string>()?.Trim() ?? string.Empty;
            if (cmd.Length == 0)
            {
                return Error("missing cmd");
            }

            return await RunOnUiThreadAsync(() => ExecuteCommandAsync(cmd, req!)).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            return Error($"{ex.GetType().Name}: {ex.Message}");
        }
    }

    private Task<JsonObject> RunOnUiThreadAsync(Func<Task<JsonObject>> action)
    {
        var tcs = new TaskCompletionSource<JsonObject>(TaskCreationOptions.RunContinuationsAsynchronously);
        var dispatcher = _dispatcher;
        if (dispatcher is null)
        {
            return Task.FromResult(Error("dispatcher unavailable"));
        }

        if (!dispatcher.TryEnqueue(async () =>
            {
                try
                {
                    var result = await action().ConfigureAwait(true);
                    tcs.TrySetResult(result);
                }
                catch (Exception ex)
                {
                    tcs.TrySetResult(Error($"{ex.GetType().Name}: {ex.Message}"));
                }
            }))
        {
            tcs.TrySetResult(Error("failed to enqueue on UI dispatcher"));
        }

        return tcs.Task;
    }

    private async Task<JsonObject> ExecuteCommandAsync(string cmd, JsonObject req)
    {
        var window = App.MainWindow;
        if (window is null)
        {
            return Error("main window not initialized");
        }

        switch (cmd)
        {
            case "ping":
                return TestLayoutInspector.InspectMainWindow(
                    window, _coreHost, _localization, _themeSelector, _navigation);

            case "navigate":
                {
                    var page = req["page"]?.GetValue<string>() ?? ShellPageKeys.Home;
                    _navigation.NavigateTo(page);
                    await SettleLayoutAsync(window, 120).ConfigureAwait(true);
                    return TestLayoutInspector.InspectMainWindow(
                        window, _coreHost, _localization, _themeSelector, _navigation);
                }

            case "setTheme":
                {
                    var theme = req["theme"]?.GetValue<string>() ?? "Default";
                    await _themeSelector.SetThemeAsync(theme).ConfigureAwait(true);
                    await SettleLayoutAsync(window, 120).ConfigureAwait(true);
                    return TestLayoutInspector.InspectMainWindow(
                        window, _coreHost, _localization, _themeSelector, _navigation);
                }

            case "setLanguage":
                {
                    var lang = req["language"]?.GetValue<string>() ?? "zh-CN";
                    await _localization.SetLanguageAsync(lang).ConfigureAwait(true);
                    await SettleLayoutAsync(window, 150).ConfigureAwait(true);
                    return TestLayoutInspector.InspectMainWindow(
                        window, _coreHost, _localization, _themeSelector, _navigation);
                }

            case "resize":
                {
                    var w = req["width"]?.GetValue<int>() ?? 1280;
                    var h = req["height"]?.GetValue<int>() ?? 760;
                    var hwnd = WinRT.Interop.WindowNative.GetWindowHandle(window);
                    TestWindowInterop.ResizeNoActivate(hwnd, w, h);
                    await SettleLayoutAsync(window, 120).ConfigureAwait(true);
                    return TestLayoutInspector.InspectMainWindow(
                        window, _coreHost, _localization, _themeSelector, _navigation);
                }

            case "setLogsEnabled":
                {
                    var enabled = req["enabled"]?.GetValue<bool>() ?? true;
                    await _settings.SaveAsync(_settings.Current with { EnableLogsPage = enabled }).ConfigureAwait(true);
                    await SettleLayoutAsync(window, 80).ConfigureAwait(true);
                    return new JsonObject { ["ok"] = true, ["enableLogsPage"] = enabled };
                }

            case "setAcrylicDisabled":
                {
                    var disabled = req["disabled"]?.GetValue<bool>() ?? false;
                    await _settings.SaveAsync(_settings.Current with { DisableAcrylicOnStatsCards = disabled }).ConfigureAwait(true);
                    await SettleLayoutAsync(window, 80).ConfigureAwait(true);
                    return new JsonObject { ["ok"] = true, ["disableAcrylicOnStatsCards"] = disabled };
                }

            case "seedFixture":
                return await SeedDeterministicFixtureAsync(window).ConfigureAwait(true);

            case "selectHistory":
                {
                    var kindFilter = req["kind"]?.GetValue<string>();
                    await _historyViewModel.SetQueryAsync(string.Empty).ConfigureAwait(true);
                    var target = string.IsNullOrWhiteSpace(kindFilter)
                        ? _historyViewModel.Items.FirstOrDefault()
                        : _historyViewModel.Items.FirstOrDefault(i =>
                            string.Equals(i.Item.Kind.ToString(), kindFilter, StringComparison.OrdinalIgnoreCase));
                    if (target is not null)
                    {
                        _historyViewModel.SelectedItem = target;
                        await SettleLayoutAsync(window, 180).ConfigureAwait(true);
                    }

                    return new JsonObject
                    {
                        ["ok"] = true,
                        ["selectedId"] = target?.ItemId ?? string.Empty,
                        ["selectedKind"] = target?.Item.Kind.ToString() ?? string.Empty,
                        ["totalItems"] = _historyViewModel.Items.Count,
                    };
                }

            case "historySearch":
                {
                    var query = req["query"]?.GetValue<string>() ?? string.Empty;
                    await _historyViewModel.SetQueryAsync(query).ConfigureAwait(true);
                    await SettleLayoutAsync(window, 150).ConfigureAwait(true);
                    var layout = TestLayoutInspector.InspectMainWindow(
                        window, _coreHost, _localization, _themeSelector, _navigation);
                    layout["interaction"] = new JsonObject
                    {
                        ["query"] = query,
                        ["matchCount"] = _historyViewModel.Items.Count,
                    };
                    return layout;
                }

            case "historyFilter":
                {
                    var kindIndex = req["kindIndex"]?.GetValue<int>() ?? 0;
                    var pinnedOnly = req["pinnedOnly"]?.GetValue<bool>() ?? false;
                    await _historyViewModel.SetKindFilterAsync(kindIndex).ConfigureAwait(true);
                    await _historyViewModel.SetPinnedOnlyAsync(pinnedOnly).ConfigureAwait(true);
                    await SettleLayoutAsync(window, 150).ConfigureAwait(true);
                    var layout = TestLayoutInspector.InspectMainWindow(
                        window, _coreHost, _localization, _themeSelector, _navigation);
                    layout["interaction"] = new JsonObject
                    {
                        ["kindIndex"] = kindIndex,
                        ["pinnedOnly"] = pinnedOnly,
                        ["matchCount"] = _historyViewModel.Items.Count,
                    };
                    return layout;
                }

            case "historyTogglePin":
                {
                    _historyViewModel.SelectedItem ??= _historyViewModel.Items.FirstOrDefault();

                    var before = _historyViewModel.SelectedItem?.IsPinned ?? false;
                    await _historyViewModel.TogglePinSelectedAsync().ConfigureAwait(true);
                    await SettleLayoutAsync(window, 150).ConfigureAwait(true);
                    var after = _historyViewModel.SelectedItem?.IsPinned ?? false;
                    var layout = TestLayoutInspector.InspectMainWindow(
                        window, _coreHost, _localization, _themeSelector, _navigation);
                    layout["interaction"] = new JsonObject
                    {
                        ["beforePinned"] = before,
                        ["afterPinned"] = after,
                        ["toggled"] = before != after,
                    };
                    return layout;
                }

            case "showQuickPaste":
                {
                    _testQuickPasteWindow ??= new QuickPasteWindow(_quickPasteViewModel);

                    _quickPasteViewModel.RefreshRecent();
                    var qpHwnd = WinRT.Interop.WindowNative.GetWindowHandle(_testQuickPasteWindow);
                    TestWindowInterop.ShowBottomNoActivate(qpHwnd, 440, 520);
                    await SettleLayoutAsync(_testQuickPasteWindow, 150).ConfigureAwait(true);
                    return TestLayoutInspector.InspectQuickPasteWindow(_testQuickPasteWindow);
                }

            case "hideQuickPaste":
                {
                    _testQuickPasteWindow?.AppWindow.Hide();
                    return new JsonObject { ["ok"] = true };
                }

            case "inspectLayout":
                {
                    var target = req["target"]?.GetValue<string>() ?? "main";
                    if (string.Equals(target, "quickpaste", StringComparison.OrdinalIgnoreCase)
                        && _testQuickPasteWindow is not null)
                    {
                        return TestLayoutInspector.InspectQuickPasteWindow(_testQuickPasteWindow);
                    }

                    return TestLayoutInspector.InspectMainWindow(
                        window, _coreHost, _localization, _themeSelector, _navigation);
                }

            case "shutdown":
                {
                    _shutdownCallback?.Invoke();
                    return new JsonObject { ["ok"] = true };
                }

            default:
                return Error($"unknown command: {cmd}");
        }
    }

    private async Task<JsonObject> SeedDeterministicFixtureAsync(Window window)
    {
        if (_coreHost.State != CoreState.Ready)
        {
            return Error($"core not ready (state={_coreHost.State})");
        }

        var text1 = "ClipBridge E2EE clipboard sync deterministic fixture — line 1\nSecond line with UTF-8 中文测试内容";
        var text2 = "https://github.com/RyanZhou416/ClipBridge — Pinned release checklist";
        var r1 = await _ingestion.IngestSnapshotAsync(new ClipboardSnapshot(
            NativeCore.ItemKind.Text,
            new[] { new SnapshotRepresentation("text/plain;charset=utf-8", null, Encoding.UTF8.GetBytes(text1), null) },
            text1,
            text1)).ConfigureAwait(true);

        var r2 = await _ingestion.IngestSnapshotAsync(new ClipboardSnapshot(
            NativeCore.ItemKind.Text,
            new[] { new SnapshotRepresentation("text/plain;charset=utf-8", null, Encoding.UTF8.GetBytes(text2), null) },
            text2,
            text2)).ConfigureAwait(true);

        if (r2.Outcome?.ItemId is { Length: > 0 } pinId)
        {
            await _coreHost.SetItemPinnedAsync(pinId, true).ConfigureAwait(true);
        }

        var samplePng = CreateDeterministicSamplePng();
        var r3 = await _ingestion.IngestSnapshotAsync(new ClipboardSnapshot(
            NativeCore.ItemKind.Image,
            new[] { new SnapshotRepresentation("image/png", null, samplePng, null) },
            "Fixture Image (8x8 PNG)",
            "Fixture Image PNG")).ConfigureAwait(true);

        await _history.ReconcileAsync(_coreHost).ConfigureAwait(true);
        await _historyViewModel.SetQueryAsync(string.Empty).ConfigureAwait(true);
        await SettleLayoutAsync(window, 150).ConfigureAwait(true);

        return new JsonObject
        {
            ["ok"] = true,
            ["seededCount"] = _history.GetSnapshot().Count,
            ["textItemId"] = r1.Outcome?.ItemId ?? string.Empty,
            ["pinnedItemId"] = r2.Outcome?.ItemId ?? string.Empty,
            ["imageItemId"] = r3.Outcome?.ItemId ?? string.Empty,
        };
    }

    private static async Task SettleLayoutAsync(Window window, int delayMs)
    {
        if (window.Content is FrameworkElement fe)
        {
            fe.UpdateLayout();
        }

        await Task.Delay(delayMs).ConfigureAwait(true);

        if (window.Content is FrameworkElement fe2)
        {
            fe2.UpdateLayout();
        }
    }

    private static byte[] CreateDeterministicSamplePng()
    {
        // Valid 8x8 RGBA solid-accent PNG (minimal, deterministic, zero external deps).
        return Convert.FromBase64String(
            "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAYAAADED76LAAAALElEQVR4nGP4z8Dw/z8DLsDEwMDAhE8RWRoYGBgY/jMwMDAx4AOMo4RDAQALRwkx+rW5TQAAAABJRU5ErkJggg==");
    }

    private static JsonObject Error(string message) =>
        new()
        {
            ["ok"] = false,
            ["error"] = message,
        };
}
