using System.Diagnostics;
using ClipBridgeShell_CS.Core.Models.Events;
using ClipBridgeShell_CS.Helpers;
using ClipBridgeShell_CS.ViewModels;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Navigation;
using WinUI3Localizer;

namespace ClipBridgeShell_CS.Views;

public sealed partial class HistoryPage : Page
{
    public HistoryViewModel ViewModel
    {
        get;
    }

    private ItemMetaPayload? _contextMenuItem;
    private MenuFlyout? _historyItemContextMenu;
    private bool _detached; // 防止 OnNavigatedFrom 与 Unloaded 重复释放
    private readonly HistoryRowStateTracker _rowStateTracker = new();

    public HistoryPage()
    {
        ViewModel = App.GetService<HistoryViewModel>();
        InitializeComponent();
        InitHistoryItemContextMenu();
        Loaded += OnPageLoaded;
        Unloaded += OnPageUnloaded;
    }

    private void InitHistoryItemContextMenu()
    {
        _historyItemContextMenu = (MenuFlyout)Resources["HistoryItemMenu"];
        _historyItemContextMenu.Opening += HistoryItemMenu_Opening;

        var loc = WinUI3Localizer.Localizer.Get();
        var deleteLocal = loc.GetLocalizedString("Main_ContextMenu_DeleteLocal");
        if (string.IsNullOrEmpty(deleteLocal) || deleteLocal == "Main_ContextMenu_DeleteLocal") deleteLocal = "Local delete";
        var deleteGlobal = loc.GetLocalizedString("Main_ContextMenu_GlobalDelete");
        if (string.IsNullOrEmpty(deleteGlobal) || deleteGlobal == "Main_ContextMenu_GlobalDelete") deleteGlobal = "Global delete";

        var itemDelete = new MenuFlyoutItem { Text = deleteLocal };
        itemDelete.Click += HistoryItemContextMenuDeleteClick;
        _historyItemContextMenu.Items.Add(itemDelete);

        var itemGlobalDelete = new MenuFlyoutItem { Text = deleteGlobal };
        itemGlobalDelete.Click += HistoryItemContextMenuGlobalDeleteClick;
        _historyItemContextMenu.Items.Add(itemGlobalDelete);
    }

    private void HistoryItemMenu_Opening(object? sender, object e)
    {
        if (sender is MenuFlyout flyout && flyout.Target is FrameworkElement target)
            _contextMenuItem = target.DataContext as ItemMetaPayload;
    }

    private void OnPageLoaded(object sender, RoutedEventArgs e)
    {
        ViewModel.PropertyChanged += OnViewModelPropertyChanged;
        ActualThemeChanged += OnActualThemeChanged;
        UpdateRowStates(_rowStateTracker.Reset(ViewModel.LockedItemId, ViewModel.SelectedItemId));
    }

    private void OnPageUnloaded(object sender, RoutedEventArgs e)
    {
        DetachViewModel();
    }

    protected override void OnNavigatedFrom(NavigationEventArgs e)
    {
        base.OnNavigatedFrom(e);
        DetachViewModel();
    }

    /// <summary>
    /// 页面离开后释放 HistoryViewModel（Transient），取消它对 Store / 剪贴板 / MainViewModel 的事件订阅。
    /// </summary>
    private void DetachViewModel()
    {
        if (_detached) return;
        _detached = true;

        ViewModel.PropertyChanged -= OnViewModelPropertyChanged;
        ActualThemeChanged -= OnActualThemeChanged;
        ViewModel.Dispose();
    }

    private void OnViewModelPropertyChanged(object? sender, System.ComponentModel.PropertyChangedEventArgs e)
    {
        if (!DispatcherQueue.HasThreadAccess)
        {
            DispatcherQueue.TryEnqueue(() => OnViewModelPropertyChanged(sender, e));
            return;
        }

        if (_detached) return;
        if (e.PropertyName == nameof(ViewModel.IsToastOpen))
        {
            if (ViewModel.IsToastOpen)
                ShowCopyToast();
            else
                HideCopyToast();
        }
        else if (e.PropertyName == nameof(ViewModel.LockedItemId))
        {
            UpdateRowStates(_rowStateTracker.UpdateLockedItemId(ViewModel.LockedItemId));
        }
        else if (e.PropertyName == nameof(ViewModel.SelectedItemId))
        {
            UpdateRowStates(_rowStateTracker.UpdateSelectedItemId(ViewModel.SelectedItemId));
        }
    }

    private async void LockButton_Click(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement fe && fe.DataContext is ItemMetaPayload item)
            await ViewModel.ToggleLockItemAsync(item);
    }

    /// <summary>
    /// ListView recycles containers while scrolling, so a row that was realized after the
    /// lock/selection change must be brought up to date here (phase 0 runs after the data
    /// template has been applied).
    /// </summary>
    private void HistoryList_ContainerContentChanging(ListViewBase sender, ContainerContentChangingEventArgs args)
    {
        if (args.InRecycleQueue || args.Phase != 0) return;
        if (args.ItemContainer is ListViewItem container && args.Item is ItemMetaPayload item)
            ApplyRowState(container, item);
    }

    private void OnActualThemeChanged(FrameworkElement sender, object args)
    {
        // Realized rows hold imperative brushes, so refresh just the viewport after a theme swap.
        foreach (var container in EnumerateRealizedContainers())
        {
            if (container.Content is ItemMetaPayload item)
                ApplyRowState(container, item);
        }
    }

    /// <summary>
    /// Refreshes at most the old/new highlighted rows. Containers that are not realized are
    /// handled by <see cref="HistoryList_ContainerContentChanging"/> when they scroll into view.
    /// </summary>
    private void UpdateRowStates(IReadOnlyList<string> itemIds)
    {
        if (itemIds.Count == 0) return;

        var pending = 0;
        for (var i = 0; i < itemIds.Count; i++)
        {
            if (!string.IsNullOrEmpty(itemIds[i])) pending++;
        }
        if (pending == 0) return;

        foreach (var container in EnumerateRealizedContainers())
        {
            if (container.Content is not ItemMetaPayload item || string.IsNullOrEmpty(item.ItemId))
                continue;
            if (!Contains(itemIds, item.ItemId)) continue;

            ApplyRowState(container, item);
            if (--pending == 0) return;
        }
    }

    private static bool Contains(IReadOnlyList<string> itemIds, string itemId)
    {
        for (var i = 0; i < itemIds.Count; i++)
        {
            if (string.Equals(itemIds[i], itemId, StringComparison.Ordinal)) return true;
        }
        return false;
    }

    private IEnumerable<ListViewItem> EnumerateRealizedContainers()
    {
        if (HistoryList?.ItemsPanelRoot is not Panel panel) yield break;

        // Only the viewport/cache is realized; never walk the whole loaded history collection.
        var count = VisualTreeHelper.GetChildrenCount(panel);
        for (var i = 0; i < count; i++)
        {
            if (VisualTreeHelper.GetChild(panel, i) is ListViewItem container)
                yield return container;
        }
    }

    private void ApplyRowState(ListViewItem container, ItemMetaPayload item)
    {
        if (FindVisualChildByName<FontIcon>(container, "HistoryItemLockIcon") is FontIcon icon)
        {
            var isLocked = ViewModel.IsItemLocked(item.ItemId);
            icon.Glyph = isLocked ? "\uE72E" : "\uE785";
            icon.Foreground = isLocked
                ? new SolidColorBrush(Microsoft.UI.Colors.Orange)
                : (Brush)Application.Current.Resources["TextFillColorPrimaryBrush"];
        }

        if (FindVisualChildByName<Border>(container, "HistoryRowBorder") is not Border rowBorder)
            return;

        var selectedBrush = GetCardSelectedBorderBrush();
        var defaultBrush = (Brush)Application.Current.Resources["CardStrokeColorDefaultBrush"];
        var isSelected = ViewModel.IsItemSelected(item.ItemId);
        rowBorder.BorderThickness = isSelected ? new Thickness(2) : new Thickness(1);
        rowBorder.BorderBrush = isSelected && selectedBrush != null ? selectedBrush : defaultBrush;
    }

    /// <summary>Searches one row container only (bounded), never the loaded collection.</summary>
    private static T? FindVisualChildByName<T>(DependencyObject parent, string name) where T : DependencyObject
    {
        var count = VisualTreeHelper.GetChildrenCount(parent);
        for (var i = 0; i < count; i++)
        {
            var child = VisualTreeHelper.GetChild(parent, i);
            if (child is T typed && child is FrameworkElement fe && string.Equals(fe.Name, name, StringComparison.Ordinal))
                return typed;
            var found = FindVisualChildByName<T>(child, name);
            if (found != null) return found;
        }
        return null;
    }

    private Brush? GetCardSelectedBorderBrush()
    {
        var themeDicts = Resources.ThemeDictionaries;
        var currentTheme = ActualTheme == ElementTheme.Light ? "Light" : "Dark";
        if (themeDicts != null && themeDicts.TryGetValue(currentTheme, out var themeDict) && themeDict is ResourceDictionary dict
            && dict.TryGetValue("CardSelectedBorderBrush", out var resource) && resource is Brush brush)
            return brush;
        return null;
    }

    private void ShowCopyToast()
    {
        if (CopyToast == null) return;

        CopyToastIcon.Glyph = ViewModel.IsToastSuccess ? "\uE73E" : "\uEA39";
        CopyToastIcon.Foreground = ViewModel.IsToastSuccess
            ? new SolidColorBrush(Microsoft.UI.Colors.LimeGreen)
            : new SolidColorBrush(Microsoft.UI.Colors.OrangeRed);

        CopyToast.Opacity = 1;
        CopyToast.Translation = new System.Numerics.Vector3(0, 0, 32);
    }

    private void HideCopyToast()
    {
        if (CopyToast == null) return;
        CopyToast.Opacity = 0;
        CopyToast.Translation = new System.Numerics.Vector3(0, 12, 32);
    }

    private async void CopyButton_Click(object sender, RoutedEventArgs e)
    {
        var fe = sender as FrameworkElement;
        if (fe?.DataContext is not ItemMetaPayload meta) return;

        await ViewModel.CopyCommand.ExecuteAsync(meta);
    }

    private async void HistoryItemContextMenuDeleteClick(object sender, RoutedEventArgs e)
    {
        var item = _contextMenuItem;
        _contextMenuItem = null;
        if (item != null)
            await ViewModel.DeleteItemAsync(item);
    }

    private async void HistoryItemContextMenuGlobalDeleteClick(object sender, RoutedEventArgs e)
    {
        var item = _contextMenuItem;
        _contextMenuItem = null;
        if (item != null)
            await ViewModel.GlobalDeleteItemAsync(item);
    }
}
