using Microsoft.UI.Xaml.Controls;

namespace ClipBridgeShell_CS.Contracts.Services;

public interface INavigationViewService
{
    IList<object>? MenuItems
    {
        get;
    }

    object? SettingsItem
    {
        get;
    }

    void Initialize(NavigationView navigationView);

    void UnregisterEvents();

    /// <summary>
    /// 导航项被点击时先广播选中项（NavigationView 立即开始选择指示器动画），
    /// 页面跳转则推迟到下一轮 UI 任务（见 NavigationViewService.OnItemInvoked）。
    /// </summary>
    event Action<object>? SelectionRequested;

    NavigationViewItem? GetSelectedItem(Type pageType);
}
