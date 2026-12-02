using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Helpers;

using Microsoft.UI.Xaml;
using Microsoft.Windows.AppLifecycle;
using Microsoft.Windows.AppNotifications;

namespace ClipBridgeShell_CS.Activation;

/// <summary>
/// 应用**未运行**时被通知激活（用户点了 Toast 正文或 Toast 按钮）的入口。
///
/// <para>行为：解析 <c>Argument</c> 里的 <c>action</c> → 交给
/// <see cref="NotificationActionRouter"/> 排队导航（<c>action=settings</c> → 设置页）。
/// 无法识别时不弹任何对话框：通知只是入口，静默忽略即可（旧实现的
/// “TODO: Handle notification activations.” 对话框已删除）。</para>
/// </summary>
public class AppNotificationActivationHandler : ActivationHandler<LaunchActivatedEventArgs>
{
    private readonly INavigationService _navigationService;

    public AppNotificationActivationHandler(INavigationService navigationService, IAppNotificationService notificationService)
    {
        _navigationService = navigationService;
        // 保留参数以维持既有 DI 装配（通知服务本身由 App 统一 Initialize）。
        _ = notificationService;
    }

    protected override bool CanHandleInternal(LaunchActivatedEventArgs args)
    {
        return AppInstance.GetCurrent().GetActivatedEventArgs()?.Kind == ExtendedActivationKind.AppNotification;
    }

    protected async override Task HandleInternalAsync(LaunchActivatedEventArgs args)
    {
        var activatedEventArgs = AppInstance.GetCurrent().GetActivatedEventArgs();
        var argument = (activatedEventArgs?.Data as AppNotificationActivatedEventArgs)?.Argument;

        NotificationActionRouter.TryNavigate(argument, _navigationService);

        await Task.CompletedTask;
    }
}
