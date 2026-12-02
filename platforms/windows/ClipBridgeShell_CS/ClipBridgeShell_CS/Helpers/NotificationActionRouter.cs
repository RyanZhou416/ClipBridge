using System;
using System.Diagnostics;

using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Models.Notifications;
using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Dispatching;

namespace ClipBridgeShell_CS.Helpers;

/// <summary>
/// 应用通知激活的**唯一分发点**：把 <c>AppNotificationActivatedEventArgs.Argument</c>
/// 里的 <c>action</c> 映射成一次页面导航。
///
/// <para>两条激活路径都必须走这里，否则“点通知”和“点通知按钮”的行为会分叉：</para>
/// <list type="number">
///   <item>应用**未运行**时冷启动：<c>AppNotificationActivationHandler.HandleInternalAsync</c>；</item>
///   <item>应用**已在运行**：<c>AppNotificationService.OnNotificationInvoked</c>（NotificationInvoked 事件）。</item>
/// </list>
///
/// <para>未知/缺失的 action 一律“什么都不做”，绝不弹对话框 —— 通知只是入口，
/// 用户不点也不该被打断。</para>
/// </summary>
public static class NotificationActionRouter
{
    /// <summary>
    /// 纯映射：<c>action</c> → 目标页的 ViewModel 全名（<c>INavigationService.NavigateTo</c> 的键）。
    /// 未知 action / 空参数返回 <c>null</c>。抽成纯函数是为了能在 MSTest 里断言。
    /// </summary>
    public static string? ResolveTargetPage(string? argument)
    {
        var action = NetworkNotificationPayload.TryParseAction(argument);
        if (action is null)
        {
            return null;
        }

        if (string.Equals(action, NotificationActions.Settings, StringComparison.OrdinalIgnoreCase))
        {
            return typeof(SettingsViewModel).FullName;
        }

        return null;
    }

    /// <summary>
    /// 按通知参数导航。返回 <c>true</c> 表示识别出目标页并已排队导航。
    ///
    /// <para>导航必须排队到 UI 线程（低优先级）：冷启动时 UI（<c>App.MainWindow</c> /
    /// ShellPage）可能还没建好，直接 <c>NavigateTo</c> 会丢掉这次跳转。</para>
    /// </summary>
    public static bool TryNavigate(string? argument, INavigationService navigationService)
    {
        ArgumentNullException.ThrowIfNull(navigationService);

        var targetPage = ResolveTargetPage(argument);
        if (string.IsNullOrEmpty(targetPage))
        {
            return false;
        }

        var dispatcher = App.MainWindow?.DispatcherQueue;
        if (dispatcher is null)
        {
            Debug.WriteLine($"[NotificationAction] no window; cannot navigate for argument '{argument}'");
            return false;
        }

        var queue = dispatcher.TryEnqueue(DispatcherQueuePriority.Low, () =>
        {
            try
            {
                navigationService.NavigateTo(targetPage);
            }
            catch (Exception ex)
            {
                Debug.WriteLine($"[NotificationAction] NavigateTo('{targetPage}') failed: {ex.Message}");
            }
        });

        if (!queue)
        {
            Debug.WriteLine($"[NotificationAction] dispatcher rejected navigation for '{targetPage}'");
        }

        return queue;
    }
}
