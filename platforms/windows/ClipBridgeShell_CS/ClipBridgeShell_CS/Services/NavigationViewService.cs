using System.Diagnostics.CodeAnalysis;

using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Helpers;
using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Xaml.Controls;

namespace ClipBridgeShell_CS.Services;

public class NavigationViewService : INavigationViewService
{
    private readonly INavigationService _navigationService;

    private readonly IPageService _pageService;

    private NavigationView? _navigationView;

    public IList<object>? MenuItems => _navigationView?.MenuItems;

    public object? SettingsItem => _navigationView?.SettingsItem;

    public event Action<object>? SelectionRequested;

    // 页面构建（首次可达 90-180 ms）不能占用 ItemInvoked 的 UI 线程：
    // 先把选中项交给 VM 让选择指示器动画立刻开始，导航放到下一轮 Low 优先级任务。
    private string? _pendingNavigationKey;

    public NavigationViewService(INavigationService navigationService, IPageService pageService)
    {
        _navigationService = navigationService;
        _pageService = pageService;
    }

    [MemberNotNull(nameof(_navigationView))]
    public void Initialize(NavigationView navigationView)
    {
        _navigationView = navigationView;
        _navigationView.BackRequested += OnBackRequested;
        _navigationView.ItemInvoked += OnItemInvoked;
    }

    public void UnregisterEvents()
    {
        if (_navigationView != null)
        {
            _navigationView.BackRequested -= OnBackRequested;
            _navigationView.ItemInvoked -= OnItemInvoked;
        }
    }

    public NavigationViewItem? GetSelectedItem(Type pageType)
    {
        if (_navigationView != null)
        {
            return GetSelectedItem(_navigationView.MenuItems, pageType) ?? GetSelectedItem(_navigationView.FooterMenuItems, pageType);
        }

        return null;
    }

    private void OnBackRequested(NavigationView sender, NavigationViewBackRequestedEventArgs args) => _navigationService.GoBack();

    private void OnItemInvoked(NavigationView sender, NavigationViewItemInvokedEventArgs args)
    {
        string? pageKey;
        object? selectionItem;
        if (args.IsSettingsInvoked)
        {
            pageKey = typeof(SettingsViewModel).FullName!;
            selectionItem = _navigationView?.SettingsItem;
        }
        else
        {
            var invokedItem = args.InvokedItemContainer as NavigationViewItem;
            pageKey = invokedItem?.GetValue(NavigationHelper.NavigateToProperty) as string;
            selectionItem = invokedItem;
        }

        if (pageKey is null)
        {
            return;
        }

        // 1) 先更新选中项：NavigationView 的选择指示器动画在当前帧就开始，
        //    不会被后面的页面膨胀/布局占住 UI 线程而跳过。
        if (selectionItem is not null)
        {
            SelectionRequested?.Invoke(selectionItem);
        }

        // 2) 页面构建推迟到下一轮 UI 任务；快速连点时只保留最后一次。
        _pendingNavigationKey = pageKey;
        var dispatcher = sender.DispatcherQueue;
        if (dispatcher is null)
        {
            NavigateIfLatest(pageKey);
            return;
        }

        dispatcher.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () => NavigateIfLatest(pageKey));
    }

    private void NavigateIfLatest(string pageKey)
    {
        if (!string.Equals(_pendingNavigationKey, pageKey, StringComparison.Ordinal))
        {
            return;
        }

        _pendingNavigationKey = null;
        _navigationService.NavigateTo(pageKey);
    }

    private NavigationViewItem? GetSelectedItem(IEnumerable<object> menuItems, Type pageType)
    {
        foreach (var item in menuItems.OfType<NavigationViewItem>())
        {
            if (IsMenuItemForPageType(item, pageType))
            {
                return item;
            }

            var selectedChild = GetSelectedItem(item.MenuItems, pageType);
            if (selectedChild != null)
            {
                return selectedChild;
            }
        }

        return null;
    }

    private bool IsMenuItemForPageType(NavigationViewItem menuItem, Type sourcePageType)
    {
        if (menuItem.GetValue(NavigationHelper.NavigateToProperty) is string pageKey)
        {
            return _pageService.GetPageType(pageKey) == sourcePageType;
        }

        return false;
    }
}
