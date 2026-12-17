using System.Diagnostics;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Native Win32 tray notification icon and popup menu for the main window. Uses its
/// own <c>SetWindowSubclass</c> id (<c>0x43425452</c>, "CBTR") so it never collides
/// with the power-signal subclass ("CBPW") or the clipboard WndProc hook; the icon
/// is re-added after Explorer restarts via the registered <c>TaskbarCreated</c> message.
/// </summary>
public sealed class TrayService : IDisposable
{
    private const uint IconId = 1;
    private const nuint SubclassId = 0x43425452; // "CBTR"
    private const uint MenuOpen = 1;
    private const uint MenuQuickPaste = 2;
    private const uint MenuStatus = 3;
    private const uint MenuToggleCapture = 4;
    private const uint MenuSettings = 5;
    private const uint MenuExit = 6;

    private readonly Win32TrayInterop.SubclassProc _subclassProc;
    private IntPtr _hwnd;
    private IntPtr _icon;
    private uint _taskbarCreatedMessage;
    private string _statusSummary = "Core Unknown";
    private bool _captureEnabled = true;
    private int _attached;
    private int _actionsDisabled;
    private int _disposed;

    public TrayService()
    {
        _subclassProc = OnWindowMessage;
    }

    public event EventHandler? OpenMainWindowRequested;
    public event EventHandler? QuickPasteRequested;
    public event EventHandler? ToggleCaptureRequested;
    public event EventHandler? OpenSettingsRequested;
    public event EventHandler? ExitRequested;

    public bool IsAttached => Volatile.Read(ref _attached) != 0;

    public void Attach(IntPtr hwnd, string? iconPath = null)
    {
        if (hwnd == IntPtr.Zero || Volatile.Read(ref _disposed) != 0) return;
        if (Interlocked.Exchange(ref _attached, 1) != 0) return;
        _hwnd = hwnd;
        _taskbarCreatedMessage = Win32TrayInterop.RegisterWindowMessageW("TaskbarCreated");
        if (!Win32TrayInterop.SetWindowSubclass(hwnd, _subclassProc, SubclassId, 0))
        {
            _hwnd = IntPtr.Zero;
            Volatile.Write(ref _attached, 0);
            Debug.WriteLine("TrayService: SetWindowSubclass failed.");
            return;
        }

        var path = string.IsNullOrWhiteSpace(iconPath)
            ? Path.Combine(AppContext.BaseDirectory, "Assets", "WindowIcon.ico")
            : iconPath;
        _icon = Win32TrayInterop.LoadImageW(
            IntPtr.Zero,
            path,
            Win32TrayInterop.IMAGE_ICON,
            0,
            0,
            Win32TrayInterop.LR_LOADFROMFILE | Win32TrayInterop.LR_DEFAULTSIZE);
        if (!TryAddIcon())
        {
            Debug.WriteLine("TrayService: Shell_NotifyIconW(NIM_ADD) failed.");
        }
    }

    /// <summary>Updates the tooltip and the state shown by the on-demand popup menu.</summary>
    public void UpdateTooltipAndState(string statusSummary, bool captureEnabled)
    {
        _statusSummary = string.IsNullOrWhiteSpace(statusSummary) ? "Core Unknown" : statusSummary.Trim();
        _captureEnabled = captureEnabled;
        if (Volatile.Read(ref _attached) == 0 || _hwnd == IntPtr.Zero) return;
        var data = Win32TrayInterop.NOTIFYICONDATAW.Create(_hwnd, IconId, Win32TrayInterop.NIF_TIP);
        data.szTip = Truncate(TooltipText(), 127);
        _ = Win32TrayInterop.Shell_NotifyIconW(Win32TrayInterop.NIM_MODIFY, ref data);
    }

    /// <summary>Non-blocking notification balloon (for the first Close-to-tray hint).</summary>
    public void ShowBalloonHint(string title, string message)
    {
        if (Volatile.Read(ref _attached) == 0 || _hwnd == IntPtr.Zero) return;
        var data = Win32TrayInterop.NOTIFYICONDATAW.Create(_hwnd, IconId, Win32TrayInterop.NIF_INFO);
        data.szInfoTitle = Truncate(string.IsNullOrWhiteSpace(title) ? "ClipBridge" : title, 63);
        data.szInfo = Truncate(message ?? string.Empty, 255);
        data.dwInfoFlags = Win32TrayInterop.NIIF_INFO;
        _ = Win32TrayInterop.Shell_NotifyIconW(Win32TrayInterop.NIM_MODIFY, ref data);
    }

    /// <summary>Freezes all menu-driven business actions at the start of the exit sequence.</summary>
    public void DisableActions() => Interlocked.Exchange(ref _actionsDisabled, 1);

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0) return;
        Interlocked.Exchange(ref _actionsDisabled, 1);
        var hwnd = _hwnd;
        _hwnd = IntPtr.Zero;
        if (hwnd != IntPtr.Zero)
        {
            var data = Win32TrayInterop.NOTIFYICONDATAW.Create(hwnd, IconId, 0);
            _ = Win32TrayInterop.Shell_NotifyIconW(Win32TrayInterop.NIM_DELETE, ref data);
            _ = Win32TrayInterop.RemoveWindowSubclass(hwnd, _subclassProc, SubclassId);
        }

        var icon = _icon;
        _icon = IntPtr.Zero;
        if (icon != IntPtr.Zero)
        {
            _ = Win32TrayInterop.DestroyIcon(icon);
        }

        Volatile.Write(ref _attached, 0);
        GC.SuppressFinalize(this);
    }

    private IntPtr OnWindowMessage(
        IntPtr hwnd,
        uint message,
        IntPtr wParam,
        IntPtr lParam,
        nuint subclassId,
        nuint refData)
    {
        if (message == Win32TrayInterop.TrayCallbackMessage)
        {
            var mouseMessage = (uint)lParam.ToInt64();
            if (mouseMessage is Win32TrayInterop.WM_LBUTTONUP or Win32TrayInterop.WM_LBUTTONDBLCLK)
            {
                Raise(OpenMainWindowRequested);
            }
            else if (mouseMessage is Win32TrayInterop.WM_RBUTTONUP or Win32TrayInterop.WM_CONTEXTMENU)
            {
                ShowContextMenu();
            }

            return IntPtr.Zero;
        }

        if (_taskbarCreatedMessage != 0
            && message == _taskbarCreatedMessage
            && Volatile.Read(ref _disposed) == 0
            && Volatile.Read(ref _attached) != 0)
        {
            // Explorer restarted: the old icon is gone, so re-add it with the current state.
            _ = TryAddIcon();
        }

        return Win32TrayInterop.DefSubclassProc(hwnd, message, wParam, lParam);
    }

    private void Raise(EventHandler? handler)
    {
        if (Volatile.Read(ref _actionsDisabled) != 0) return;
        try
        {
            handler?.Invoke(this, EventArgs.Empty);
        }
        catch (Exception)
        {
            // A subscriber failure must not break the tray message loop.
        }
    }

    private void ShowContextMenu()
    {
        if (Volatile.Read(ref _actionsDisabled) != 0 || _hwnd == IntPtr.Zero) return;
        var menu = Win32TrayInterop.CreatePopupMenu();
        if (menu == IntPtr.Zero) return;
        try
        {
            Append(menu, MenuOpen, "打开 ClipBridge");
            Append(menu, MenuQuickPaste, "呼出 QuickPaste (Alt+V)");
            var status = $"{_statusSummary} · 采集: {(_captureEnabled ? "已开启" : "已暂停")}";
            _ = Win32TrayInterop.AppendMenuW(
                menu,
                Win32TrayInterop.MF_STRING | Win32TrayInterop.MF_GRAYED | Win32TrayInterop.MF_DISABLED,
                (nuint)MenuStatus,
                "状态: " + status);
            Append(menu, MenuToggleCapture, _captureEnabled ? "暂停剪贴板采集" : "恢复剪贴板采集");
            Append(menu, MenuSettings, "设置");
            _ = Win32TrayInterop.AppendMenuW(menu, Win32TrayInterop.MF_SEPARATOR, 0, null);
            Append(menu, MenuExit, "退出 ClipBridge");

            _ = Win32TrayInterop.GetCursorPos(out var point);
            _ = Win32TrayInterop.SetForegroundWindow(_hwnd);
            var command = Win32TrayInterop.TrackPopupMenuEx(
                menu,
                Win32TrayInterop.TPM_RIGHTBUTTON
                    | Win32TrayInterop.TPM_BOTTOMALIGN
                    | Win32TrayInterop.TPM_RETURNCMD,
                point.X,
                point.Y,
                _hwnd,
                IntPtr.Zero);
            _ = Win32TrayInterop.PostMessageW(_hwnd, Win32TrayInterop.WM_NULL, IntPtr.Zero, IntPtr.Zero);
            if (command == 0 || Volatile.Read(ref _actionsDisabled) != 0) return;
            switch (command)
            {
                case MenuOpen:
                    Raise(OpenMainWindowRequested);
                    break;
                case MenuQuickPaste:
                    Raise(QuickPasteRequested);
                    break;
                case MenuToggleCapture:
                    Raise(ToggleCaptureRequested);
                    break;
                case MenuSettings:
                    Raise(OpenSettingsRequested);
                    break;
                case MenuExit:
                    Raise(ExitRequested);
                    break;
            }
        }
        finally
        {
            _ = Win32TrayInterop.DestroyMenu(menu);
        }
    }

    private static void Append(IntPtr menu, uint commandId, string text) =>
        _ = Win32TrayInterop.AppendMenuW(
            menu,
            Win32TrayInterop.MF_STRING,
            (nuint)commandId,
            text);

    private bool TryAddIcon()
    {
        if (_hwnd == IntPtr.Zero) return false;
        var flags = Win32TrayInterop.NIF_MESSAGE | Win32TrayInterop.NIF_TIP;
        if (_icon != IntPtr.Zero)
        {
            flags |= Win32TrayInterop.NIF_ICON;
        }

        var data = Win32TrayInterop.NOTIFYICONDATAW.Create(_hwnd, IconId, flags);
        data.uCallbackMessage = Win32TrayInterop.TrayCallbackMessage;
        data.hIcon = _icon;
        data.szTip = Truncate(TooltipText(), 127);
        return Win32TrayInterop.Shell_NotifyIconW(Win32TrayInterop.NIM_ADD, ref data);
    }

    private string TooltipText() =>
        $"ClipBridge — {_statusSummary} · 采集: {(_captureEnabled ? "已开启" : "已暂停")}";

    private static string Truncate(string value, int maxLength) =>
        value.Length <= maxLength ? value : value[..maxLength];
}
