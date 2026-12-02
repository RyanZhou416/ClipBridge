//platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS/App.xaml.cs

using System.Diagnostics;
using System.Globalization;
using System.IO;

using ClipBridgeShell_CS.Activation;
using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Contracts.Services;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Credentials;
using ClipBridgeShell_CS.Helpers;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Notifications;
using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.ViewModels;
using ClipBridgeShell_CS.Views;

using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Logging;
using Microsoft.UI;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.Windows.AppLifecycle;
using Microsoft.Windows.AppNotifications.Builder;

using Windows.Storage;

using WinRT.Interop;

using WinUI3Localizer;

namespace ClipBridgeShell_CS;

// To learn more about WinUI 3, see https://docs.microsoft.com/windows/apps/winui/winui3/.
public partial class App : Application
{
    // 只保留 DI 容器本身：应用从未使用 IHost 的生命周期（Start/StopAsync）、
    // IHostedService 或 IHostEnvironment，因此不需要通用主机的启动/停止语义。
    private readonly IServiceProvider _services;

    public IServiceProvider Services => _services;

    public static T GetService<T>()
        where T : class
    {
        if ((App.Current as App)!._services.GetService(typeof(T)) is not T service)
        {
            throw new ArgumentException($"{typeof(T)} needs to be registered in ConfigureServices within App.xaml.cs.");
        }

        return service;
    }

    //public static Window MainWindow { get; } = new MainWindow();
    public static Window? MainWindow
    {
        get; set;
    }

    public static UIElement? AppTitlebar
    {
        get; set;
    }
    public static NavigationViewItem? SettingsNavItem
    {
        get; set;
    }

    /// <summary>
    /// 测量模式：<c>CB_STARTUP_NO_FOREGROUND=1</c> 时窗口"可见但不抢焦点"，
    /// 并抑制启动期的登录提醒弹窗。用于连续测量启动耗时，避免把用户正在用的窗口反复抢掉。
    /// 未设置时行为与原先完全一致。
    /// </summary>
    internal static readonly bool SuppressForeground = MeasurementWindow.SuppressForeground;

    /// <summary>
    /// 后台本地化初始化任务。默认模式下 <see cref="OnLaunched"/> 只启动它、不等待；
    /// 启动期需要本地化的消费者（延迟 Shell 构建、托盘菜单、窗口标题、登录提醒）各自 await。
    /// 任务内部已捕获全部异常，因此它永远以成功状态完成：await 它既不会抛异常，
    /// 也不会把延迟 Shell 构建卡死（这一点是“能否安全延迟”的前提）。
    /// </summary>
    internal static Task? LocalizerReady
    {
        get;
        private set;
    }

    /// <summary>
    /// 启动期“主题设置读取”任务（由 ActivationService 在创建窗口之前启动）。
    /// 本地化初始化里的设置读取会先等它完成：LocalSettingsService 的首次初始化现在是
    /// 单飞任务，并发首读不会再互相覆盖；这里保留显式串行化，使“主题读取 → 语言读取/写回”
    /// 的启动顺序固定、可测量（两者都在首帧之外，等待不影响窗口可见耗时）。
    /// </summary>
    internal static Task? StartupThemeReadTask
    {
        get; set;
    }

    /// <summary>
    /// MSIX 首启旧数据导入结果（供窗口/托盘就绪后的一次性提示使用）。
    /// 只在 OnLaunched 里赋值一次，之后只读，无并发写入。
    /// </summary>
    private static MsixLegacyImportResult? _legacyImportResult;

    /// <summary>
    /// 等待本地化器就绪；若本地化器根本没启动（例如单实例重定向后提前 Exit），立即返回。
    /// 用方法而不是直接 await 字段，避免 null 任务带来的空引用。
    /// </summary>
    internal static Task WaitLocalizerReadyAsync() => LocalizerReady ?? Task.CompletedTask;

    [System.Runtime.InteropServices.DllImport("user32.dll")]
    [return: System.Runtime.InteropServices.MarshalAs(System.Runtime.InteropServices.UnmanagedType.Bool)]
    private static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);

    /// <summary>SW_SHOWNOACTIVATE：显示窗口但不激活它。</summary>
    internal const int SW_SHOWNOACTIVATE = 4;

    public App()
    {
        StartupTrace.Mark("app-ctor-enter");
        // 确保使用硬件加速（WinUI 3 默认启用，但某些情况下可能回退到软件渲染）
        // 检查并设置环境变量，强制使用硬件加速
        try
        {
            // 移除可能强制软件渲染的环境变量
            var disableHwAccel = Environment.GetEnvironmentVariable("WINUI_DISABLE_HW_ACCEL");
            if (disableHwAccel == "1")
            {
                Environment.SetEnvironmentVariable("WINUI_DISABLE_HW_ACCEL", "0");
            }
        }
        catch
        {
            // 忽略环境变量设置失败
        }

        InitializeComponent();
        StartupTrace.Mark("app-initcomponent-done");

        _services = BuildServices();

        // 注意：通知注册与启动日志自检已移到 OnLaunched 的窗口显示之后。
        // 实测（Release 冷启动 6 次）：AppNotification.Initialize ≈103ms，
        // 一次 ILogger 落盘 ≈30ms，合计约 133ms 且都不影响首帧。

        UnhandledException += App_UnhandledException;
        StartupTrace.Mark("app-ctor-exit");
    }

    /// <summary>
    /// 构建 DI 容器：<see cref="ServiceCollection"/> + BuildServiceProvider()。
    /// 通用主机（Host.CreateDefaultBuilder）除 DI 之外还会加载配置源、环境变量、命令行、
    /// 主机生命周期与环境探测，本应用一样都没用到，却要在冷启动里付出约 118ms（LEVER 3）。
    /// 注册项与顺序保持与改动前逐条一致，只把“配置”换成等值的代码内构造。
    /// </summary>
    private static IServiceProvider BuildServices()
    {
        StartupTrace.Mark("ab-mode-host-lite");
        var services = new ServiceCollection();

        // 与 Host.CreateDefaultBuilder() 内部配置的日志提供者逐项一致：
        // Console / Debug / EventSource，Windows 上再加 EventLog。不增不减，避免丢掉诊断输出。
        // （原代码里的 ConfigureLogging(logging => { }) 是空委托，提供者全部来自默认主机，
        //   所以这里必须显式还原，否则 CoreLoggerProvider 之外的日志会静默消失。）
        services.AddLogging(logging =>
        {
            logging.AddConsole();
            logging.AddDebug();
            logging.AddEventSourceLogger();
            if (OperatingSystem.IsWindows())
            {
                logging.AddEventLog();
            }
        });

        RegisterServices(services);

        var provider = services.BuildServiceProvider();
        StartupTrace.Mark("host-built-lite");
        StartupTrace.Mark("app-host-built");
        return provider;
    }

    /// <summary>
    /// 所有服务注册（与改动前逐条、同序）。
    /// appsettings.json 只提供 LocalSettingsOptions，且其值与下面代码内构造的完全相同。
    /// </summary>
    private static void RegisterServices(IServiceCollection services)
    {
        // Default Activation Handler
        services.AddTransient<ActivationHandler<LaunchActivatedEventArgs>, DefaultActivationHandler>();

        // Other Activation Handlers
        services.AddTransient<IActivationHandler, AppNotificationActivationHandler>();

        // Services
        services.AddSingleton<IAppNotificationService, AppNotificationService>();
        // F4（体验债）：系统通知的真实用例 —— 网络自愈（NET_UNRECOVERABLE / 恢复）。
        // InAppToastService 是它的降级出口（非打包模式下 Register() 失败是常态）。
        services.AddSingleton<InAppToastService>();
        services.AddSingleton<NetworkNotificationService>(sp => new NetworkNotificationService(
            sp.GetRequiredService<EventPumpService>(),
            sp.GetRequiredService<IAppNotificationService>(),
            sp.GetRequiredService<InAppToastService>()));
        // 数据根目录解析结果（便携/默认）与凭据存储。只有 ResolveDataRootInfo().Mode == Portable
        // 时凭据才走 DPAPI 文件（<dataRoot>\credentials.bin）；默认模式仍用 PasswordVault。
        // 注意：这里不能在 DI 解析时读取 IDataRootProvider.Current —— 便携数据根解析会探测
        // marker/可写性（真实磁盘 IO），且发生在 WinUI UI 线程。LazyCredentialStore 把解析与
        // 存储选择推迟到第一次凭据操作，并在后台线程执行；选择规则仍只在 CredentialStoreSelector。
        services.AddSingleton<IDataRootProvider, DefaultDataRootProvider>();
        services.AddSingleton<ICredentialStore, LazyCredentialStore>();
        services.AddSingleton<ILocalSettingsService, LocalSettingsService>();
        // 日志页可用性开关：缓存设置值供同步导航拦截/导航项显隐使用。
        services.AddSingleton<LogsPageGate>();
        services.AddSingleton<IThemeSelectorService, ThemeSelectorService>();
        services.AddSingleton<IAccountService, AccountService>();
        services.AddTransient<INavigationViewService, NavigationViewService>();

        services.AddSingleton<IActivationService, ActivationService>();
        services.AddSingleton<IPageService, PageService>();
        services.AddSingleton<INavigationService, NavigationService>();

        // Core Services
        services.AddSingleton<ISampleDataService, SampleDataService>();
        services.AddSingleton<IFileService, FileService>();

        services.AddSingleton<Stores.HistoryStore>();
        services.AddSingleton<Stores.PeerStore>();
        services.AddSingleton<Stores.TransferStore>();
        services.AddSingleton<ContentFetchAwaiter>();
        // ingest 去重账本：命令（ClipboardWatcher）只登记 pending，事件泵在
        // ITEM_META_ADDED / INGEST_REJECTED 到达时推进去重，两者必须共享同一实例。
        services.AddSingleton<IngestLedger>();
        services.AddSingleton<EventPumpService>(sp => new EventPumpService(
            sp.GetRequiredService<Stores.HistoryStore>(),
            sp.GetRequiredService<Stores.PeerStore>(),
            sp.GetRequiredService<Stores.TransferStore>(),
            sp.GetRequiredService<ContentFetchAwaiter>(),
            sp.GetRequiredService<IngestLedger>()));

        // Logging - 先注册日志系统，避免循环依赖
        // 暂存日志与 core 共用同一个数据根（默认实现仍由 CoreConfigBuilder 解析）。
        services.AddSingleton<Services.Logging.StashLogManager>(
            sp => new Services.Logging.StashLogManager(sp.GetRequiredService<IDataRootProvider>()));

        // 先创建 CoreHostService（不使用 ILoggerFactory，避免循环依赖）
        services.AddSingleton<CoreHostService>(sp =>
        {
            var eventPump = sp.GetRequiredService<EventPumpService>();
            var localSettings = sp.GetRequiredService<ILocalSettingsService>();
            var accountService = sp.GetRequiredService<IAccountService>();
            var dataRootProvider = sp.GetRequiredService<IDataRootProvider>();
            // 暂时不传入 loggerFactory，避免循环依赖
            return new CoreHostService(eventPump, localSettings, null, accountService, dataRootProvider);
        });
        services.AddSingleton<ICoreHostService>(sp => sp.GetRequiredService<CoreHostService>());

        // 现在注册日志提供者（需要 ICoreHostService）
        services.AddSingleton<Services.Logging.CoreLogDispatcher>(sp =>
        {
            var coreHost = sp.GetRequiredService<ICoreHostService>();
            // 日志不走事件（4.5.6 约束 1）：调度器不再向事件泵注入任何伪造事件。
            return new Services.Logging.CoreLogDispatcher(coreHost);
        });
        services.AddSingleton<Services.Logging.CoreLoggerProvider>(sp =>
        {
            var coreHost = sp.GetRequiredService<ICoreHostService>();
            var dispatcher = sp.GetRequiredService<Services.Logging.CoreLogDispatcher>();
            var stashManager = sp.GetRequiredService<Services.Logging.StashLogManager>();
            return new Services.Logging.CoreLoggerProvider(coreHost, dispatcher, stashManager);
        });
        // 注册日志提供者
        services.AddSingleton<Microsoft.Extensions.Logging.ILoggerProvider>(sp =>
        {
            var provider = sp.GetRequiredService<Services.Logging.CoreLoggerProvider>();
            return provider;
        });

        services.AddSingleton<IClipboardService, ClipboardService>();
        services.AddSingleton<ClipboardApplyService>();

        // System integration services
        services.AddSingleton<IStartupService, StartupService>();
        services.AddSingleton<TrayService>();

        // Views and ViewModels
        services.AddTransient<SettingsViewModel>();
        services.AddTransient<SettingsPage>();
        services.AddTransient<LogsViewModel>(sp =>
        {
            var coreHost = sp.GetRequiredService<ICoreHostService>();
            var stashManager = sp.GetService<Services.Logging.StashLogManager>();
            var eventPump = sp.GetRequiredService<EventPumpService>();
            var localSettings = sp.GetRequiredService<ILocalSettingsService>();
            var loggerFactory = sp.GetService<Microsoft.Extensions.Logging.ILoggerFactory>();
            return new LogsViewModel(coreHost, stashManager, eventPump, localSettings, loggerFactory);
        });
        services.AddTransient<LogsPage>();
        services.AddTransient<DevicesViewModel>(sp =>
        {
            var coreHost = sp.GetRequiredService<ICoreHostService>();
            var localSettings = sp.GetRequiredService<ILocalSettingsService>();
            var eventPump = sp.GetRequiredService<EventPumpService>();
            return new DevicesViewModel(coreHost, localSettings, eventPump);
        });
        services.AddTransient<DevicesPage>();
        services.AddSingleton<MainViewModel>(sp =>
        {
            var historyStore = sp.GetRequiredService<Stores.HistoryStore>();
            var pump = sp.GetRequiredService<EventPumpService>();
            var coreHost = sp.GetRequiredService<ICoreHostService>();
            var peerStore = sp.GetRequiredService<Stores.PeerStore>();
            var transferStore = sp.GetRequiredService<Stores.TransferStore>();
            var navigationService = sp.GetRequiredService<INavigationService>();
            var localSettings = sp.GetRequiredService<ILocalSettingsService>();
            var clipboardApply = sp.GetRequiredService<ClipboardApplyService>();
            var clipboardService = sp.GetRequiredService<IClipboardService>();
            var inAppToast = sp.GetRequiredService<InAppToastService>();
            return new MainViewModel(historyStore, pump, coreHost, peerStore, transferStore, navigationService, localSettings, clipboardApply, clipboardService, inAppToast);
        });
        services.AddTransient<MainPage>();
        services.AddTransient<ShellPage>();
        services.AddTransient<ShellViewModel>();

        // Configuration
        // 数值与 appsettings.json 完全一致（同时它们也是 LocalSettingsService 的内置默认值），
        // 因此不再为了这两个字段去读 JSON + 建配置树。
        services.Configure<LocalSettingsOptions>(options =>
        {
            options.ApplicationDataFolder = "ClipBridgeShell_CS/ApplicationData";
            options.LocalSettingsFile = "LocalSettings.json";
        });
        services.AddSingleton<ClipboardWatcher>(sp =>
        {
            var clipboardService = sp.GetRequiredService<IClipboardService>();
            var coreHostService = sp.GetRequiredService<ICoreHostService>();
            var localSettings = sp.GetRequiredService<ILocalSettingsService>();
            var loggerFactory = sp.GetService<Microsoft.Extensions.Logging.ILoggerFactory>();
            var ingestLedger = sp.GetRequiredService<IngestLedger>();
            return new ClipboardWatcher(clipboardService, coreHostService, localSettings, loggerFactory, ingestLedger);
        });

        // History Service（注入 MainViewModel 以同步锁定与复制选中）
        services.AddTransient<HistoryViewModel>(sp =>
        {
            var coreService = sp.GetRequiredService<ICoreHostService>();
            var clipboardApply = sp.GetRequiredService<ClipboardApplyService>();
            var historyStore = sp.GetRequiredService<Stores.HistoryStore>();
            var clipboardService = sp.GetRequiredService<IClipboardService>();
            var mainViewModel = sp.GetRequiredService<MainViewModel>();
            return new HistoryViewModel(coreService, clipboardApply, historyStore, clipboardService, mainViewModel);
        });
        services.AddTransient<HistoryPage>();
    }

    private void App_UnhandledException(object sender, Microsoft.UI.Xaml.UnhandledExceptionEventArgs e)
    {
        // 记录未处理的异常
        System.Diagnostics.Debug.WriteLine($"[App] UnhandledException: {e.Exception}");
        System.Diagnostics.Debug.WriteLine($"[App] Exception Message: {e.Exception.Message}");
        System.Diagnostics.Debug.WriteLine($"[App] Exception StackTrace: {e.Exception.StackTrace}");
        if (e.Exception.InnerException != null)
        {
            System.Diagnostics.Debug.WriteLine($"[App] InnerException: {e.Exception.InnerException}");
        }
        // TODO: Log and handle exceptions as appropriate.
        // https://docs.microsoft.com/windows/windows-app-sdk/api/winrt/microsoft.ui.xaml.application.unhandledexception.
    }

    protected async override void OnLaunched(LaunchActivatedEventArgs args)
    {
        base.OnLaunched(args);
        StartupTrace.Mark("onlaunched-enter");

        // 启动即读一次日志页开关（异步、不阻塞窗口）；变更通过 LogsPageGate.Changed 广播。
        _ = App.GetService<LogsPageGate>().InitializeAsync();

        //App.GetService<IAppNotificationService>().Show(string.Format("AppNotificationSamplePayload".GetLocalized(), AppContext.BaseDirectory));

        // ⓪ 单实例保护：非主实例把激活重定向给主实例后退出，避免两个进程共用同一份 Core 数据
        if (!await EnsureSingleInstanceAsync())
        {
            Exit();
            return;
        }
        StartupTrace.Mark("single-instance-done");

        // ⓪.5 MSIX 首启数据导入：把真实 %LOCALAPPDATA%\ClipBridge 的旧 MSI/EXE 数据
        // 快照进 LocalState。必须放在 core 初始化（ActivationService → CoreHostService）
        // 之前：core 一旦先在空 LocalState 上建库，目标 core.db 就会让导入永远跳过。
        // 未打包进程直接返回 NotPackaged，不做任何 IO。导入失败不影响启动。
        _legacyImportResult = await RunLegacyImportAsync();
        StartupTrace.Mark($"legacy-import-finished status={_legacyImportResult.Status}");

        // ① 初始化 Localizer（打包应用版）
        // 默认为“后台构建、不等待”（LEVER 1）：本地化器构建（实测约 56ms）不再挡住窗口创建与激活。
        // 安全前提：
        //   - 首帧只画一个空占位层（不解析任何本地化资源）；
        //   - ShellPage 已排到首帧之后的低优先级回调里，构建前会显式 await App.LocalizerReady；
        //   - 窗口标题先用字面量兜底，就绪后再换成正式文本。
        StartupTrace.Mark("ab-mode-localizer-deferred");

        LocalizerReady = RunLocalizerSafelyAsync();

        // ② 再走 Template Studio 原有流程（里面会调用 ActivationService）
        await App.GetService<IActivationService>().ActivateAsync(args);
        StartupTrace.Mark("activate-async-done");

        // 运行时帧时序诊断（默认完全关闭）：CB_FRAME_TRACE=1 时，窗口此刻已经可见
        // （CB_STARTUP_NO_FOREGROUND=1 走的是 SW_SHOWNOACTIVATE，可见但不抢焦点），
        // 从这里开始采集帧间隔与 UI 线程停顿；场景跑完后由 FrameTrace 自行落盘并退出进程。
        // 未设置环境变量时这里只是一次静态布尔判断，不订阅事件、不起线程、不建文件。
        if (FrameTrace.Enabled && MainWindow is { } traceWindow)
        {
            FrameTrace.StartAfterWindowVisible(
                traceWindow.DispatcherQueue,
                WindowNative.GetWindowHandle(traceWindow));
        }

        // 本地化器就绪后，在 UI 线程把窗口标题从字面量兜底值换成正式本地化文本。
        // 最终标题与改动前完全一致；只是可能在首帧之后的一两个帧内先显示兜底值。
        _ = ApplyLocalizedTitleWhenReadyAsync();

        // 与首帧无关的初始化必须真正排到首帧之后：
        // 直接 inline 调用仍然占住 UI 线程，只是把阻塞从 Activate() 之前挪到之后，
        // 首帧要等 UI 线程回到消息泵才画得出来（实测：inline 反而更慢）。
        App.MainWindow?.DispatcherQueue.TryEnqueue(
            Microsoft.UI.Dispatching.DispatcherQueuePriority.Low,
            () =>
            {
                StartupTrace.Mark("deferred-init-scheduled");

                // 这两件事都不依赖 UI 线程（通知注册只是 AppNotificationManager.Register()，
                // 日志自检是文件 IO），却实测占住 UI 线程约 99ms，把图表首绘与背景图一起往后推。
                // 交替 A/B（6 对，隐藏桌面）：移到线程池后"图表/背景图就绪"配对中位数 -70.1ms
                // （4/6 同向），"可用时间"变化在噪声内。因此固定放线程池。
                _ = Task.Run(() =>
                {
                    StartupTrace.Mark("deferred-init-start");
                    InitializeNotifications();
                    RunStartupLogSmokeTest();
                    StartupTrace.Mark("deferred-init-done");
                });
            });


#if DEBUG
        // 纯文件元数据扫描 + Debug.WriteLine，不涉及任何 UI 对象；排到线程池，
        // 避免 Debug 启动时这次同步文件扫描占用 UI 线程。方法内部已吞掉全部异常。
        _ = Task.Run(PrintCoreDllInfo);
        // 检测渲染模式（仅在 Debug 模式下）
        CheckHardwareAcceleration();
#endif

        // 核心初始化已统一放在 ActivationService（窗口可见后异步执行），这里只处理未登录提示
        var accountService = App.GetService<IAccountService>();
        var hasAccount = await accountService.HasAccountAsync();
        if (!hasAccount && !SuppressForeground)
        {
            // 如果没有账号，弹出登录提醒弹窗（延迟一会确保 UI 已加载）
            _ = Task.Run(async () =>
            {
                await Task.Delay(1000);
                App.MainWindow?.DispatcherQueue.TryEnqueue(async () =>
                {
                    if (App.MainWindow == null) return;

                    // 登录提醒文案来自本地化器：等它就绪再取（延迟 1s 后通常早已完成，等待代价为 0）。
                    // 不等待的话，延迟本地化模式下这里可能拿到空字符串 / 未就绪的 Localizer。
                    await WaitLocalizerReadyAsync();

                    var loc = WinUI3Localizer.Localizer.Get();
                    var currentLang = loc.GetCurrentLanguage();
                    var isChinese = currentLang.StartsWith("zh", StringComparison.OrdinalIgnoreCase);

                    // 尝试获取本地化字符串
                    var title = loc.GetLocalizedString("Resources/Startup_LoginRequired_Title");
                    if (string.IsNullOrEmpty(title) || title == "Resources/Startup_LoginRequired_Title")
                    {
                        title = isChinese ? "需要登录" : "Login Required";
                    }

                    var content = loc.GetLocalizedString("Resources/Startup_LoginRequired_Content");
                    if (string.IsNullOrEmpty(content) || content == "Resources/Startup_LoginRequired_Content")
                    {
                        content = isChinese
                            ? "需要登录账号才能初始化核心功能。账号和密码可以随意填写，但必须在所有设备上保持一致才能同步剪贴板。"
                            : "A login account is required to initialize core functions. You can use any username and password, but they must be consistent across all devices to sync your clipboard.";
                    }

                    var primaryButton = loc.GetLocalizedString("Resources/Startup_LoginRequired_PrimaryButton");
                    if (string.IsNullOrEmpty(primaryButton) || primaryButton == "Resources/Startup_LoginRequired_PrimaryButton")
                    {
                        primaryButton = isChinese ? "前往登录" : "Go to Login";
                    }

                    var dialog = new ContentDialog
                    {
                        Title = title,
                        Content = content,
                        PrimaryButtonText = primaryButton,
                        CloseButtonText = "OK",
                        XamlRoot = App.MainWindow.Content.XamlRoot
                    };

                    var result = await dialog.ShowAsync();
                    if (result == ContentDialogResult.Primary)
                    {
                        // 直接弹出登录对话框
                        var loginDialog = new ClipBridgeShell_CS.Views.LoginDialog(App.GetService<IAccountService>());
                        loginDialog.XamlRoot = App.MainWindow.Content.XamlRoot;
                        await loginDialog.ShowAsync();
                    }
                });
            });
        }

        // 启动剪贴板监听（即使没有账号也启动，等待登录后使用）
        App.GetService<ClipboardWatcher>().Initialize();

        // 初始化托盘图标
        // 托盘菜单文本来自 Localizer.Get()，必须等本地化器就绪；此时窗口已经可见，等待不影响首帧。
        await InitializeTrayAsync();

        // 便携模式回退提示：必须在窗口/托盘就绪之后提示（解析器结果已缓存，这里不重复探测）。
        NotifyPortableDataRootFallback();

        // MSIX 首启导入提示：同样在窗口/托盘就绪之后，一次性告知导入结果与“不再导入”入口。
        NotifyLegacyImportResult();
    }

    /// <summary>
    /// 执行 MSIX 首启旧数据导入。服务本身不抛异常；这里仍兜一层，保证导入永远不会阻断启动。
    /// </summary>
    private static async Task<MsixLegacyImportResult> RunLegacyImportAsync()
    {
        try
        {
            return await Task.Run(() => MsixLegacyImportService.Run());
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"[App] Legacy data import failed: {ex}");
            return new MsixLegacyImportResult
            {
                Status = MsixLegacyImportStatus.Failed,
                SkipReason = MsixLegacyImportSkipReason.None,
                Error = $"{ex.GetType().Name}: {ex.Message}",
            };
        }
    }

    /// <summary>
    /// 一次性提示“已从旧版本导入”，并提供“不再导入”开关（写入 MSIX LocalSettings）。
    /// 对话框与登录提醒/便携回退提示可能撞车；失败时退化为托盘气泡，绝不影响启动。
    /// 只有真正 Imported 才提示：Skipped/Failed/NotPackaged 不打扰用户。
    /// </summary>
    private static void NotifyLegacyImportResult()
    {
        var result = _legacyImportResult;
        if (result is not { Status: MsixLegacyImportStatus.Imported })
        {
            return;
        }

        var window = MainWindow;
        if (window == null)
        {
            return;
        }

        window.DispatcherQueue.TryEnqueue(async () =>
        {
            // 让启动期的其它提示（如未登录提醒）先走，避免同时打开两个 ContentDialog。
            await Task.Delay(2000);
            try
            {
                await WaitLocalizerReadyAsync();
                var isChinese = IsChineseUi();

                var title = isChinese ? "已从旧版本导入" : "Imported from an older version";
                var content = isChinese
                    ? $"已从旧版本导入剪贴板历史与设置。\n\n来源：{result.SourceRoot}\n目标：{result.TargetRoot}\n\n历史图片/文件缓存未导入（默认跳过缓存），旧记录中的图片或文件可能无法打开。\n\n如果不想以后再自动导入旧数据，请点击“不再导入”。卸载重装后 LocalState 会被清空，本提示会再次出现。"
                    : $"Clipboard history and settings were imported from an older version.\n\nSource: {result.SourceRoot}\nTarget: {result.TargetRoot}\n\nHistorical image/file cache was not imported (cache is skipped by default), so images or files in old entries may not open.\n\nTo stop future automatic imports, choose \"Don't import again\". This prompt reappears after uninstall/reinstall because LocalState is cleared.";

                var panel = new StackPanel { Spacing = 12 };
                panel.Children.Add(new TextBlock { Text = content, TextWrapping = TextWrapping.Wrap });

                var dialog = new ContentDialog
                {
                    Title = title,
                    Content = panel,
                    PrimaryButtonText = isChinese ? "不再导入" : "Don't import again",
                    CloseButtonText = "OK",
                    DefaultButton = ContentDialogButton.Close,
                    XamlRoot = window.Content.XamlRoot,
                };

                var dialogResult = await dialog.ShowAsync();
                if (dialogResult == ContentDialogResult.Primary)
                {
                    // LocalSettingsService 的 MSIX 分支会把 true 序列化成 JSON 字符串，
                    // 导入服务读取同一个键后即跳过后续导入。
                    await App.GetService<ILocalSettingsService>()
                        .SaveSettingAsync(MsixLegacyImportService.LegacyImportOptOutKey, true);
                    ShowLegacyImportBalloon(
                        title,
                        isChinese ? "已关闭旧数据自动导入。" : "Automatic legacy data import is disabled.");
                }
            }
            catch (Exception ex)
            {
                // 对话框失败（例如另一个 ContentDialog 还开着）时退化为托盘气泡。
                System.Diagnostics.Debug.WriteLine($"[App] Legacy import dialog failed: {ex.Message}");
                var isChinese = IsChineseUi();
                ShowLegacyImportBalloon(
                    isChinese ? "已从旧版本导入" : "Imported from an older version",
                    isChinese
                        ? "剪贴板历史与设置已导入；历史图片/文件缓存未导入。"
                        : "Clipboard history and settings were imported; historical image/file cache was not.");
            }
        });
    }

    private static void ShowLegacyImportBalloon(string title, string text)
    {
        try
        {
            App.GetService<TrayService>().ShowBalloonTip(title, text);
        }
        catch
        {
            // 托盘不可用时提示失败不能影响启动。
        }
    }

    private static bool IsChineseUi()
    {
        try
        {
            return Localizer.Get().GetCurrentLanguage()
                .StartsWith("zh", StringComparison.OrdinalIgnoreCase);
        }
        catch
        {
            return CultureInfo.CurrentUICulture.Name
                .StartsWith("zh", StringComparison.OrdinalIgnoreCase);
        }
    }

    /// <summary>
    /// 便携模式回退提示：exe 旁存在 <c>ClipBridge.portable</c>，但 <c>&lt;exeDir&gt;\data</c> 不可写时，
    /// <see cref="CoreConfigBuilder.ResolveDataRootInfo"/> 已整体回退到 <c>%LOCALAPPDATA%\ClipBridge</c>。
    /// 这里把原因明确告诉用户（对话框；失败则退化为托盘气泡），避免“以为在用便携版、
    /// 数据却写到了别处”的静默半分裂。
    /// </summary>
    private static void NotifyPortableDataRootFallback()
    {
        var resolution = CoreConfigBuilder.ResolveDataRootInfo();
        if (string.IsNullOrEmpty(resolution.PortableFallbackReason))
        {
            return;
        }

        var window = MainWindow;
        if (window == null)
        {
            return;
        }

        window.DispatcherQueue.TryEnqueue(async () =>
        {
            // 让“未登录提醒”等已有启动弹窗先走；避免同时打开两个 ContentDialog。
            await Task.Delay(1500);
            try
            {
                await WaitLocalizerReadyAsync();
                var isChinese = Localizer.Get().GetCurrentLanguage()
                    .StartsWith("zh", StringComparison.OrdinalIgnoreCase);

                var title = isChinese ? "便携模式已回退" : "Portable mode fallback";
                var content = string.Format(
                    isChinese
                        ? "检测到 ClipBridge.portable，但程序目录下的 data 文件夹不可写，数据已改存到：\n{0}\n\n原因：{1}\n\n如需真正的便携模式，请把整个文件夹解压/复制到可写位置后重新启动。"
                        : "ClipBridge.portable was found, but the data folder next to the executable is not writable. Data is stored in:\n{0}\n\nReason: {1}\n\nFor real portable mode, extract/copy the whole folder to a writable location and restart.",
                    resolution.Root,
                    resolution.PortableFallbackReason);

                await window.ShowMessageDialogAsync(content, title);
            }
            catch (Exception ex)
            {
                // 对话框失败（例如另一个 ContentDialog 还开着）时退化为托盘气泡；
                // 提示本身绝不能影响启动。
                System.Diagnostics.Debug.WriteLine($"[App] Portable fallback dialog failed: {ex.Message}");
                try
                {
                    var isChinese = Localizer.Get().GetCurrentLanguage()
                        .StartsWith("zh", StringComparison.OrdinalIgnoreCase);
                    App.GetService<TrayService>().ShowBalloonTip(
                        isChinese ? "便携模式已回退" : "Portable mode fallback",
                        isChinese
                            ? $"data 文件夹不可写，数据已改存到 {resolution.Root}"
                            : $"The data folder is not writable; data is stored in {resolution.Root}");
                }
                catch
                {
                }
            }
        });
    }

    /// <summary>
    /// 单实例保护：主实例返回 true；非主实例把激活重定向给主实例并返回 false（调用方应退出进程）。
    /// </summary>
    private static async Task<bool> EnsureSingleInstanceAsync()
    {
        try
        {
            var current = AppInstance.GetCurrent();
            var primary = AppInstance.FindOrRegisterForKey("ClipBridgeShellMain");

            if (primary.IsCurrent)
            {
                // 主实例：后续激活（例如再次双击图标）会被重定向到这里，把窗口带回前台
                primary.Activated += (_, _) => ActivateMainWindow();
                return true;
            }

            await primary.RedirectActivationToAsync(current.GetActivatedEventArgs());
            return false;
        }
        catch (Exception ex)
        {
            // 单实例检查失败时不要阻止应用启动
            System.Diagnostics.Debug.WriteLine($"[App] Single instance check failed: {ex.Message}");
            return true;
        }
    }

    private static void ActivateMainWindow()
    {
        StartupTrace.Mark("warm-activate-request");
        var window = MainWindow;
        if (window == null) return;

        window.DispatcherQueue.TryEnqueue(() =>
        {
            StartupTrace.Mark("warm-show-begin");
            if (SuppressForeground)
            {
                // 测量模式：可见但不抢焦点；CB_STARTUP_OFFSCREEN=1 时移到屏幕外，屏幕上完全看不到。
                var hwnd = WinRT.Interop.WindowNative.GetWindowHandle(window);
                StartupTrace.Mark(MeasurementWindow.ShowWithoutFocus(hwnd));
            }
            else
            {
                window.Show();
            }
            if (window.AppWindow.Presenter is OverlappedPresenter presenter)
            {
                presenter.Restore();
            }
            if (!SuppressForeground)
            {
                window.Activate();
            }

            // 窗口已重新可见：取消可能还挂在 3 秒延迟上的工作集裁剪（见 Helpers/WorkingSetTrimmer）。
            WorkingSetTrimmer.OnWindowVisible();

            StartupTrace.Mark("warm-activate-done");
        });
    }

    /// <summary>
    /// 注册应用通知。原先在 App 构造里执行，实测占 Release 冷启动约 103ms，
    /// 而通知不可能在首帧之前到达，故移动到窗口显示之后。
    /// </summary>
    private void InitializeNotifications()
    {
        try
        {
            App.GetService<IAppNotificationService>().Initialize();
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"[App] Notification init failed: {ex.Message}");
        }

        // F4：把网络自愈事件接到通知上。必须在 Initialize() 之后（否则前几条会走降级
        // 路径），但即使 Initialize 失败也要订阅：Show() 返回 false 时会静默降级到
        // 应用内 Toast，而不是一条都不发。
        try
        {
            App.GetService<NetworkNotificationService>().Start();
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"[App] Network notification wiring failed: {ex.Message}");
        }
    }

    /// <summary>
    /// 启动日志自检。原先在 App 构造里执行，会经过 CoreLogDispatcher → StashLogManager
    /// 同步落盘（实测约 30ms）；移动到窗口显示之后，避免占用启动关键路径。
    /// </summary>
    private void RunStartupLogSmokeTest()
    {
        try
        {
            var loggerFactory = _services.GetRequiredService<Microsoft.Extensions.Logging.ILoggerFactory>();
            loggerFactory.CreateLogger("App").LogInformation("App started - testing log system");
        }
        catch
        {
            // 日志系统初始化失败，但不影响应用启动
        }
    }

    private async Task InitializeTrayAsync()
    {
        // TrayService.RebuildContextMenu() 在 Initialize() 内部就会调用 Localizer.Get()。
        // 延迟本地化模式下必须显式等待，否则托盘菜单会拿到未就绪的本地化 key。
        // 本方法在窗口激活之后才执行，等待不占用“到窗口可见”的时间。
        await WaitLocalizerReadyAsync();

        try
        {
            var tray = App.GetService<TrayService>();
            // 图标文件加载在线程池；托盘对象创建/ForceCreate 回到本方法捕获的 UI 线程。
            // 退出流程若在等待期间开始（TrayService.Dispose），InitializeAsync 会跳过创建。
            await tray.InitializeAsync();

            // 托盘-only 生命周期（主窗口为 null）时应用本来就不可见：按“已隐藏”排一次裁剪。
            // WorkingSetTrimmer 不依赖窗口对象，因此这里不会因为 null 而失败。
            if (App.MainWindow == null)
            {
                WorkingSetTrimmer.OnWindowHidden();
            }

            tray.ShowWindowRequested += (_, _) =>
            {
                if (App.MainWindow != null)
                {
                    App.MainWindow.Show();
                    // 从最小化状态恢复到正常窗口
                    if (App.MainWindow.AppWindow.Presenter is Microsoft.UI.Windowing.OverlappedPresenter p)
                    {
                        p.Restore();
                    }
                    App.MainWindow.Activate();

                    // 从托盘显示后窗口重新可见：取消尚未触发的延迟裁剪。
                    WorkingSetTrimmer.OnWindowVisible();
                }
            };

            tray.ExitRequested += async (_, _) =>
            {
                await Helpers.AppLifecycleHelper.GracefulShutdownAsync();
            };
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"[App] Tray init failed: {ex.Message}");
        }
    }

    /// <summary>
    /// 检测硬件加速状态（仅在 Debug 模式下）
    /// </summary>
    private void CheckHardwareAcceleration()
    {
        try
        {
            // 检查环境变量
            var disableHwAccel = Environment.GetEnvironmentVariable("WINUI_DISABLE_HW_ACCEL");
            var dxgiDisableHwAccel = Environment.GetEnvironmentVariable("DXGI_DISABLE_HW_ACCEL");

            var message = "硬件加速检测:\n";
            message += $"WINUI_DISABLE_HW_ACCEL: {disableHwAccel ?? "未设置"}\n";
            message += $"DXGI_DISABLE_HW_ACCEL: {dxgiDisableHwAccel ?? "未设置"}\n";
            message += "\n提示: 如果使用 'Microsoft Basic Render Driver'，请检查:\n";
            message += "1. Windows 设置 → 系统 → 显示 → 图形设置\n";
            message += "2. 添加应用并设置为 '高性能'\n";
            message += "3. 确保显卡驱动是最新版本\n";
            message += "4. 使用 Release 模式运行（Debug 模式可能使用软件渲染）";

            System.Diagnostics.Debug.WriteLine(message);
        }
        catch
        {
            // 忽略检测失败
        }
    }

    /// <summary>
    /// 本地化初始化的安全包装：任何异常都只写 Debug 输出，绝不让任务进入 faulted 状态。
    ///
    /// 为什么必须这样：延迟 Shell 构建、托盘初始化、标题补写都会 await 这个任务。
    /// 任务一旦 faulted，每次 await 都会抛出异常 —— 延迟 Shell 构建会直接失败，
    /// 窗口将永久停在空白占位层。这样包一层之后，await 它永远安全。
    /// </summary>
    private static async Task RunLocalizerSafelyAsync()
    {
        try
        {
            await ((App)Current).InitializeLocalizer();
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"[App] Localizer initialization failed: {ex}");
        }
        finally
        {
            StartupTrace.Mark("localizer-done");
        }
    }

    /// <summary>
    /// 本地化器就绪后，在 UI 线程把窗口标题换成正式本地化文本。
    ///
    /// MainWindow 构造时本地化器可能还没建好（延迟本地化），所以构造期只设置固定字面量兜底；
    /// 最终标题仍是 Localizer.Get().GetLocalizedString("AppDisplayName")，与改动前逐字一致。
    /// </summary>
    private static async Task ApplyLocalizedTitleWhenReadyAsync()
    {
        try
        {
            await WaitLocalizerReadyAsync();

            var window = MainWindow;
            if (window == null)
            {
                return;
            }

            // 必须回到 UI 线程才能改 Window.Title。
            // App.MainWindow 的静态类型是 Window，先转成 MainWindow 再调用标题方法。
            window.DispatcherQueue.TryEnqueue(() => (window as MainWindow)?.ApplyLocalizedTitle());
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"[App] Apply localized title failed: {ex}");
        }
    }

    private async Task InitializeLocalizer()
    {
        StartupTrace.Mark("localizer-enter");
        // 兼容非打包（unpackaged）模式：ApplicationData.Current 在非打包模式下会崩溃。
        // 非打包回退里的数据根解析/目录创建是同步磁盘工作，排到线程池；本方法本身运行在
        // 首帧之后的延迟本地化任务里，多一次 await 不影响窗口可见耗时。
        string localFolderPath;
        try
        {
            localFolderPath = ApplicationData.Current.LocalFolder.Path;
        }
        catch (InvalidOperationException)
        {
            // 非打包模式：本地化缓存目录跟随统一解析的数据根
            // （默认 %LOCALAPPDATA%\ClipBridge，便携模式下是 <exeDir>\data）。
            localFolderPath = await Task.Run(() =>
            {
                var root = CoreConfigBuilder.ResolveDataRoot("ClipBridge");
                if (!Directory.Exists(root)) Directory.CreateDirectory(root);
                return root;
            });
        }
        StartupTrace.Mark("localizer-folder-done");

        // 1) 准备 Strings 文件夹（存在性检查/创建同样是同步磁盘工作）
        var stringsPath = await Task.Run(() =>
        {
            var path = Path.Combine(localFolderPath, "Strings");
            if (!Directory.Exists(path)) Directory.CreateDirectory(path);
            return path;
        });

        const string resw = "Resources.resw";
        await CreateStringResourceFileIfNotExists(stringsPath, "en-US", resw);
        await CreateStringResourceFileIfNotExists(stringsPath, "zh-CN", resw);
        StartupTrace.Mark("localizer-resw-done");

        // 2) 读取已保存的语言
        // 启动期串行化：LEVER 2 让“主题设置读取”与本地化并发启动。LocalSettingsService 的
        // 首次初始化已改为单飞任务（并发首读共享同一次加载），不会互相覆盖内存设置；
        // 这里仍显式等主题读取完成，使“主题读取 → 语言读取/写回”的顺序固定、可测量。
        // 本地化本身已在首帧之外，这点等待不影响窗口可见耗时。
        if (StartupThemeReadTask is { } themeRead)
        {
            try
            {
                await themeRead;
            }
            catch
            {
                // 主题读取失败由 ActivationService 自己处理，这里只是串行化，不能因此中断本地化。
            }
        }

        var settings = App.GetService<ILocalSettingsService>();
        var saved = await settings.ReadSettingAsync<string>("PreferredLanguage");
        var defaultLang = NormalizeLanguageTag(saved ?? CultureInfo.CurrentUICulture.Name);

        if (string.IsNullOrEmpty(saved) || saved != defaultLang)
        {
            await settings.SaveSettingAsync("PreferredLanguage", defaultLang);
            if (string.IsNullOrEmpty(saved))
                await settings.SaveSettingAsync("IsFirstRun", false);
        }
        StartupTrace.Mark("localizer-settings-done");

        // 3) 用默认语言构建 Localizer，然后显式 SetLanguage 覆盖内部持久化
        var localizer = await new LocalizerBuilder()
            .AddStringResourcesFolderForLanguageDictionaries(stringsPath)
            .SetOptions(o => o.DefaultLanguage = defaultLang)
            .Build();
        StartupTrace.Mark("localizer-build-done");
        if (localizer.GetCurrentLanguage() != defaultLang)
            _ = localizer.SetLanguage(defaultLang);
    }

    private static string NormalizeLanguageTag(string? t)
    {
        if (string.IsNullOrWhiteSpace(t)) return "en-US";
        t = t.Trim();
        if (t.StartsWith("en", StringComparison.OrdinalIgnoreCase)) return "en-US";
        if (t.StartsWith("zh", StringComparison.OrdinalIgnoreCase)) return "zh-CN";
        return "en-US";
    }

    private static async Task CreateStringResourceFileIfNotExists(string stringsPath, string language, string resourceFileName)
    {
        // 随包资源由 LoadStringResourcesFileFromAppResource（ms-appx 或输出目录）提供；
        // 版本戳/合并策略集中在无 UI 的 LocalizedResourceCache：
        // - 同一应用版本下新增的随包键会补进已有缓存；
        // - 缓存中已有的值（含用户改过的译文、自定义键）不会被覆盖或删除；
        // - 随包内容未变化时不重写任何缓存文件；
        // - 缓存 XML 损坏或读取失败时保留原文件，只在 Debug 输出记录原因。
        var resourceRelativePath = Path.Combine("Strings", language, resourceFileName);
        try
        {
            var file = await LoadStringResourcesFileFromAppResource(resourceRelativePath);
            var bundledContent = await FileIO.ReadTextAsync(file);
            var appVersion = GetAppVersion();

            // 同步逻辑会读取缓存、合并 XML 并原子写回 resw 缓存（每个语言一次），
            // 全部是同步磁盘 IO；放到线程池，避免每次启动在 UI 线程上重写缓存文件。
            var result = await Task.Run(() =>
                LocalizedResourceCache.Synchronize(
                    stringsPath,
                    language,
                    resourceFileName,
                    bundledContent,
                    appVersion));

            if (!result.Succeeded)
            {
                System.Diagnostics.Debug.WriteLine(
                    $"[App] Localized resource cache for {language} left unchanged: {result.Error}");
            }
        }
        catch (Exception ex)
        {
            // 读取随包资源失败时保留现有缓存，不删除、不覆盖。
            System.Diagnostics.Debug.WriteLine($"[App] Failed to update resource {language}: {ex.Message}");
        }
    }

    /// <summary>
    /// 获取用于本地化资源版本戳的应用版本号（打包/非打包均可工作）。
    /// </summary>
    private static string GetAppVersion()
    {
        try
        {
            var package = Windows.ApplicationModel.Package.Current;
            if (package != null)
            {
                var v = package.Id.Version;
                return $"{v.Major}.{v.Minor}.{v.Build}.{v.Revision}";
            }
        }
        catch
        {
            // 非打包模式下 Package.Current 会抛异常，退回到程序集版本
        }

        try
        {
            return typeof(App).Assembly.GetName().Version?.ToString() ?? "0.0.0.0";
        }
        catch
        {
            return "0.0.0.0";
        }
    }

    private static async Task<StorageFile> LoadStringResourcesFileFromAppResource(string filePath)
    {
        try
        {
            Uri resourcesFileUri = new($"ms-appx:///{filePath}");
            return await StorageFile.GetFileFromApplicationUriAsync(resourcesFileUri);
        }
        catch
        {
            // 非打包模式下的退路：尝试直接从文件系统读取
            var fullPath = Path.Combine(AppContext.BaseDirectory, filePath);
            if (File.Exists(fullPath))
            {
                return await StorageFile.GetFileFromPathAsync(fullPath);
            }
            throw;
        }
    }

    /// <summary>
    /// 检测 WinUI 壳当前正在使用的 core_ffi_windows.dll，
    /// 并与 Rust 输出目录中的最新 DLL 进行比对，
    /// 在通知中显示：是否为最新版本、文件大小、创建/修改时间、
    /// Debug/Release、TFM、架构（x64）、RID（win-x64）等信息。
    ///
    /// 逻辑顺序：
    /// 1. 自动在运行目录及周边搜索 DLL（FindCoreDll）
    /// 2. 读取 Rust 的官方构建目录 DLL
    /// 3. 比较 LastWriteTime 判断是否为最新
    /// 4. 使用 AnalyzeBuildInfo 解析 DLL 所在路径的构建信息
    /// 5. 通过通知显示最终检测结果
    /// </summary>
    private void PrintCoreDllInfo()
    {
        try
        {
            var dllName = "core_ffi_windows.dll";

            // 1. 找到 WinUI 实际运行时使用的 DLL
            var appDllPath = FindCoreDll(dllName);

            // 2. Rust 官方输出目录 DLL
            var rustDllPath =
                @"C:\Project\ClipBridge\target\x86_64-pc-windows-msvc\release\core_ffi_windows.dll";

            string header;
            string body;

            var appDllExists = !string.IsNullOrEmpty(appDllPath) && File.Exists(appDllPath);
            var rustDllExists = File.Exists(rustDllPath);

            FileInfo? appInfo = appDllExists ? new FileInfo(appDllPath!) : null;
            FileInfo? rustInfo = rustDllExists ? new FileInfo(rustDllPath) : null;

            // ============================
            // 🔍 3. 生成结论 (header)
            // ============================
            if (appDllExists && rustDllExists)
            {
                if (appInfo!.LastWriteTime >= rustInfo!.LastWriteTime)
                    header = $"✔ 已是最新 DLL";
                else
                    header = $"❌ DLL 落后 — Rust 有更新版本";
            }
            else if (!rustDllExists)
            {
                header = "⚠ Rust 输出 DLL 不存在";
            }
            else
            {
                header = "❌ 未找到应用 DLL";
            }

            // ============================
            // 📄 4. body 显示所有详细信息
            // ============================
            var buildInfo = appDllExists ? AnalyzeBuildInfo(appDllPath!) : default;

            body =
                $"应用DLL: {(appDllExists ? appDllPath : "未找到")}\n" +
                (appDllExists ?
                    $"大小: {appInfo!.Length:N0} 字节\n" +
                    $"创建: {appInfo.CreationTime}\n" +
                    $"修改: {appInfo.LastWriteTime}\n" +
                    $"配置: {buildInfo.Configuration}\n" +
                    $"TFM: {buildInfo.Tfm}\n" +
                    $"架构目录: {buildInfo.Arch}\n" +
                    $"RID目录: {buildInfo.RidDir}\n\n"
                    : ""
                ) +
                $"Rust DLL: {(rustDllExists ? rustDllPath : "不存在")}\n" +
                (rustDllExists ?
                    $"创建: {rustInfo!.CreationTime}\n" +
                    $"修改: {rustInfo.LastWriteTime}\n" : "");

            // 开发诊断：写 Debug 输出而不是弹系统通知。
            // 原因：① 每次调试启动都弹通知是纯噪声；② 通知注册已移到首帧之后，
            // 这里若提前 Show 会因尚未 Initialize 而失效。
            System.Diagnostics.Debug.WriteLine($"[CoreDll] {header}\n{body}");
        }
        catch (Exception ex)
        {
            System.Diagnostics.Debug.WriteLine($"[CoreDll] 读取 DLL 信息失败: {ex.Message}");
        }
    }


    /// <summary>
    /// 在 WinUI 壳的运行目录 (AppContext.BaseDirectory) 以及其父目录中
    /// 自动搜索 core_ffi_windows.dll，
    /// 支持查找：
    /// - 当前目录
    /// - 当前目录下的 win-x64 目录
    /// - 向上最多 5 层目录
    ///
    /// 适配各种输出结构：
    /// bin/x64/Debug/net9.0/
    /// bin/Debug/net9.0/win-x64/
    /// Release/net8.0/
    ///
    /// 返回：DLL 的完整路径（如果找到）
    /// </summary>
    private static string? FindCoreDll(string dllName)
    {
        var current = AppContext.BaseDirectory?
            .TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar);

        if (string.IsNullOrEmpty(current))
            return null;

        const int maxLevels = 5;
        var level = 0;

        while (current != null && level <= maxLevels)
        {
            // 1. 当前目录
            var candidate = Path.Combine(current, dllName);
            if (File.Exists(candidate))
                return candidate;

            // 2. 当前目录下的 win-x64
            var winX64 = Path.Combine(current, "win-x64", dllName);
            if (File.Exists(winX64))
                return winX64;

            // 上一层
            var parent = Directory.GetParent(current);
            current = parent?.FullName;
            level++;
        }

        return null;
    }

    /// <summary>
    /// 解析 DLL 所在路径中的构建信息，包括：
    /// - Debug / Release
    /// - TFM（如 net9.0-windows10.0.26100.0）
    /// - 架构目录（x64 / arm64）
    /// - RID 目录（win-x64）
    ///
    /// 解析逻辑来自目录名称自动推断，
    /// 不依赖任何写死路径，适配所有 WinUI3 输出结构。
    /// </summary>
    private static (string Configuration, string Tfm, string Arch, string RidDir) AnalyzeBuildInfo(string dllPath)
    {
        var dir = Path.GetDirectoryName(dllPath) ?? string.Empty;

        var parts = dir
            .Split(new[] { Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar },
                   StringSplitOptions.RemoveEmptyEntries);

        // 配置：Debug / Release
        var configuration = parts.FirstOrDefault(p =>
            p.Equals("Debug", StringComparison.OrdinalIgnoreCase) ||
            p.Equals("Release", StringComparison.OrdinalIgnoreCase)
        ) ?? "未知";

        // TFM：例如 net9.0-windows10.0.26100.0
        var tfm = parts.FirstOrDefault(p =>
            p.StartsWith("net", StringComparison.OrdinalIgnoreCase)
        ) ?? "未知";

        // 架构目录：x64 / x86 / arm64
        var arch = parts.FirstOrDefault(p =>
            p.Equals("x64", StringComparison.OrdinalIgnoreCase) ||
            p.Equals("x86", StringComparison.OrdinalIgnoreCase) ||
            p.Equals("arm64", StringComparison.OrdinalIgnoreCase)
        ) ?? "未知";

        // RID 目录：win-x64 / win-x86 / win-arm64 等
        var ridDir = parts.FirstOrDefault(p =>
            p.StartsWith("win-", StringComparison.OrdinalIgnoreCase)
        ) ?? "无";

        return (configuration, tfm, arch, ridDir);
    }



}
