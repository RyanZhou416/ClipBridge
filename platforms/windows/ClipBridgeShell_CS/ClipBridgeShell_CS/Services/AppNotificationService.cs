using System.Collections.Specialized;
using System.Web;

using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Helpers;

using Microsoft.Windows.AppNotifications;

namespace ClipBridgeShell_CS.Notifications;

/// <summary>
/// 系统应用通知（Toast）服务。
///
/// <para>两条使用路径：</para>
/// <list type="bullet">
///   <item><see cref="Show"/>：由 <c>NetworkNotificationService</c> 在网络自愈事件
///         （<c>NET_UNRECOVERABLE</c> / 恢复）时调用。**不可用时返回 false 而不抛**
///         —— 非打包模式下 <see cref="AppNotificationManager.Register"/> 失败是常态，
///         调用方据此静默降级到应用内 Toast。</item>
///   <item><see cref="OnNotificationInvoked"/>：应用**已运行**时用户点了通知，
///         交给 <see cref="NotificationActionRouter"/> 跳转（不再弹 TODO 对话框）。</item>
/// </list>
/// </summary>
public class AppNotificationService : IAppNotificationService
{
    private readonly INavigationService _navigationService;

    public AppNotificationService(INavigationService navigationService)
    {
        _navigationService = navigationService;
    }

    ~AppNotificationService()
    {
        Unregister();
    }

    public void Initialize()
    {
        try
        {
            AppNotificationManager.Default.NotificationInvoked += OnNotificationInvoked;
            AppNotificationManager.Default.Register();
        }
        catch (Exception ex)
        {
            // 在非打包模式下，如果没有正确设置 AUMID，Register() 会失败。
            // 这不是致命错误：Show() 会返回 false，上层降级到应用内 Toast。
            System.Diagnostics.Debug.WriteLine($"[AppNotificationService] Initialize failed: {ex.Message}");
        }
    }

    public void OnNotificationInvoked(AppNotificationManager sender, AppNotificationActivatedEventArgs args)
    {
        // 应用已在运行：按通知参数跳转（与冷启动路径共用同一分发点）。
        NotificationActionRouter.TryNavigate(args?.Argument, _navigationService);

        App.MainWindow?.DispatcherQueue.TryEnqueue(() => App.MainWindow?.BringToFront());
    }

    public bool Show(string payload)
    {
        if (string.IsNullOrWhiteSpace(payload))
        {
            return false;
        }

        try
        {
            var appNotification = new AppNotification(payload);

            AppNotificationManager.Default.Show(appNotification);

            // Id == 0 表示系统没有真正接受这条通知（未注册/被策略禁用）。
            return appNotification.Id != 0;
        }
        catch (Exception ex)
        {
            // 关键契约：Show 失败必须返回 false，绝不把异常抛给调用方
            // （调用方是事件泵线程上的通知服务，抛出去会打断事件分发）。
            System.Diagnostics.Debug.WriteLine($"[AppNotificationService] Show failed: {ex.Message}");
            return false;
        }
    }

    public NameValueCollection ParseArguments(string arguments)
    {
        return HttpUtility.ParseQueryString(arguments);
    }

    public void Unregister()
    {
        try
        {
            AppNotificationManager.Default.Unregister();
        }
        catch (Exception ex)
        {
            // 进程退出/未注册状态下 Unregister 也会抛；析构路径必须静默。
            System.Diagnostics.Debug.WriteLine($"[AppNotificationService] Unregister failed: {ex.Message}");
        }
    }
}
