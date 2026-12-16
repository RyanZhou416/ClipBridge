using ClipBridgeShell_CS.Helpers;

using Microsoft.UI.Xaml;

namespace ClipBridgeShell_CS;

public sealed partial class MainWindow : Window
{
    public MainWindow()
    {
        StartupTrace.Mark("mainwindow-ctor-enter");
        InitializeComponent();
        Title = "ClipBridge";
        try
        {
            AppWindow.SetIcon(Path.Combine(AppContext.BaseDirectory, "Assets", "WindowIcon.ico"));
        }
        catch (Exception)
        {
            // A missing icon must not prevent the shell window from opening.
        }

        StartupTrace.Mark("mainwindow-ctor-exit");
    }
}
