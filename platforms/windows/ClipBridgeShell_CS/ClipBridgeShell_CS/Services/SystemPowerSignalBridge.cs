using System.Diagnostics;
using System.Runtime.InteropServices;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Subclasses the main Shell window via <c>comctl32!SetWindowSubclass</c> to
/// observe <c>WM_POWERBROADCAST</c> suspend/resume notifications and forward
/// them to <see cref="CoreLifecycleHost.OnHostSignal"/> without blocking UI messages.
/// </summary>
public sealed class SystemPowerSignalBridge : IDisposable
{
    private const uint WmPowerBroadcast = 0x0218;
    private const nint PbtApmSuspend = 0x0004;
    private const nint PbtApmResumeSuspend = 0x0007;
    private const nint PbtApmResumeAutomatic = 0x0012;
    private const nuint SubclassId = 0x43425057; // "CBPW"

    private readonly CoreLifecycleHost _host;
    private readonly SubclassProc _subclassProc;
    private IntPtr _hwnd;
    private int _attached;
    private int _disposed;

    public SystemPowerSignalBridge(CoreLifecycleHost host)
    {
        _host = host ?? throw new ArgumentNullException(nameof(host));
        _subclassProc = OnWindowMessage;
    }

    public bool IsAttached => Volatile.Read(ref _attached) != 0;

    public void Attach(IntPtr hwnd)
    {
        if (hwnd == IntPtr.Zero || Volatile.Read(ref _disposed) != 0)
        {
            return;
        }

        if (Interlocked.CompareExchange(ref _attached, 1, 0) != 0)
        {
            return;
        }

        _hwnd = hwnd;
        if (!SetWindowSubclass(hwnd, _subclassProc, SubclassId, 0))
        {
            _hwnd = IntPtr.Zero;
            Volatile.Write(ref _attached, 0);
            Debug.WriteLine("SystemPowerSignalBridge: SetWindowSubclass failed.");
        }
    }

    public void Detach()
    {
        if (Interlocked.Exchange(ref _attached, 0) == 0)
        {
            return;
        }

        var hwnd = Interlocked.Exchange(ref _hwnd, IntPtr.Zero);
        if (hwnd != IntPtr.Zero)
        {
            _ = RemoveWindowSubclass(hwnd, _subclassProc, SubclassId);
        }
    }

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0)
        {
            return;
        }

        Detach();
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
        if (message == WmPowerBroadcast)
        {
            var eventType = wParam.ToInt64();
            if (eventType == PbtApmSuspend)
            {
                DispatchSignal(NativeCore.HostSignal.SystemSleep);
            }
            else if (eventType is PbtApmResumeAutomatic or PbtApmResumeSuspend)
            {
                DispatchSignal(NativeCore.HostSignal.SystemWake);
            }
        }

        return DefSubclassProc(hwnd, message, wParam, lParam);
    }

    private void DispatchSignal(NativeCore.HostSignal signal)
    {
        if (_host.State != CoreState.Ready)
        {
            return;
        }

        try
        {
            _host.OnHostSignal(signal);
        }
        catch (Exception error)
        {
            Debug.WriteLine($"SystemPowerSignalBridge: OnHostSignal({signal}) failed ({error.GetType().Name}).");
        }
    }

    private delegate IntPtr SubclassProc(
        IntPtr hwnd,
        uint message,
        IntPtr wParam,
        IntPtr lParam,
        nuint subclassId,
        nuint refData);

    [DllImport("comctl32.dll", SetLastError = true)]
    private static extern bool SetWindowSubclass(
        IntPtr hWnd,
        SubclassProc pfnSubclass,
        nuint uIdSubclass,
        nuint dwRefData);

    [DllImport("comctl32.dll", SetLastError = true)]
    private static extern bool RemoveWindowSubclass(
        IntPtr hWnd,
        SubclassProc pfnSubclass,
        nuint uIdSubclass);

    [DllImport("comctl32.dll")]
    private static extern IntPtr DefSubclassProc(
        IntPtr hWnd,
        uint uMsg,
        IntPtr wParam,
        IntPtr lParam);
}
