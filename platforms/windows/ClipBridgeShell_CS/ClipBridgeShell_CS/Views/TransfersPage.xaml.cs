using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Xaml.Controls;

namespace ClipBridgeShell_CS.Views;

public sealed partial class TransfersPage : Page
{
    public TransfersPage()
    {
        ViewModel = App.GetService<TransfersViewModel>();
        InitializeComponent();
    }

    public TransfersViewModel ViewModel
    {
        get;
    }
}
