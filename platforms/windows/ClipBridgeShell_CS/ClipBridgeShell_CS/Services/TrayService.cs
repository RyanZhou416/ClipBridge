using H.NotifyIcon;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

using WinUI3Localizer;

namespace ClipBridgeShell_CS.Services;

public sealed class TrayService : IDisposable
{
    private TaskbarIcon? _trayIcon;
    private bool _disposed;

    public event EventHandler? ShowWindowRequested;
    public event EventHandler? ExitRequested;

    /// <summary>
    /// 初始化托盘。图标文件读取（<see cref="File.Exists(string)"/> + <c>new Icon(path)</c>）是同步
    /// 磁盘 IO，放到线程池；<see cref="TaskbarIcon"/> 创建、菜单构建与 <c>ForceCreate()</c>
    /// 必须回到调用方线程（生产为 WinUI UI 线程）。
    /// 若等待图标加载期间应用已开始退出（<see cref="Dispose"/> 已执行），则不再创建托盘对象。
    /// </summary>
    public async Task InitializeAsync()
    {
        if (_trayIcon != null || _disposed)
        {
            return;
        }

        var iconPath = Path.Combine(AppContext.BaseDirectory, "Assets", "WindowIcon.ico");
        var icon = await Task.Run(() => File.Exists(iconPath) ? new System.Drawing.Icon(iconPath) : null);

        try
        {
            // 等待期间可能已被 Dispose（退出流程），或另一个初始化调用已完成。
            if (_disposed || _trayIcon != null)
            {
                return;
            }

            _trayIcon = new TaskbarIcon
            {
                ToolTipText = "ClipBridge",
            };

            if (icon != null)
            {
                _trayIcon.Icon = icon;
                // 所有权随赋值交给 TaskbarIcon（与原实现一致：原代码也不单独释放该 Icon）。
                icon = null;
            }

            RebuildContextMenu();

            _trayIcon.LeftClickCommand = new TrayRelayCommand(OnShowWindow);
            _trayIcon.DoubleClickCommand = new TrayRelayCommand(OnShowWindow);

            _trayIcon.ForceCreate();
        }
        finally
        {
            icon?.Dispose();
        }
    }

    public void RebuildContextMenu()
    {
        if (_trayIcon == null)
        {
            return;
        }

        var loc = Localizer.Get();

        var showLabel = loc.GetLocalizedString("Tray_ShowWindow");
        if (string.IsNullOrEmpty(showLabel) || showLabel == "Tray_ShowWindow")
        {
            showLabel = "Show Window";
        }

        var exitLabel = loc.GetLocalizedString("Tray_Exit");
        if (string.IsNullOrEmpty(exitLabel) || exitLabel == "Tray_Exit")
        {
            exitLabel = "Exit";
        }

        var menu = new MenuFlyout();
        var showItem = new MenuFlyoutItem { Text = showLabel };
        showItem.Click += (_, _) => OnShowWindow();
        menu.Items.Add(showItem);

        menu.Items.Add(new MenuFlyoutSeparator());

        var exitItem = new MenuFlyoutItem { Text = exitLabel };
        exitItem.Click += (_, _) => OnExit();
        menu.Items.Add(exitItem);

        _trayIcon.ContextFlyout = menu;
    }

    public void ShowBalloonTip(string title, string text)
    {
        _trayIcon?.ShowNotification(title, text);
    }

    private void OnShowWindow()
    {
        ShowWindowRequested?.Invoke(this, EventArgs.Empty);
    }

    private void OnExit()
    {
        ExitRequested?.Invoke(this, EventArgs.Empty);
    }

    public void Dispose()
    {
        if (_disposed)
        {
            return;
        }
        _disposed = true;
        _trayIcon?.Dispose();
        _trayIcon = null;
    }

    private sealed class TrayRelayCommand : System.Windows.Input.ICommand
    {
        private readonly Action _execute;
        public TrayRelayCommand(Action execute) => _execute = execute;
#pragma warning disable CS0067
        public event EventHandler? CanExecuteChanged;
#pragma warning restore CS0067
        public bool CanExecute(object? parameter) => true;
        public void Execute(object? parameter) => _execute();
    }
}
