using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Xaml.Controls;

namespace ClipBridgeShell_CS.Views;

public sealed partial class LogsPage : Page
{
    public LogsPage()
    {
        ViewModel = App.GetService<LogsViewModel>();
        InitializeComponent();
    }

    public LogsViewModel ViewModel
    {
        get;
    }
}
