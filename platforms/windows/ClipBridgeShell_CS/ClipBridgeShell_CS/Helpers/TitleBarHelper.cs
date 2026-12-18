using System.Runtime.InteropServices;

using Microsoft.UI;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;

using Windows.UI;
using Windows.UI.ViewManagement;

namespace ClipBridgeShell_CS.Helpers;

// Synchronizes AppWindowTitleBar caption button colors and DWM dark-mode frame
// state with the shell's active ElementTheme without sending synthetic
// WM_ACTIVATE messages (which put WinAppSDK 2.x MicaBackdrop into inactive
// flat fallback until the user clicks the title bar).
internal class TitleBarHelper
{
    private const int DwmwaUseImmersiveDarkMode = 20;

    [DllImport("dwmapi.dll")]
    private static extern int DwmSetWindowAttribute(
        IntPtr hwnd,
        int dwAttribute,
        ref int pvAttribute,
        int cbAttribute);

    public static void UpdateTitleBar(ElementTheme theme)
    {
        // Safe no-op while the shell has no window yet (or after the window closed).
        if (App.MainWindow is not { } mainWindow || !mainWindow.ExtendsContentIntoTitleBar)
        {
            return;
        }

        if (theme == ElementTheme.Default)
        {
            var uiSettings = new UISettings();
            var background = uiSettings.GetColorValue(UIColorType.Background);

            theme = background == Colors.White ? ElementTheme.Light : ElementTheme.Dark;
        }

        if (theme == ElementTheme.Default)
        {
            theme = Application.Current.RequestedTheme == ApplicationTheme.Light ? ElementTheme.Light : ElementTheme.Dark;
        }

        var titleBar = mainWindow.AppWindow.TitleBar;
        var isDark = theme == ElementTheme.Dark;

        titleBar.BackgroundColor = Colors.Transparent;
        titleBar.InactiveBackgroundColor = Colors.Transparent;
        titleBar.ButtonBackgroundColor = Colors.Transparent;
        titleBar.ButtonInactiveBackgroundColor = Colors.Transparent;

        var foreground = isDark ? Colors.White : Colors.Black;
        var inactiveForeground = isDark
            ? Color.FromArgb(0x99, 0xFF, 0xFF, 0xFF)
            : Color.FromArgb(0x99, 0x00, 0x00, 0x00);

        titleBar.ButtonForegroundColor = foreground;
        titleBar.ButtonHoverForegroundColor = foreground;
        titleBar.ButtonPressedForegroundColor = foreground;
        titleBar.ButtonInactiveForegroundColor = inactiveForeground;

        titleBar.ButtonHoverBackgroundColor = isDark
            ? Color.FromArgb(0x19, 0xFF, 0xFF, 0xFF)
            : Color.FromArgb(0x14, 0x00, 0x00, 0x00);

        titleBar.ButtonPressedBackgroundColor = isDark
            ? Color.FromArgb(0x28, 0xFF, 0xFF, 0xFF)
            : Color.FromArgb(0x22, 0x00, 0x00, 0x00);

        var hwnd = WinRT.Interop.WindowNative.GetWindowHandle(mainWindow);
        if (hwnd != IntPtr.Zero)
        {
            var darkMode = isDark ? 1 : 0;
            _ = DwmSetWindowAttribute(hwnd, DwmwaUseImmersiveDarkMode, ref darkMode, sizeof(int));
        }

        titleBar.PreferredHeightOption = TitleBarHeightOption.Tall;
    }

    public static void ApplySystemThemeToCaptionButtons()
    {
        if (App.MainWindow?.Content is FrameworkElement root)
        {
            UpdateTitleBar(root.RequestedTheme == ElementTheme.Default ? root.ActualTheme : root.RequestedTheme);
        }
    }
}
