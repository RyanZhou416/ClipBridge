using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.Services.Logging;

using Microsoft.UI.Xaml;

namespace ClipBridgeShell_CS.Helpers;

/// <summary>
/// Unified graceful shutdown following the documented exit sequence (5.7.6):
/// 1. Stop ClipboardWatcher
/// 2. CoreHost.Shutdown()
/// 3. Flush pending fallback logs asynchronously
/// 4. Release tray resources
/// 5. Exit process
/// </summary>
public static class AppLifecycleHelper
{
    private static bool _isShuttingDown;

    public static async Task GracefulShutdownAsync()
    {
        if (_isShuttingDown)
        {
            return;
        }
        _isShuttingDown = true;

        try
        {
            var clipboardWatcher = App.GetService<ClipboardWatcher>();
            clipboardWatcher.Shutdown();
        }
        catch
        {
        }

        try
        {
            var coreHost = App.GetService<Contracts.Services.ICoreHostService>();
            using var cts = new CancellationTokenSource(TimeSpan.FromSeconds(5));
            await coreHost.ShutdownAsync(cts.Token);
        }
        catch
        {
        }

        try
        {
            await App.GetService<StashLogManager>().FlushAsync().WaitAsync(TimeSpan.FromSeconds(2));
        }
        catch
        {
        }

        try
        {
            var tray = App.GetService<TrayService>();
            tray.Dispose();
        }
        catch
        {
        }

        Application.Current.Exit();
    }
}
