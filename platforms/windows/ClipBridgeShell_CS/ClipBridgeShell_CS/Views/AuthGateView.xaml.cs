using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace ClipBridgeShell_CS.Views;

public sealed partial class AuthGateView : UserControl
{
    public AuthGateView()
    {
        ViewModel = App.GetService<AuthGateViewModel>();
        InitializeComponent();
    }

    public AuthGateViewModel ViewModel
    {
        get;
    }

    private async void OnCreateClicked(object sender, RoutedEventArgs e)
    {
        if (await ViewModel.CreateProfileAsync(SetupPasswordBox.Password))
        {
            SetupPasswordBox.Password = string.Empty;
        }
    }

    private async void OnCopyRecoveryKeyClicked(object sender, RoutedEventArgs e)
    {
        var key = ViewModel.RecoveryKey;
        if (string.IsNullOrWhiteSpace(key))
        {
            return;
        }

        await App.GetService<ClipboardAdapter>().WriteInternalTextAsync(key);
    }

    private async void OnUnlockClicked(object sender, RoutedEventArgs e)
    {
        if (await ViewModel.UnlockAsync(UnlockPasswordBox.Password))
        {
            UnlockPasswordBox.Password = string.Empty;
        }
    }

    private async void OnRecoverClicked(object sender, RoutedEventArgs e)
    {
        if (await ViewModel.RecoverAsync(RecoveryKeyBox.Password, NewPasswordBox.Password))
        {
            RecoveryKeyBox.Password = string.Empty;
            NewPasswordBox.Password = string.Empty;
        }
    }
}
