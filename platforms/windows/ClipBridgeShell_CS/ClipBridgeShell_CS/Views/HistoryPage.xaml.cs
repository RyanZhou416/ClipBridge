using System.Numerics;

using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;

namespace ClipBridgeShell_CS.Views;

public sealed partial class HistoryPage : Page
{
    private DispatcherTimer? _toastTimer;
    private bool _detached;

    public HistoryPage()
    {
        ViewModel = App.GetService<HistoryViewModel>();
        InitializeComponent();
        Loaded += OnLoaded;
        Unloaded += OnUnloaded;
    }

    public HistoryViewModel ViewModel
    {
        get;
    }

    private async void OnLoaded(object sender, RoutedEventArgs e) => await ViewModel.InitializeAsync();

    private void OnUnloaded(object sender, RoutedEventArgs e)
    {
        if (_detached) return;
        _detached = true;
        _toastTimer?.Stop();
        _toastTimer = null;
        ViewModel.Dispose();
    }

    private async void OnSearchTextChanged(object sender, TextChangedEventArgs e)
    {
        if (sender is TextBox box) await ViewModel.SetQueryAsync(box.Text);
    }

    private async void OnKindFilterChanged(object sender, SelectionChangedEventArgs e)
    {
        if (KindFilter?.SelectedItem is not ComboBoxItem { Tag: string tag }) return;

        // HistoryViewModel keeps the 4699c28 index contract: 0 all, 1 text,
        // 2 rich text, 3 image, 4 files. The toolbar exposes all but rich text.
        var index = tag switch
        {
            "text" => 1,
            "image" => 3,
            "file" => 4,
            _ => 0,
        };
        await ViewModel.SetKindFilterAsync(index);
    }

    private async void OnPinnedChanged(object sender, RoutedEventArgs e) =>
        await ViewModel.SetPinnedOnlyAsync(PinnedOnlyToggle?.IsChecked == true);

    private async void OnRefreshClick(object sender, RoutedEventArgs e) => await ViewModel.InitializeAsync();

    private async void OnLoadMoreClick(object sender, RoutedEventArgs e) => await ViewModel.LoadMoreAsync();

    private async void OnCopyClick(object sender, RoutedEventArgs e) => await CopySelectedAsync();

    private async void OnPinClick(object sender, RoutedEventArgs e) => await ViewModel.TogglePinSelectedAsync();

    private async void OnDeleteClick(object sender, RoutedEventArgs e) =>
        await ConfirmDeleteAsync(ViewModel.SelectedItem);

    private async void OnRowCopyClick(object sender, RoutedEventArgs e)
    {
        if (ItemFor(sender) is not { } item) return;
        ViewModel.SelectedItem = item;
        await CopySelectedAsync();
    }

    private async void OnRowPinClick(object sender, RoutedEventArgs e)
    {
        if (ItemFor(sender) is not { } item) return;
        ViewModel.SelectedItem = item;
        await ViewModel.TogglePinSelectedAsync();
    }

    private async void OnRowDeleteClick(object sender, RoutedEventArgs e)
    {
        if (ItemFor(sender) is not { } item) return;
        ViewModel.SelectedItem = item;
        await ConfirmDeleteAsync(item);
    }

    private async Task CopySelectedAsync()
    {
        await ViewModel.CopySelectedAsync();
        ShowToast(ViewModel.StatusText.StartsWith("Copied", StringComparison.Ordinal));
    }

    private async Task ConfirmDeleteAsync(ClipboardItemView? item)
    {
        if (item is null) return;
        var dialog = new ContentDialog
        {
            XamlRoot = XamlRoot,
            Title = "Delete this item?",
            Content = "The item is removed on every device and a tombstone is written. This cannot be undone.",
            PrimaryButtonText = "Delete",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Close,
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary)
        {
            await ViewModel.DeleteSelectedAsync();
        }
    }

    private void OnRowPointerEntered(object sender, PointerRoutedEventArgs e) => SetRowActionsOpacity(sender, 1.0);

    private void OnRowPointerExited(object sender, PointerRoutedEventArgs e) => SetRowActionsOpacity(sender, 0.0);

    private static void SetRowActionsOpacity(object sender, double opacity)
    {
        if (sender is DependencyObject parent
            && FindVisualChildByName<StackPanel>(parent, "RowActions") is { } actions)
        {
            actions.Opacity = opacity;
        }
    }

    private static ClipboardItemView? ItemFor(object sender) =>
        (sender as FrameworkElement)?.DataContext as ClipboardItemView;

    private void ShowToast(bool success)
    {
        if (CopyToast is null) return;
        CopyToastIcon.Glyph = success ? "\uE73E" : "\uEA39";
        CopyToastIcon.Foreground = new SolidColorBrush(success
            ? Microsoft.UI.Colors.LimeGreen
            : Microsoft.UI.Colors.OrangeRed);
        CopyToast.Opacity = 1;
        CopyToast.Translation = Vector3.Zero;

        if (_toastTimer is null)
        {
            _toastTimer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(2.5) };
            _toastTimer.Tick += OnToastTimerTick;
        }

        _toastTimer.Stop();
        _toastTimer.Start();
    }

    private void OnToastTimerTick(object? sender, object e)
    {
        _toastTimer?.Stop();
        if (CopyToast is null) return;
        CopyToast.Opacity = 0;
        CopyToast.Translation = new Vector3(0, 24, 0);
    }

    private static T? FindVisualChildByName<T>(DependencyObject parent, string name)
        where T : DependencyObject
    {
        var count = VisualTreeHelper.GetChildrenCount(parent);
        for (var index = 0; index < count; index++)
        {
            var child = VisualTreeHelper.GetChild(parent, index);
            if (child is T match && child is FrameworkElement element && element.Name == name)
            {
                return match;
            }

            var found = FindVisualChildByName<T>(child, name);
            if (found is not null) return found;
        }

        return null;
    }
}
