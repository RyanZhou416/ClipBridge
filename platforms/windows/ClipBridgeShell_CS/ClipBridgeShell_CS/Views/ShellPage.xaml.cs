using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace ClipBridgeShell_CS.Views;

public sealed partial class ShellPage : Page
{
    public ShellPage()
    {
        ViewModel = App.GetService<ShellViewModel>();
        InitializeComponent();
        Loaded += OnLoaded;
    }

    public ShellViewModel ViewModel
    {
        get;
    }

    private void OnLoaded(object sender, RoutedEventArgs e)
    {
        var navigation = App.GetService<NavigationService>();
        navigation.Frame = ContentFrame;
        if (NavigationViewControl.SelectedItem is null)
        {
            NavigationViewControl.SelectedItem = HomeItem;
        }

        if (ContentFrame.Content is null)
        {
            navigation.NavigateTo(ShellPageKeys.Home);
        }
    }

    private void OnNavigationSelectionChanged(
        NavigationView sender,
        NavigationViewSelectionChangedEventArgs args)
    {
        if (args.SelectedItem is not NavigationViewItem { Tag: string pageKey })
        {
            return;
        }

        var navigation = App.GetService<NavigationService>();
        navigation.Frame ??= ContentFrame;
        navigation.NavigateTo(pageKey);
    }
}
