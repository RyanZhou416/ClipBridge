using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace ClipBridgeShell_CS.Views;

public sealed partial class SettingsPage : Page
{
    public SettingsPage()
    {
        ViewModel = App.GetService<SettingsViewModel>();
        InitializeComponent();
    }

    public SettingsViewModel ViewModel
    {
        get;
    }

    private async void OnLockClicked(object sender, RoutedEventArgs e)
    {
        try
        {
            await ViewModel.LockAsync();
        }
        catch (Exception)
        {
            // The Core is still shut down and the shell moves to the Locked gate;
            // diagnostics keep the typed failure for the next unlock attempt.
        }
    }
}
