using System.Runtime.InteropServices;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// AOT-safe Win32 surface for QuickPaste: global hotkey, foreground/caret/mouse
/// anchoring, monitor work area + DPI, tool-window styles, UIPI integrity compare,
/// and Ctrl+V injection. Native declarations live in Win32QuickPasteNative.cs.
/// </summary>
internal static partial class Win32QuickPasteInterop
{
    public const uint WmHotkey = 0x0312;
    public const uint ModNoRepeat = 0x4000;
    private const int GwlWndProc = -4;
    private const int GwlExStyle = -20;
    private const long WsExToolWindow = 0x00000080;
    private const uint MonitorDefaultToNearest = 2;
    private const uint MonitorDefaultToPrimary = 1;
    private const int SwHide = 0;
    private const int SwShow = 5;
    private const uint SwpNoSize = 0x0001;
    private const uint SwpNoMove = 0x0002;
    private const uint SwpNoActivate = 0x0010;
    private static readonly IntPtr HwndTopmost = new(-1);
    private static readonly IntPtr HwndNotTopmost = new(-2);

    public delegate IntPtr WndProcDelegate(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam);

    public readonly record struct MonitorWorkArea(int Left, int Top, int Right, int Bottom, uint Dpi);

    public static bool RegisterHotKey(IntPtr hwnd, int id, uint modifiers, uint virtualKey) =>
        RegisterHotKeyNative(hwnd, id, modifiers | ModNoRepeat, virtualKey);

    public static bool UnregisterHotKey(IntPtr hwnd, int id) => UnregisterHotKeyNative(hwnd, id);

    public static IntPtr GetForegroundWindow() => GetForegroundWindowNative();

    public static bool SetForegroundWindow(IntPtr hwnd) => SetForegroundWindowNative(hwnd);

    public static bool IsWindow(IntPtr hwnd) => IsWindowNative(hwnd);

    public static (int X, int Y) GetCursorPosition() =>
        GetCursorPos(out var point) ? (point.X, point.Y) : (0, 0);

    public static (int X, int Y)? TryGetCaretScreenPosition(IntPtr foregroundWindow)
    {
        if (foregroundWindow == IntPtr.Zero) return null;
        var threadId = GetWindowThreadProcessId(foregroundWindow, out _);
        if (threadId == 0) return null;
        var info = new GuiThreadInfo { Size = Marshal.SizeOf<GuiThreadInfo>() };
        if (!GetGUIThreadInfo(threadId, ref info) || info.Caret == IntPtr.Zero) return null;
        if (info.CaretRect.Left == 0 && info.CaretRect.Bottom == 0) return null;
        var point = new Point { X = info.CaretRect.Left, Y = info.CaretRect.Bottom };
        return ClientToScreen(info.Caret, ref point) ? (point.X, point.Y) : null;
    }

    public static MonitorWorkArea GetMonitorWorkAreaForPoint(int x, int y)
    {
        var monitor = MonitorFromPoint(new Point { X = x, Y = y }, MonitorDefaultToNearest);
        if (monitor == IntPtr.Zero) monitor = MonitorFromPoint(new Point(), MonitorDefaultToPrimary);
        var info = new MonitorInfo { Size = Marshal.SizeOf<MonitorInfo>() };
        var ok = monitor != IntPtr.Zero && GetMonitorInfoW(monitor, ref info);
        uint dpi = 96;
        if (monitor != IntPtr.Zero && GetDpiForMonitor(monitor, 0, out var dpiX, out _) == 0 && dpiX > 0)
        {
            dpi = dpiX;
        }

        return ok
            ? new MonitorWorkArea(info.Work.Left, info.Work.Top, info.Work.Right, info.Work.Bottom, dpi)
            : new MonitorWorkArea(0, 0, 1920, 1080, dpi);
    }

    public static void ApplyToolWindow(IntPtr hwnd)
    {
        if (hwnd == IntPtr.Zero) return;
        var style = GetWindowLongPtr(hwnd, GwlExStyle).ToInt64();
        if ((style & WsExToolWindow) == 0)
        {
            SetWindowLongPtr(hwnd, GwlExStyle, new IntPtr(style | WsExToolWindow));
        }
    }

    public static void ShowWindow(IntPtr hwnd, bool show)
    {
        if (hwnd != IntPtr.Zero) _ = ShowWindowNative(hwnd, show ? SwShow : SwHide);
    }

    public static void SetTopmost(IntPtr hwnd, bool topmost)
    {
        if (hwnd == IntPtr.Zero) return;
        _ = SetWindowPos(
            hwnd, topmost ? HwndTopmost : HwndNotTopmost, 0, 0, 0, 0,
            SwpNoMove | SwpNoSize | SwpNoActivate);
    }

    public static bool SendCtrlV()
    {
        const ushort virtualKeyControl = 0x11;
        const ushort virtualKeyV = 0x56;
        const uint keyUp = 0x0002;
        var inputs = new Input[4];
        inputs[0].Type = 1;
        inputs[0].Data.Keyboard = new KeyboardInput { VirtualKey = virtualKeyControl };
        inputs[1].Type = 1;
        inputs[1].Data.Keyboard = new KeyboardInput { VirtualKey = virtualKeyV };
        inputs[2].Type = 1;
        inputs[2].Data.Keyboard = new KeyboardInput { VirtualKey = virtualKeyV, Flags = keyUp };
        inputs[3].Type = 1;
        inputs[3].Data.Keyboard = new KeyboardInput { VirtualKey = virtualKeyControl, Flags = keyUp };
        return SendInput((uint)inputs.Length, inputs, Marshal.SizeOf<Input>()) == inputs.Length;
    }

    /// <summary>
    /// True when the window's process runs at a strictly higher integrity level
    /// (UIPI would block injected input). Uninspectable targets are treated as higher.
    /// </summary>
    public static bool IsTargetElevatedAboveCurrent(IntPtr hwnd)
    {
        if (hwnd == IntPtr.Zero) return false;
        _ = GetWindowThreadProcessId(hwnd, out var processId);
        if (processId == 0) return false;
        if (!TryGetIntegrityRid(GetCurrentProcess(), out var ownRid)) return false;
        var process = OpenProcess(0x1000, false, processId);
        if (process == IntPtr.Zero) return true;
        try
        {
            return !TryGetIntegrityRid(process, out var targetRid) || targetRid > ownRid;
        }
        finally
        {
            _ = CloseHandle(process);
        }
    }

    public static IntPtr InstallSubclass(IntPtr hwnd, WndProcDelegate handler, out IntPtr previous)
    {
        var hook = Marshal.GetFunctionPointerForDelegate(handler);
        previous = SetWindowLongPtr(hwnd, GwlWndProc, hook);
        return previous;
    }

    public static void RestoreSubclass(IntPtr hwnd, IntPtr previous)
    {
        if (previous != IntPtr.Zero) SetWindowLongPtr(hwnd, GwlWndProc, previous);
    }

    public static IntPtr CallPrevious(IntPtr previous, IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam) =>
        previous == IntPtr.Zero ? IntPtr.Zero : CallWindowProcW(previous, hwnd, message, wParam, lParam);

    private static bool TryGetIntegrityRid(IntPtr process, out int rid)
    {
        rid = 0;
        if (!OpenProcessToken(process, 0x0008, out var token)) return false;
        try
        {
            _ = GetTokenInformation(token, 25, IntPtr.Zero, 0, out var needed);
            if (needed <= 0) return false;
            var buffer = Marshal.AllocHGlobal(needed);
            try
            {
                if (!GetTokenInformation(token, 25, buffer, needed, out _)) return false;
                var sid = Marshal.ReadIntPtr(buffer);
                if (sid == IntPtr.Zero) return false;
                var count = Marshal.ReadByte(GetSidSubAuthorityCount(sid));
                if (count == 0) return false;
                rid = Marshal.ReadInt32(GetSidSubAuthority(sid, (uint)(count - 1)));
                return true;
            }
            finally
            {
                Marshal.FreeHGlobal(buffer);
            }
        }
        finally
        {
            _ = CloseHandle(token);
        }
    }

    private static IntPtr GetWindowLongPtr(IntPtr hwnd, int index) =>
        IntPtr.Size == 8
            ? GetWindowLongPtr64(hwnd, index)
            : new IntPtr(GetWindowLong32(hwnd, index));

    private static IntPtr SetWindowLongPtr(IntPtr hwnd, int index, IntPtr value) =>
        IntPtr.Size == 8
            ? SetWindowLongPtr64(hwnd, index, value)
            : new IntPtr(SetWindowLong32(hwnd, index, value.ToInt32()));
}
