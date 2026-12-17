using System.Diagnostics;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.ViewModels;
using ClipBridgeShell_CS.Views;

using Microsoft.UI.Dispatching;

using Windows.Graphics;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Services;

// Owns the pre-created hidden QuickPaste window, the global hotkey, foreground
// capture/restore, DPI-aware anchor placement and the auto-paste safety decision.
public sealed class QuickPasteCoordinator : IDisposable
{
    private const int HotkeyId = 0x5142;
    private const double BaseWidth = 420;
    private const double BaseHeight = 520;
    private const int AnchorOffsetX = 12;
    private const int AnchorOffsetY = 18;

    private readonly CoreLifecycleHost _host;
    private readonly ClipboardAdapter _adapter;
    private readonly QuickPasteViewModel _viewModel;
    private readonly LocalSettingsService _settings;

    private DispatcherQueue? _dispatcher;
    private QuickPasteWindow? _window;
    private IntPtr _windowHwnd;
    private IntPtr _previousWndProc;
    private Win32QuickPasteInterop.WndProcDelegate? _wndProc;
    private IntPtr _previousForeground;
    private bool _targetElevated;
    private bool _hotkeyRegistered;
    private bool _visible;
    private int _initialized;
    private int _disposed;
    private string? _lastNotice;

    public QuickPasteCoordinator(
        CoreLifecycleHost host,
        ClipboardAdapter adapter,
        QuickPasteViewModel viewModel,
        LocalSettingsService settings)
    {
        _host = host ?? throw new ArgumentNullException(nameof(host));
        _adapter = adapter ?? throw new ArgumentNullException(nameof(adapter));
        _viewModel = viewModel ?? throw new ArgumentNullException(nameof(viewModel));
        _settings = settings ?? throw new ArgumentNullException(nameof(settings));
    }

    public event EventHandler<string>? Notice;

    public string? LastNotice => _lastNotice;

    public bool IsHotkeyRegistered => _hotkeyRegistered;

    public void Initialize()
    {
        if (Interlocked.Exchange(ref _initialized, 1) != 0) return;
        if (Volatile.Read(ref _disposed) != 0) return;
        try
        {
            _dispatcher = DispatcherQueue.GetForCurrentThread();
            _window = new QuickPasteWindow(_viewModel);
            _window.DismissRequested += OnDismissRequested;
            _window.PasteRequested += OnPasteRequested;
            _windowHwnd = WinRT.Interop.WindowNative.GetWindowHandle(_window);
            if (_windowHwnd == IntPtr.Zero) return;
            Win32QuickPasteInterop.ApplyToolWindow(_windowHwnd);
            _window.AppWindow.Hide();
            _wndProc ??= OnHotkeyWindowMessage;
            var previous = Win32QuickPasteInterop.InstallSubclass(_windowHwnd, _wndProc!, out _previousWndProc);
            if (previous == IntPtr.Zero) return;
            RegisterHotkey();
            _settings.Changed += OnSettingsChanged;
        }
        catch (Exception error)
        {
            Debug.WriteLine($"QuickPasteCoordinator: initialize failed ({error.GetType().Name}).");
        }
    }

    public void Toggle()
    {
        if (_window is null || _windowHwnd == IntPtr.Zero) return;
        if (_visible) Hide();
        else Show();
    }

    public void Show()
    {
        if (_window is null || _windowHwnd == IntPtr.Zero || _host.State != CoreState.Ready) return;
        var foreground = Win32QuickPasteInterop.GetForegroundWindow();
        if (foreground == _windowHwnd) foreground = _previousForeground;
        _previousForeground = foreground;
        _targetElevated = Win32QuickPasteInterop.IsTargetElevatedAboveCurrent(foreground);
        var anchor = Win32QuickPasteInterop.TryGetCaretScreenPosition(foreground)
            ?? Win32QuickPasteInterop.GetCursorPosition();
        var monitor = Win32QuickPasteInterop.GetMonitorWorkAreaForPoint(anchor.X, anchor.Y);
        var scale = Math.Clamp(monitor.Dpi / 96.0, 1.0, 4.0);
        var width = (int)Math.Round(BaseWidth * scale);
        var height = (int)Math.Round(BaseHeight * scale);
        var (x, y) = QuickPastePlacement.ComputeClampedPosition(
            anchor.X + AnchorOffsetX, anchor.Y + AnchorOffsetY, width, height,
            monitor.Left, monitor.Top, monitor.Right, monitor.Bottom);
        _viewModel.RefreshRecent();
        _window.AppWindow.MoveAndResize(new RectInt32(x, y, width, height));
        Win32QuickPasteInterop.SetTopmost(_windowHwnd, true);
        _window.AppWindow.Show();
        _window.Activate();
        _visible = true;
        _window.PrepareForShow();
    }

    public void Hide()
    {
        if (!_visible) return;
        _visible = false;
        if (_window is null) return;
        Win32QuickPasteInterop.SetTopmost(_windowHwnd, false);
        _window.AppWindow.Hide();
    }

    // Shared apply path: write clipboard, hide/restore foreground, then decide Ctrl+V.
    public async Task ExecutePasteAsync(NativeCore.HistoryItem item, bool shiftHeld)
    {
        ArgumentNullException.ThrowIfNull(item);
        var target = _previousForeground;
        var targetElevated = _targetElevated;
        var windowWasOpen = _visible;
        var write = await _adapter.ApplyItemToClipboardAsync(item);
        if (!write.Succeeded)
        {
            ShowNotice(write.ErrorMessage ?? "Could not copy to the clipboard.");
            return;
        }

        var restored = false;
        if (windowWasOpen && _visible)
        {
            Hide();
            if (target != IntPtr.Zero && Win32QuickPasteInterop.IsWindow(target))
            {
                _ = Win32QuickPasteInterop.SetForegroundWindow(target);
                restored = Win32QuickPasteInterop.GetForegroundWindow() == target;
            }
        }

        var decision = QuickPastePlacement.EvaluateAutoPaste(
            write.ElapsedMs,
            windowWasOpen && restored,
            targetElevated,
            _settings.Current.QuickPasteAutoPaste,
            shiftHeld);
        if (decision.IsAutoPaste && Win32QuickPasteInterop.SendCtrlV()) return;
        ShowNotice(decision.Notice ?? "Copied to the clipboard. Press Ctrl+V to paste.");
    }

    public void Shutdown()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0) return;
        _settings.Changed -= OnSettingsChanged;
        if (_window is not null)
        {
            _window.DismissRequested -= OnDismissRequested;
            _window.PasteRequested -= OnPasteRequested;
        }

        UnregisterHotkey();
        if (_windowHwnd != IntPtr.Zero)
        {
            Win32QuickPasteInterop.RestoreSubclass(_windowHwnd, _previousWndProc);
            _previousWndProc = IntPtr.Zero;
        }

        _visible = false;
        if (_window is not null)
        {
            try
            {
                _window.Close();
            }
            catch (Exception)
            {
                // Shutdown must stay best effort.
            }

            _window = null;
        }
        _windowHwnd = IntPtr.Zero;
        _viewModel.Dispose();
    }

    public void Dispose() => Shutdown();

    private void OnDismissRequested() => Hide();

    private async void OnPasteRequested(NativeCore.HistoryItem item, bool shiftHeld)
    {
        try
        {
            await ExecutePasteAsync(item, shiftHeld);
        }
        catch (OperationCanceledException)
        {
            // A canceled fetch is not a failure.
        }
        catch (Exception error)
        {
            Debug.WriteLine($"QuickPasteCoordinator: paste failed ({error.GetType().Name}).");
            ShowNotice("Could not paste the selected item.");
        }
    }

    private IntPtr OnHotkeyWindowMessage(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam)
    {
        if (message == Win32QuickPasteInterop.WmHotkey && wParam.ToInt32() == HotkeyId)
        {
            Toggle();
            return IntPtr.Zero;
        }

        return Win32QuickPasteInterop.CallPrevious(_previousWndProc, hwnd, message, wParam, lParam);
    }

    private void OnSettingsChanged(object? sender, HostPreferences preferences)
    {
        if (Volatile.Read(ref _disposed) != 0) return;
        if (_dispatcher is null || _dispatcher.HasThreadAccess) RegisterHotkey();
        else _ = _dispatcher.TryEnqueue(RegisterHotkey);
    }

    private void RegisterHotkey()
    {
        UnregisterHotkey();
        if (_windowHwnd == IntPtr.Zero) return;
        var hotkeyText = _settings.Current.HotkeyToggleQuickPaste;
        if (!QuickPastePlacement.TryParseHotkey(hotkeyText, out var modifiers, out var virtualKey))
        {
            Debug.WriteLine($"QuickPasteCoordinator: invalid hotkey '{hotkeyText}'.");
            return;
        }

        _hotkeyRegistered = Win32QuickPasteInterop.RegisterHotKey(_windowHwnd, HotkeyId, modifiers, virtualKey);
        if (!_hotkeyRegistered)
        {
            Debug.WriteLine($"QuickPasteCoordinator: hotkey '{hotkeyText}' is already in use.");
        }
    }

    private void UnregisterHotkey()
    {
        if (_hotkeyRegistered && _windowHwnd != IntPtr.Zero)
        {
            _ = Win32QuickPasteInterop.UnregisterHotKey(_windowHwnd, HotkeyId);
        }

        _hotkeyRegistered = false;
    }

    private void ShowNotice(string notice)
    {
        _lastNotice = notice;
        _viewModel.ShowNotice(notice);
        try
        {
            Notice?.Invoke(this, notice);
        }
        catch (Exception)
        {
            // Notice subscribers must not break the paste flow.
        }
    }
}
