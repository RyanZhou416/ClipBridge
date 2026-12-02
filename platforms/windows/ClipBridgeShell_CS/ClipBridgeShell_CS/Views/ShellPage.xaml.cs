using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Contracts.Services;
using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Helpers;
using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.ViewModels;
using ClipBridgeShell_CS.Views;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.Storage;
using Windows.System;
using WinUI3Localizer;

namespace ClipBridgeShell_CS.Views;

// TODO: Update NavigationViewItem titles and icons in ShellPage.xaml.
public sealed partial class ShellPage : Page
{
    public ShellViewModel ViewModel
    {
        get;
    }

    private readonly LogsPageGate _logsPageGate;

    public ShellPage(ShellViewModel viewModel)
    {
        StartupTrace.Mark("shellpage-ctor-enter");
        ViewModel = viewModel;
        InitializeComponent();
        StartupTrace.Mark("shellpage-xaml-done");

        // 日志页开关：导航项显隐跟随设置；关闭时 LogsPage 自己会停读并释放 WebView2。
        _logsPageGate = App.GetService<LogsPageGate>();
        _logsPageGate.Changed += OnLogsPageGateChanged;
        ApplyLogsNavigationVisibility();

        ViewModel.NavigationService.Frame = NavigationFrame;
        ViewModel.NavigationViewService.Initialize(NavigationViewControl);
        // 点导航项时先提交选中项（触发 NavigationView 选择动画），页面跳转随后在下一轮执行。
        ViewModel.NavigationViewService.SelectionRequested += OnNavigationSelectionRequested;

        // TODO: Set the title bar icon by updating /Assets/WindowIcon.ico.
        // A custom title bar is required for full window theme and Mica support.
        // https://docs.microsoft.com/windows/apps/develop/title-bar?tabs=winui3#full-customization
        if (App.MainWindow is { } mainWindow)
        {
            mainWindow.ExtendsContentIntoTitleBar = true;
            mainWindow.SetTitleBar(AppTitleBar);
            mainWindow.Activated += MainWindow_Activated;
        }
        StartupTrace.Mark("shellpage-ctor-exit");
        // 注意：构造函数里不要调用 Localizer.Get()。
        // 首次调用会触发本地化资源文件的读取/构建；ShellPage 现在虽然已推迟到首帧之后构建，
        // 但这条调用仍会把它拉回启动路径（TASK 2），所以本地化标题统一改到 OnLoaded 里设置。
    }

    private void OnLoaded(object sender, Microsoft.UI.Xaml.RoutedEventArgs e)
    {
        TitleBarHelper.UpdateTitleBar(RequestedTheme);

        // 首帧之后才取本地化字符串（原来在构造函数里，会强制 Localizer 在首帧前构建）。
        AppTitleBarText.Text = Localizer.Get().GetLocalizedString("AppDisplayName");

        // Shell 是在窗口第一次 Activate 之后才构建的，那次 Activated 事件已经错过；
        // 这里补上静态引用，保证系统主题变化时标题栏颜色仍能跟随。
        App.AppTitlebar = AppTitleBarText;

        KeyboardAccelerators.Add(BuildKeyboardAccelerator(VirtualKey.Left, VirtualKeyModifiers.Menu));
        KeyboardAccelerators.Add(BuildKeyboardAccelerator(VirtualKey.GoBack));


    }

    private void OnNavigationSelectionRequested(object item)
    {
        // 只更新 SelectedItem；真正的页面跳转由 NavigationViewService 在下一轮 UI 任务执行。
        ViewModel.Selected = item;
    }

    private void ApplyLogsNavigationVisibility()
    {
        LogsNavigationItem.Visibility = _logsPageGate.IsEnabled ? Visibility.Visible : Visibility.Collapsed;
    }

    private void OnLogsPageGateChanged(object? sender, bool enabled)
    {
        // 设置写入可能来自后台续体：切回 UI 线程再改可视状态。
        if (DispatcherQueue.HasThreadAccess)
        {
            ApplyLogsNavigationVisibility();
        }
        else
        {
            DispatcherQueue.TryEnqueue(ApplyLogsNavigationVisibility);
        }
    }

    private void MainWindow_Activated(object sender, WindowActivatedEventArgs args)
    {
        // 每次窗口激活都会触发；OnLoaded 已经设过同一个引用，
        // 这里只在引用变化时写入，省掉暖路径上每次激活的无谓赋值。
        if (!ReferenceEquals(App.AppTitlebar, AppTitleBarText))
        {
            App.AppTitlebar = AppTitleBarText;
        }
    }

    private void NavigationViewControl_DisplayModeChanged(NavigationView sender, NavigationViewDisplayModeChangedEventArgs args)
    {
        AppTitleBar.Margin = new Thickness()
        {
            Left = sender.CompactPaneLength * (sender.DisplayMode == NavigationViewDisplayMode.Minimal ? 2 : 1),
            Top = AppTitleBar.Margin.Top,
            Right = AppTitleBar.Margin.Right,
            Bottom = AppTitleBar.Margin.Bottom
        };
    }

    private static KeyboardAccelerator BuildKeyboardAccelerator(VirtualKey key, VirtualKeyModifiers? modifiers = null)
    {
        var keyboardAccelerator = new KeyboardAccelerator() { Key = key };

        if (modifiers.HasValue)
        {
            keyboardAccelerator.Modifiers = modifiers.Value;
        }

        keyboardAccelerator.Invoked += OnKeyboardAcceleratorInvoked;

        return keyboardAccelerator;
    }

    private static void OnKeyboardAcceleratorInvoked(KeyboardAccelerator sender, KeyboardAcceleratorInvokedEventArgs args)
    {
        var navigationService = App.GetService<INavigationService>();

        var result = navigationService.GoBack();

        args.Handled = result;
    }

    private void NavigationViewControl_Loaded(object sender, RoutedEventArgs e)
    {
        if (NavigationViewControl.SettingsItem is NavigationViewItem settings)
        {
            App.SettingsNavItem = settings;
            var loc = Localizer.Get();
            settings.Content = loc.GetLocalizedString("Shell_Settings");
            AutomationProperties.SetName(settings, loc.GetLocalizedString("Shell_Settings"));
        }
    }

    private async void OnAvatarTapped(object sender, TappedRoutedEventArgs e)
    {
        var accountService = App.GetService<IAccountService>();
        var hasAccount = await accountService.HasAccountAsync();

        if (!hasAccount)
        {
            // 显示登录窗口
            var loginDialog = new LoginDialog(accountService);
            loginDialog.XamlRoot = this.XamlRoot;
            await loginDialog.ShowAsync();
        }
        else
        {
            // 显示账号信息和更换账号选项
            var account = await accountService.LoadAccountAsync();
            if (account.HasValue)
            {
                var deviceName = System.Environment.MachineName;

                // 创建内容面板
                var contentPanel = new StackPanel
                {
                    Spacing = 12
                };

                var loc = Localizer.Get();

                // 账号信息
                var accountInfo = new TextBlock
                {
                    Text = string.Format(loc.GetLocalizedString("AccountInfo_Account"), account.Value.username),
                    FontSize = 14,
                    Margin = new Thickness(0, 0, 0, 8)
                };
                contentPanel.Children.Add(accountInfo);

                // 设备信息
                var deviceInfo = new TextBlock
                {
                    Text = string.Format(loc.GetLocalizedString("AccountInfo_Device"), deviceName),
                    FontSize = 14
                };
                contentPanel.Children.Add(deviceInfo);

                var dialog = new ContentDialog
                {
                    Title = loc.GetLocalizedString("AccountInfo_Title"),
                    Content = contentPanel,
                    PrimaryButtonText = loc.GetLocalizedString("AccountInfo_SwitchAccount"),
                    CloseButtonText = loc.GetLocalizedString("AccountInfo_Close"),
                    XamlRoot = this.XamlRoot
                };

                var result = await dialog.ShowAsync();

                // 如果点击了"更换账号"
                if (result == ContentDialogResult.Primary)
                {
                    // 清除当前账号
                    await accountService.ClearAccountAsync();

                    // 关闭核心（如果正在运行）
                    var coreHost = App.GetService<ICoreHostService>();
                    if (coreHost.State == CoreState.Ready ||
                        coreHost.State == CoreState.Loading)
                    {
                        await coreHost.ShutdownAsync();
                    }

                    // 显示登录对话框
                    var loginDialog = new LoginDialog(accountService);
                    loginDialog.XamlRoot = this.XamlRoot;
                    await loginDialog.ShowAsync();
                }
            }
        }
    }

}
