using ClipBridgeShell_CS.Helpers;
using ClipBridgeShell_CS.Services;

using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;

using Windows.UI.ViewManagement;

namespace ClipBridgeShell_CS;

public sealed partial class MainWindow : Window
{
    private readonly DispatcherQueue _dispatcherQueue;
    private readonly UISettings _uiSettings;

    public MainWindow()
    {
        StartupTrace.Mark("mainwindow-ctor-enter");
        InitializeComponent();

        // Mica is the window backdrop; CB_NO_MICA=1 keeps the A/B screenshot switch.
        if (string.Equals(Environment.GetEnvironmentVariable("CB_NO_MICA")?.Trim(), "1", StringComparison.Ordinal))
        {
            StartupTrace.Mark("mica-disabled-by-env");
        }
        else
        {
            SystemBackdrop = new MicaBackdrop();
        }

        StartupTrace.Mark("mainwindow-backdrop-done");

        // Localization is initialized before the window is created, so the first
        // frame already carries the persisted language.
        Title = LocalizationService.GetString("AppDisplayName", "ClipBridge");

        try
        {
            AppWindow.SetIcon(Path.Combine(AppContext.BaseDirectory, "Assets", "WindowIcon.ico"));
        }
        catch (Exception)
        {
            // A missing icon must not prevent the shell window from opening.
        }

        _dispatcherQueue = DispatcherQueue.GetForCurrentThread();
        _uiSettings = new UISettings();
        _uiSettings.ColorValuesChanged += OnColorValuesChanged;

        StartupTrace.Mark("mainwindow-ctor-exit");
    }

    private void OnColorValuesChanged(UISettings sender, object args)
    {
        // ColorValuesChanged fires off the UI thread; caption-button colors must
        // be updated on the window's dispatcher.
        _ = _dispatcherQueue.TryEnqueue(TitleBarHelper.ApplySystemThemeToCaptionButtons);
    }
}
