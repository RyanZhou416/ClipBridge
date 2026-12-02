using System;
using System.Diagnostics;

using Microsoft.UI.Dispatching;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// 应用内 Toast 的统一出口（**非**系统通知）：当系统应用通知不可用
/// （非打包模式 <c>AppNotificationManager.Register()</c> 失败、或 <c>Show()</c> 返回 false）
/// 时，通知类提示降级到界面里已有的 Toast，绝不抛给调用方。
///
/// <para>为什么单独一个服务：产生通知的是后台服务（例如
/// <see cref="NetworkNotificationService"/>，跑在事件泵线程），而 Toast 是 ViewModel 的绑定属性，
/// 必须切回 UI 线程。两端都不该互相知道对方的存在。</para>
/// </summary>
public sealed class InAppToastService
{
    /// <summary>请求显示一条应用内 Toast（message, isSuccess）。订阅方负责真正渲染。</summary>
    public event Action<string, bool>? Requested;

    /// <summary>
    /// 请求显示一条应用内 Toast。返回 <c>true</c> 表示已投递（有订阅方且窗口可用）。
    ///
    /// <para>没有窗口 / 没有订阅方 / 调度失败一律返回 <c>false</c>：调用方在这里只是
    /// “尽力而为的降级”，不能因为界面还没准备好就把异常抛回事件泵。</para>
    /// </summary>
    public bool Show(string message, bool isSuccess)
    {
        if (string.IsNullOrWhiteSpace(message))
        {
            return false;
        }

        var handler = Requested;
        if (handler is null)
        {
            Debug.WriteLine($"[InAppToast] no subscriber; dropped: {message}");
            return false;
        }

        DispatcherQueue? dispatcher;
        try
        {
            dispatcher = App.MainWindow?.DispatcherQueue;
        }
        catch (Exception ex)
        {
            // 窗口正在销毁：WinRT 可能在这里抛。降级路径不允许把异常传出去。
            Debug.WriteLine($"[InAppToast] dispatcher unavailable: {ex.Message}");
            return false;
        }

        if (dispatcher is null)
        {
            Debug.WriteLine($"[InAppToast] no window; dropped: {message}");
            return false;
        }

        if (dispatcher.HasThreadAccess)
        {
            handler(message, isSuccess);
            return true;
        }

        return dispatcher.TryEnqueue(() => handler(message, isSuccess));
    }
}
