using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;
using ClipBridgeShell_CS.Helpers;
using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.ViewModels;
using ClipBridgeShell_CS.Views;

using Microsoft.Extensions.DependencyInjection;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

using NativeCore = global::ClipBridge.Native.Core;
using NativeLog = global::ClipBridge.Native.LogStore;

namespace ClipBridgeShell_CS;

public partial class App : Application
{
    private readonly IServiceProvider _services;
    private readonly DispatcherQueue? _dispatcher;
    private int _isExplicitExit;
    private int _shutdownStarted;

    public App()
    {
        StartupTrace.Mark("app-ctor-enter");
        InitializeComponent();
        _services = ConfigureServices();
        _dispatcher = DispatcherQueue.GetForCurrentThread();
        _services.GetRequiredService<CoreLifecycleHost>().StateChanged += OnCoreStateChanged;
        StartupTrace.Mark("app-ctor-exit");
    }

    /// <summary>
    /// Main window reference kept for diagnostics helpers and the local
    /// <c>Helpers/DragPerfProbe.cs</c> probe.
    /// </summary>
    public static Window? MainWindow
    {
        get; private set;
    }

    /// <summary>
    /// The shell's title-bar text element. <see cref="Helpers.TitleBarHelper"/> uses it
    /// to re-apply the system theme to the caption buttons when Windows switches theme.
    /// </summary>
    public static UIElement? AppTitlebar
    {
        get; set;
    }

    /// <summary>
    /// The native Settings item created by the shell NavigationView, so the localizer
    /// can refresh its caption when the language changes.
    /// </summary>
    public static NavigationViewItem? SettingsNavItem
    {
        get; set;
    }

    public static T GetService<T>()
        where T : class
    {
        if (Current is not App app)
        {
            throw new InvalidOperationException("The Shell application is not running.");
        }

        return app._services.GetRequiredService<T>();
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        StartupTrace.Mark("onlaunched-enter");
        _ = LaunchAsync();
    }

    private async Task LaunchAsync()
    {
        try
        {
            var launchOptions = GetService<LaunchOptions>();
            if (!launchOptions.TestMode)
            {
                var singleInstance = GetService<SingleInstanceService>();
                if (!singleInstance.TryAcquirePrimary())
                {
                    var command = launchOptions.QuickPaste
                        ? ActivationCommand.ToggleQuickPaste
                        : ActivationCommand.ActivateMainWindow;
                    _ = singleInstance.TrySignalPrimary(command);
                    singleInstance.Dispose();
                    Exit();
                    return;
                }

                singleInstance.ActivationReceived += OnActivationReceived;
            }

            // Load preferences and build the localizer before the first window so the
            // very first frame already uses the persisted language and theme (no flash).
            await GetService<LocalSettingsService>().LoadAsync();
            if (launchOptions.TestMode && !string.IsNullOrWhiteSpace(launchOptions.LanguageOverride))
            {
                var settings = GetService<LocalSettingsService>();
                await settings.SaveAsync(settings.Current with { Language = launchOptions.LanguageOverride! });
            }

            if (launchOptions.TestMode && !string.IsNullOrWhiteSpace(launchOptions.ThemeOverride))
            {
                var settings = GetService<LocalSettingsService>();
                await settings.SaveAsync(settings.Current with { Theme = launchOptions.ThemeOverride! });
            }

            await GetService<LocalizationService>().InitializeAsync();

            var themeSelector = GetService<ThemeSelectorService>();
            await themeSelector.InitializeAsync();

            var tray = GetService<TrayService>();
            var window = new MainWindow();
            MainWindow = window;

            // MainWindow.xaml may either declare the shell directly or stay empty;
            // in the latter case create it from the container.
            if (window.Content is not ShellPage shellPage)
            {
                shellPage = GetService<ShellPage>();
                window.Content = shellPage;
            }

            shellPage.AttachCustomTitleBar();
            themeSelector.ApplyToMainWindow();
            window.AppWindow.Closing += OnAppWindowClosing;
            window.Closed += async (_, _) => await ShutdownHostAsync();
            if (launchOptions.TestMode)
            {
                var hwnd = WinRT.Interop.WindowNative.GetWindowHandle(window);
                TestWindowInterop.ShowBottomNoActivate(
                    hwnd,
                    launchOptions.WidthLogical ?? 1280,
                    launchOptions.HeightLogical ?? 760);
                if (_dispatcher is not null)
                {
                    GetService<TestControlService>().Start(_dispatcher, RequestExplicitExit);
                }
            }
            else if (!launchOptions.Background)
            {
                WindowPlacementHelper.RestorePlacement(window, GetService<LocalSettingsService>().Current);
                window.Activate();
            }
            else
            {
                WindowPlacementHelper.RestorePlacement(window, GetService<LocalSettingsService>().Current);
            }

            if (!launchOptions.TestMode)
            {
                tray.Attach(WinRT.Interop.WindowNative.GetWindowHandle(window));
                GetService<LocalMcpPipeHost>().SyncState();
                tray.OpenMainWindowRequested += (_, _) => ShowAndActivateMainWindow();
                tray.QuickPasteRequested += (_, _) => GetService<QuickPasteCoordinator>().Toggle();
                tray.ToggleCaptureRequested += (_, _) => _ = ToggleCaptureAsync();
                tray.OpenSettingsRequested += (_, _) => OpenSettingsFromTray();
                tray.ExitRequested += (_, _) => RequestExplicitExit();
                GetService<PolicyStore>().Changed += (_, _) => RefreshTray();
                RefreshTray();
            }

            _ = InitializeShellAsync();
            _ = StartClipboardRuntimeAsync();
            GetService<TelemetrySamplerService>().Start(intervalMs: 2000);
            if (launchOptions.Background) GetService<TelemetrySamplerService>().SetBackgroundMode(true);
        }
        catch (Exception)
        {
            // A startup failure must not leave a window-less, tray-less process alive.
            if (MainWindow is null)
            {
                Exit();
            }
        }
    }

    private void OnActivationReceived(object? sender, ActivationCommand command)
    {
        if (Volatile.Read(ref _shutdownStarted) != 0) return;
        _ = _dispatcher?.TryEnqueue(() =>
        {
            if (command == ActivationCommand.ToggleQuickPaste) GetService<QuickPasteCoordinator>().Toggle();
            else ShowAndActivateMainWindow();
        });
    }

    private void OnAppWindowClosing(AppWindow sender, AppWindowClosingEventArgs args)
    {
        if (MainWindow is { } win && !GetService<LaunchOptions>().TestMode)
        {
            _ = WindowPlacementHelper.SavePlacementAsync(win, GetService<LocalSettingsService>());
        }

        var preferences = GetService<LocalSettingsService>().Current;
        var action = CloseBehaviorPolicy.Decide(
            preferences.CloseBehavior,
            preferences.ShowFirstCloseHint,
            Volatile.Read(ref _isExplicitExit) != 0);
        if (action == CloseWindowAction.ExitApplication) return;
        if (!GetService<TrayService>().IsAttached) return;
        args.Cancel = true;
        sender.Hide();
        GetService<TelemetrySamplerService>().SetBackgroundMode(true);
        GC.Collect(0, GCCollectionMode.Optimized, blocking: false);
        if (action == CloseWindowAction.HideToTrayWithFirstHint) _ = ShowFirstCloseHintAsync();
    }

    private static async Task ShowFirstCloseHintAsync()
    {
        try
        {
            var settings = GetService<LocalSettingsService>();
            await settings.SaveAsync(settings.Current with { ShowFirstCloseHint = false }).ConfigureAwait(true);
        }
        catch (Exception) { }

        GetService<TrayService>().ShowBalloonHint(
            "ClipBridge 已最小化到托盘",
            "ClipBridge 仍在后台同步剪贴板。点击托盘图标可重新打开，或在设置中改为关闭时直接退出。");
    }

    private void RequestExplicitExit()
    {
        if (Interlocked.Exchange(ref _isExplicitExit, 1) != 0) return;
        GetService<TrayService>().DisableActions();
        MainWindow?.Close();
    }

    private static void ShowAndActivateMainWindow()
    {
        if (MainWindow is not { } window) return;
        window.AppWindow.Show();
        if (window.AppWindow.Presenter is OverlappedPresenter presenter
            && presenter.State == OverlappedPresenterState.Minimized) presenter.Restore();
        GetService<TelemetrySamplerService>().SetBackgroundMode(false);
        window.Activate();
    }

    private static void OpenSettingsFromTray()
    {
        ShowAndActivateMainWindow();
        if (MainWindow is not { } window) return;
        _ = window.DispatcherQueue.TryEnqueue(
            () => GetService<NavigationService>().NavigateTo(ShellPageKeys.Settings));
    }

    private static async Task ToggleCaptureAsync()
    {
        try
        {
            var host = GetService<CoreLifecycleHost>();
            if (host.State != CoreState.Ready) return;
            var store = GetService<PolicyStore>();
            var policy = store.Current;
            if (policy is null) { store.RefreshFromHost(host); policy = store.Current; }
            if (policy is null) return;
            var capture = policy.Capture with { Enabled = !policy.Capture.Enabled };
            var patch = new NativeCore.PolicyPatch(capture, null, null, null, null, null, null, null, null, null, null);
            store.Apply(await host.UpdatePolicyAsync(patch));
        }
        catch (Exception) { }
    }

    private void RefreshTray()
    {
        var tray = GetService<TrayService>();
        if (!tray.IsAttached) return;
        void Update()
        {
            var state = GetService<CoreLifecycleHost>().State;
            tray.UpdateTooltipAndState($"Core {state}", GetService<PolicyStore>().CaptureEnabled);
        }
        if (_dispatcher is null || _dispatcher.HasThreadAccess) Update();
        else _ = _dispatcher.TryEnqueue(Update);
    }

    private async Task InitializeShellAsync()
    {
        try
        {
            var logStore = GetService<LogStoreBridge>();
            logStore.Push(new NativeLog.StoreLogRecord(
                DateTimeOffset.UtcNow.ToUnixTimeMilliseconds(),
                NativeLog.StoreLogLevel.Info,
                NativeLog.StoreLogSource.Bootstrap,
                "shell.startup",
                null,
                null,
                "shell window created; starting log store",
                null));
            await Task.Run(logStore.TryStart);

            var orchestrator = GetService<ProfileUnlockOrchestrator>();
            await orchestrator.TryAutoStartAsync(Environment.MachineName, BuildDevAutoSetupOptions());
        }
        catch (NativeCore.CoreException) { }
        catch (Exception) { }
    }

    private static ProfileUnlockOrchestrator.DevAutoSetupOptions BuildDevAutoSetupOptions()
    {
        var launchOptions = GetService<LaunchOptions>();
        if (launchOptions.TestMode)
        {
            if (launchOptions.AuthGate)
            {
                return new ProfileUnlockOrchestrator.DevAutoSetupOptions(false);
            }

            return new ProfileUnlockOrchestrator.DevAutoSetupOptions(
                Enabled: true,
                AccountUid: $"test-{launchOptions.TestId ?? "local"}",
                Password: "ClipBridge-Test-Passphrase-2026!");
        }

        var env = Environment.GetEnvironmentVariable("CLIPBRIDGE_DEV_AUTO_SETUP");
#if DEBUG
        var disabledByEnv = string.Equals(env, "0", StringComparison.Ordinal)
            || string.Equals(env, "false", StringComparison.OrdinalIgnoreCase);
        var enabled = !disabledByEnv;
#else
        var enabled = HasFlag("--dev")
            || string.Equals(env, "1", StringComparison.Ordinal)
            || string.Equals(env, "true", StringComparison.OrdinalIgnoreCase);
#endif
        if (!enabled)
        {
            return new ProfileUnlockOrchestrator.DevAutoSetupOptions(false);
        }

        return new ProfileUnlockOrchestrator.DevAutoSetupOptions(
            Enabled: true,
            AccountUid: Environment.GetEnvironmentVariable("CLIPBRIDGE_DEV_ACCOUNT_UID"),
            Password: Environment.GetEnvironmentVariable("CLIPBRIDGE_DEV_PASSWORD"));
    }

    private void OnCoreStateChanged(CoreState state)
    {
        RefreshTray();
        if (state != CoreState.Ready) return;
        _ = _dispatcher?.TryEnqueue(() => _ = StartClipboardRuntimeAsync());
    }

    private async Task StartClipboardRuntimeAsync()
    {
        var window = MainWindow;
        if (window is null) return;
        try
        {
            var hwnd = WinRT.Interop.WindowNative.GetWindowHandle(window);
            var isolated = GetService<LaunchOptions>().TestMode;
            await GetService<ShellClipboardRuntime>().StartAsync(hwnd, isolated);
        }
        catch (Exception) { }
    }

    private async Task ShutdownHostAsync()
    {
        if (Interlocked.Exchange(ref _shutdownStarted, 1) != 0) return;
        GetService<TestControlService>().Dispose();
        GetService<LocalMcpPipeHost>().Dispose();
        GetService<TelemetrySamplerService>().Dispose();
        GetService<TrayService>().DisableActions();

        // Stop order: QuickPaste -> ClipboardAdapter -> SystemPowerSignalBridge ->
        // LogWebViewHost.RecycleNow() -> CoreEventPump (in the runtime), then
        // CoreLifecycleHost, then the independent log store.
        try { await GetService<ShellClipboardRuntime>().ShutdownAsync(); }
        catch (Exception) { }

        try { await GetService<CoreLifecycleHost>().ShutdownAsync(); }
        catch (Exception) { }

        try { GetService<LogStoreBridge>().FlushAndShutdown(); }
        catch (Exception) { }

        GetService<TrayService>().Dispose();
        var singleInstance = GetService<SingleInstanceService>();
        singleInstance.ActivationReceived -= OnActivationReceived;
        singleInstance.Dispose();
    }

    private static bool HasFlag(string flag) =>
        Environment.GetCommandLineArgs().Any(argument =>
            string.Equals(argument, flag, StringComparison.OrdinalIgnoreCase));

    private static IServiceProvider ConfigureServices()
    {
        var launchOptions = LaunchOptions.Parse(Environment.GetCommandLineArgs());
        var paths = AppPaths.Resolve(launchOptions);
        var services = new ServiceCollection();

        services.AddSingleton(launchOptions);
        services.AddSingleton(paths);
        services.AddSingleton<ISecretBackend>(_ => paths.IsPortable
            ? new DpapiFileSecretBackend(paths.SecretDir)
            : new WindowsCredentialManagerBackend());
        services.AddSingleton<NativeCore.KeyStoreProvider>(provider =>
            new WindowsKeyStore(provider.GetRequiredService<ISecretBackend>()));
        services.AddSingleton<ILocalUnlockStore>(provider =>
            new LocalUnlockStore(provider.GetRequiredService<ISecretBackend>()));
        services.AddSingleton<ProfileUnlockOrchestrator>();
        services.AddSingleton(new LocalSettingsService(paths.AppDataDir));
        services.AddSingleton<LocalizationService>();
        services.AddSingleton(new LogStoreBridge(paths.LogDir));
        services.AddSingleton<BoundedOperationRunner>();
        services.AddSingleton<DiagnosticsLedgerService>();
        services.AddSingleton<TelemetrySamplerService>();

        // M5.2-M5.8 stores/event pipeline, clipboard, transfers, power signals, Monaco host.
        services.AddSingleton<HistoryStore>();
        services.AddSingleton<PolicyStore>();
        services.AddSingleton<ContentStore>();
        services.AddSingleton<PeerStore>();
        services.AddSingleton<TransferStore>();
        services.AddSingleton<CoreFetchAwaiter>();
        services.AddSingleton<CoreEventPump>();
        services.AddSingleton<ClipboardEchoGuard>();
        services.AddSingleton<ClipboardIngestionService>();
        services.AddSingleton<ClipboardAdapter>();
        services.AddSingleton<QuickPasteViewModel>();
        services.AddSingleton<QuickPasteCoordinator>();
        services.AddSingleton<SystemPowerSignalBridge>();
        services.AddSingleton<LogWebViewHost>();
        services.AddSingleton<ShellClipboardRuntime>();
        services.AddSingleton<TestControlService>();
        services.AddSingleton<LocalMcpPipeHost>();
        services.AddSingleton(_ => new SingleInstanceService());
        services.AddSingleton<TrayService>();
        services.AddSingleton(_ => new StartupService());

        services.AddSingleton(provider =>
        {
            var logStore = provider.GetRequiredService<LogStoreBridge>();
            var host = new CoreLifecycleHost(
                paths.DataRoot,
                paths.LogDir,
                provider.GetRequiredService<NativeCore.KeyStoreProvider>(),
                onLogBatch: records =>
                {
                    _ = logStore.PushBatch(records);
                },
                logStoreAvailable: () => logStore.IsAvailable);
            host.CoreEventReceived += provider.GetRequiredService<CoreEventPump>().Enqueue;
            return host;
        });

        services.AddSingleton<ThemeSelectorService>();
        services.AddSingleton<PageService>();
        services.AddSingleton<NavigationService>();

        services.AddTransient<ShellViewModel>();
        services.AddTransient<AuthGateViewModel>();
        services.AddTransient<HomeViewModel>();
        services.AddTransient<HistoryViewModel>();
        services.AddTransient<TransfersViewModel>();
        services.AddTransient<DevicesViewModel>();
        services.AddTransient<LogsViewModel>();
        services.AddTransient<SettingsViewModel>();

        services.AddTransient<ShellPage>();
        services.AddTransient<HomePage>();
        services.AddTransient<HistoryPage>();
        services.AddTransient<TransfersPage>();
        services.AddTransient<DevicesPage>();
        services.AddTransient<LogsPage>();
        services.AddTransient<SettingsPage>();

        return services.BuildServiceProvider();
    }
}
