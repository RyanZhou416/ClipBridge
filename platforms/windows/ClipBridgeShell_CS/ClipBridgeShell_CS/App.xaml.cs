using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;
using ClipBridgeShell_CS.Helpers;
using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.ViewModels;
using ClipBridgeShell_CS.Views;

using Microsoft.Extensions.DependencyInjection;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;

using NativeCore = global::ClipBridge.Native.Core;
using NativeLog = global::ClipBridge.Native.LogStore;

namespace ClipBridgeShell_CS;

public partial class App : Application
{
    private readonly IServiceProvider _services;
    private readonly DispatcherQueue? _dispatcher;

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
        var window = new MainWindow();
        MainWindow = window;
        window.Closed += async (_, _) => await ShutdownHostAsync();
        if (!IsBackgroundLaunch())
        {
            window.Activate();
        }

        _ = InitializeShellAsync();
        _ = StartClipboardRuntimeAsync();
    }

    private async Task InitializeShellAsync()
    {
        try
        {
            var themeSelector = GetService<ThemeSelectorService>();
            await themeSelector.InitializeAsync();
            themeSelector.ApplyToMainWindow();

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
            await orchestrator.TryAutoStartAsync(Environment.MachineName);
        }
        catch (NativeCore.CoreException)
        {
            // CoreLifecycleHost records the typed error and exposes Degraded diagnostics.
        }
        catch (Exception)
        {
            // Startup faults must never crash the shell window.
        }
    }

    private void OnCoreStateChanged(CoreState state)
    {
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
            await GetService<ShellClipboardRuntime>().StartAsync(hwnd);
        }
        catch (Exception)
        {
            // Core readiness can race with an auth-gate transition or shutdown.
        }
    }

    private async Task ShutdownHostAsync()
    {
        // Stop order: QuickPaste -> ClipboardAdapter -> SystemPowerSignalBridge ->
        // LogWebViewHost.RecycleNow() -> CoreEventPump (in the runtime), then
        // CoreLifecycleHost, then the independent log store.
        try
        {
            await GetService<ShellClipboardRuntime>().ShutdownAsync();
        }
        catch (Exception)
        {
            // Exit path must not surface an exception after the window closed.
        }

        try
        {
            await GetService<CoreLifecycleHost>().ShutdownAsync();
        }
        catch (Exception)
        {
            // Exit path must not surface an exception after the window closed.
        }

        try
        {
            GetService<LogStoreBridge>().FlushAndShutdown();
        }
        catch (Exception)
        {
            // Log flushing on exit remains best effort.
        }
    }

    private static bool IsBackgroundLaunch() =>
        Environment.GetCommandLineArgs().Any(argument =>
            string.Equals(argument, "--background", StringComparison.OrdinalIgnoreCase));

    private static IServiceProvider ConfigureServices()
    {
        var paths = AppPaths.ResolveDefault();
        var services = new ServiceCollection();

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
        services.AddSingleton(new LogStoreBridge(paths.LogDir));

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
