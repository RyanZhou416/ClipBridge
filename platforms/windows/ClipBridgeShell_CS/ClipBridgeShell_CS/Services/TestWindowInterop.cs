using System.Diagnostics;
using System.Runtime.InteropServices;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Win32 helpers used exclusively by isolated --test-mode windows so automated
/// visual verification never activates, steals foreground focus, or disturbs the
/// user's active desktop.
/// </summary>
internal static class TestWindowInterop
{
    private static readonly IntPtr HwndBottom = new(1);
    private const uint SwpNoSize = 0x0001;
    private const uint SwpNoMove = 0x0002;
    private const uint SwpNoZOrder = 0x0004;
    private const uint SwpNoActivate = 0x0010;
    private const uint SwpFrameChanged = 0x0020;
    private const uint SwpShowWindow = 0x0040;
    private const int GwlExStyle = -20;
    private const long WsExToolWindow = 0x00000080L;
    private const long WsExAppWindow = 0x00040000L;
    private const long WsExNoActivate = 0x08000000L;
    private const uint GrGdiObjects = 0;
    private const uint GrUserObjects = 1;

    internal static void ShowBottomNoActivate(IntPtr hwnd, int? logicalWidth = null, int? logicalHeight = null)
    {
        if (hwnd == IntPtr.Zero)
        {
            return;
        }

        // Argus non-intrusive trio: prevent activation, remove taskbar button, and
        // disable pointer input so the window can never consume user clicks or focus.
        var exStyle = GetWindowLongPtr(hwnd, GwlExStyle).ToInt64();
        var targetStyle = (exStyle | WsExNoActivate | WsExToolWindow) & ~WsExAppWindow;
        if (targetStyle != exStyle)
        {
            _ = SetWindowLongPtr(hwnd, GwlExStyle, new IntPtr(targetStyle));
        }

        _ = EnableWindow(hwnd, false);

        if (logicalWidth.HasValue && logicalHeight.HasValue)
        {
            ResizeNoActivate(hwnd, logicalWidth.Value, logicalHeight.Value);
        }

        _ = SetWindowPos(
            hwnd,
            HwndBottom,
            0,
            0,
            0,
            0,
            SwpNoMove | SwpNoSize | SwpNoActivate | SwpShowWindow | SwpFrameChanged);
    }

    internal static void ResizeNoActivate(IntPtr hwnd, int logicalWidth, int logicalHeight)
    {
        if (hwnd == IntPtr.Zero)
        {
            return;
        }

        var dpi = GetDpi(hwnd);
        var widthPx = (int)Math.Ceiling(logicalWidth * dpi / 96.0);
        var heightPx = (int)Math.Ceiling(logicalHeight * dpi / 96.0);
        _ = SetWindowPos(
            hwnd,
            IntPtr.Zero,
            0,
            0,
            Math.Max(320, widthPx),
            Math.Max(240, heightPx),
            SwpNoMove | SwpNoZOrder | SwpNoActivate);
    }

    internal static uint GetDpi(IntPtr hwnd)
    {
        if (hwnd == IntPtr.Zero)
        {
            return 96;
        }

        var dpi = GetDpiForWindow(hwnd);
        return dpi == 0 ? 96u : dpi;
    }

    internal static (int Width, int Height) GetClientSize(IntPtr hwnd)
    {
        if (hwnd == IntPtr.Zero || !GetClientRect(hwnd, out var rect))
        {
            return (0, 0);
        }

        return (Math.Max(0, rect.Right - rect.Left), Math.Max(0, rect.Bottom - rect.Top));
    }

    internal static bool IsForeground(IntPtr hwnd) =>
        hwnd != IntPtr.Zero && GetForegroundWindow() == hwnd;

    internal static (long WorkingSetBytes, long PrivateBytes, uint HandleCount, uint GdiObjects, uint UserObjects)
        ReadProcessMetrics()
    {
        using var process = Process.GetCurrentProcess();
        process.Refresh();
        var handle = process.Handle;
        _ = GetProcessHandleCount(handle, out var handles);
        var gdi = GetGuiResources(handle, GrGdiObjects);
        var user = GetGuiResources(handle, GrUserObjects);
        return (process.WorkingSet64, process.PrivateMemorySize64, handles, gdi, user);
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct NativeRect
    {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetWindowPos(
        IntPtr hWnd,
        IntPtr hWndInsertAfter,
        int x,
        int y,
        int cx,
        int cy,
        uint uFlags);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern IntPtr GetWindowLongPtr(IntPtr hWnd, int nIndex);

    [DllImport("user32.dll", SetLastError = true)]
    private static extern IntPtr SetWindowLongPtr(IntPtr hWnd, int nIndex, IntPtr dwNewLong);

    [DllImport("user32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool EnableWindow(IntPtr hWnd, [MarshalAs(UnmanagedType.Bool)] bool bEnable);

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr hWnd);

    [DllImport("user32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetClientRect(IntPtr hWnd, out NativeRect rect);

    [DllImport("user32.dll")]
    private static extern IntPtr GetForegroundWindow();

    [DllImport("user32.dll")]
    private static extern uint GetGuiResources(IntPtr hProcess, uint uiFlags);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetProcessHandleCount(IntPtr hProcess, out uint pdwHandleCount);
}
