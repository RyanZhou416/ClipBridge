using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace ClipBridgeShell_CS.Views;

public sealed partial class HistoryPage : Page
{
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

    private async void OnSearchTextChanged(object sender, TextChangedEventArgs e) =>
        await ViewModel.SetQueryAsync(SearchBox.Text);

    private async void OnKindFilterChanged(object sender, SelectionChangedEventArgs e)
    {
        if (KindFilter is null) return;
        await ViewModel.SetKindFilterAsync(KindFilter.SelectedIndex);
    }

    private async void OnPinnedChanged(object sender, RoutedEventArgs e)
    {
        if (PinnedOnly is null) return;
        await ViewModel.SetPinnedOnlyAsync(PinnedOnly.IsChecked == true);
    }

    private async void OnCopyClick(object sender, RoutedEventArgs e) =>
        await ViewModel.CopySelectedAsync();

    private async void OnPinClick(object sender, RoutedEventArgs e) =>
        await ViewModel.TogglePinSelectedAsync();

    private async void OnDeleteClick(object sender, RoutedEventArgs e)
    {
        if (ViewModel.SelectedItem is null) return;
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

    private async void OnLoadMoreClick(object sender, RoutedEventArgs e) => await ViewModel.LoadMoreAsync();

    private void OnUnloaded(object sender, RoutedEventArgs e) => ViewModel.Dispose();
}
