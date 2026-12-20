using System.Runtime.InteropServices;

using ClipBridgeShell_CS.Core.ViewLogic;
using ClipBridgeShell_CS.Models;

using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;

using Windows.Graphics;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Restores and persists main-window bounds using <see cref="WindowPlacementPolicy"/>
/// so unplugged secondary displays never strand ClipBridge off-screen.
/// </summary>
internal static class WindowPlacementHelper
{
    private delegate bool MonitorEnumProc(IntPtr hMonitor, IntPtr hdcMonitor, ref NativeRect lprcMonitor, IntPtr dwData);

    [StructLayout(LayoutKind.Sequential)]
    private struct NativeRect
    {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct MonitorInfo
    {
        public uint Size;
        public NativeRect Monitor;
        public NativeRect WorkArea;
        public uint Flags;
    }

    private const uint MonitorInfoPrimaryFlag = 1;

    public static void RestorePlacement(Window window, HostPreferences prefs)
    {
        try
        {
            var workAreas = EnumerateMonitorWorkAreas();
            SavedWindowPlacement? saved = prefs is { WindowX: { } x, WindowY: { } y, WindowWidth: { } w, WindowHeight: { } h }
                ? new SavedWindowPlacement(x, y, w, h, prefs.WindowMaximized)
                : null;
            var resolved = WindowPlacementPolicy.ResolveSafeBounds(saved, workAreas);
            window.AppWindow.MoveAndResize(new RectInt32(
                resolved.Bounds.X,
                resolved.Bounds.Y,
                resolved.Bounds.Width,
                resolved.Bounds.Height));
            if (resolved.IsMaximized && window.AppWindow.Presenter is OverlappedPresenter presenter)
            {
                presenter.Maximize();
            }
        }
        catch (Exception)
        {
        }
    }

    public static async Task SavePlacementAsync(Window window, LocalSettingsService settings)
    {
        try
        {
            var appWindow = window.AppWindow;
            if (appWindow is null) return;
            var isMaximized = appWindow.Presenter is OverlappedPresenter p
                && p.State == OverlappedPresenterState.Maximized;
            var isMinimized = appWindow.Presenter is OverlappedPresenter pMin
                && pMin.State == OverlappedPresenterState.Minimized;
            if (isMinimized) return;

            var pos = appWindow.Position;
            var size = appWindow.Size;
            if (size.Width < 320 || size.Height < 240) return;

            var current = settings.Current;
            var updated = isMaximized
                ? current with
                {
                    WindowMaximized = true
                }
                : current with
                {
                    WindowX = pos.X,
                    WindowY = pos.Y,
                    WindowWidth = size.Width,
                    WindowHeight = size.Height,
                    WindowMaximized = false,
                };
            if (updated != current)
            {
                await settings.SaveAsync(updated).ConfigureAwait(false);
            }
        }
        catch (Exception)
        {
        }
    }

    private static IReadOnlyList<RectInt> EnumerateMonitorWorkAreas()
    {
        var list = new List<RectInt>();
        var primary = default(RectInt?);
        MonitorEnumProc callback = (hMon, _, ref _, _) =>
        {
            var info = new MonitorInfo { Size = (uint)Marshal.SizeOf<MonitorInfo>() };
            if (GetMonitorInfo(hMon, ref info))
            {
                var rect = new RectInt(
                    info.WorkArea.Left,
                    info.WorkArea.Top,
                    info.WorkArea.Right - info.WorkArea.Left,
                    info.WorkArea.Bottom - info.WorkArea.Top);
                if ((info.Flags & MonitorInfoPrimaryFlag) != 0)
                {
                    primary = rect;
                }
                else
                {
                    list.Add(rect);
                }
            }

            return true;
        };

        _ = EnumDisplayMonitors(IntPtr.Zero, IntPtr.Zero, callback, IntPtr.Zero);
        if (primary is { } p)
        {
            list.Insert(0, p);
        }

        return list;
    }

    [DllImport("user32.dll")]
    private static extern bool EnumDisplayMonitors(IntPtr hdc, IntPtr lprcClip, MonitorEnumProc lpfnEnum, IntPtr dwData);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern bool GetMonitorInfo(IntPtr hMonitor, ref MonitorInfo lpmi);
}
