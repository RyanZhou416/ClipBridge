using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace ClipBridgeShell_CS.Views;

public sealed partial class HomePage : Page
{
    public HomePage()
    {
        ViewModel = App.GetService<HomeViewModel>();
        InitializeComponent();
        Unloaded += OnUnloaded;
    }

    public HomeViewModel ViewModel
    {
        get;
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

    private void OnOpenQuickPasteClick(object sender, RoutedEventArgs e) => ViewModel.OpenQuickPaste();

    private void OnUnloaded(object sender, RoutedEventArgs e) => ViewModel.Dispose();
}
