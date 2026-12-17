using ClipBridgeShell_CS.Core.Stores;
using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Text;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

namespace ClipBridgeShell_CS.Views;

public sealed partial class DevicesPage : Page
{
    private readonly SemaphoreSlim _dialogGate = new(1, 1);
    private bool _unloaded;

    public DevicesPage()
    {
        ViewModel = App.GetService<DevicesViewModel>();
        InitializeComponent();
        Loaded += OnLoaded;
        Unloaded += OnUnloaded;
    }

    public DevicesViewModel ViewModel
    {
        get;
    }

    public Task ShowSasApprovalDialogAsync(PendingPeerApprovalNotice notice)
    {
        ArgumentNullException.ThrowIfNull(notice);
        return RunSerializedDialogAsync(async () =>
        {
            var body = new StackPanel { Spacing = 10 };
            body.Children.Add(new TextBlock
            {
                Text = "Confirm that the 6-digit security code matches the code shown on the other device before trusting it.",
                TextWrapping = TextWrapping.Wrap,
            });
            body.Children.Add(new TextBlock { Text = $"This device: {ViewModel.LocalDeviceName}", Opacity = 0.85 });
            body.Children.Add(new TextBlock
            {
                Text = $"Remote device: {notice.DeviceName} ({PeerItemView.FormatShortEndpointId(notice.EndpointId)})",
                TextWrapping = TextWrapping.Wrap,
                Opacity = 0.85,
            });
            body.Children.Add(new Border
            {
                Padding = new Thickness(16, 12, 16, 12),
                CornerRadius = new CornerRadius(6),
                BorderThickness = new Thickness(1),
                Child = new TextBlock
                {
                    Text = FormatSasForDisplay(notice.Sas),
                    FontSize = 30,
                    FontWeight = FontWeights.Bold,
                    CharacterSpacing = 120,
                    HorizontalAlignment = HorizontalAlignment.Center,
                },
            });
            body.Children.Add(new TextBlock
            {
                Text = "If the codes do not match, click Reject immediately.",
                FontSize = 12,
                Opacity = 0.75,
                TextWrapping = TextWrapping.Wrap,
            });

            var dialog = new ContentDialog
            {
                XamlRoot = XamlRoot,
                Title = "Verify device security code (SAS)",
                Content = body,
                PrimaryButtonText = "Approve & Trust",
                SecondaryButtonText = "Reject",
                CloseButtonText = "Later",
                DefaultButton = ContentDialogButton.Close,
            };

            var result = await dialog.ShowAsync();
            if (result == ContentDialogResult.Primary) await ViewModel.ApprovePeerAsync(notice.EndpointId, notice.Sas);
            else if (result == ContentDialogResult.Secondary) await ViewModel.RevokePeerAsync(notice.EndpointId);
        });
    }

    private async void OnLoaded(object sender, RoutedEventArgs e)
    {
        ViewModel.PendingApprovalPromptRequested += OnPendingApprovalPromptRequested;
        await ViewModel.InitializeAsync();
    }

    private void OnUnloaded(object sender, RoutedEventArgs e)
    {
        _unloaded = true;
        ViewModel.PendingApprovalPromptRequested -= OnPendingApprovalPromptRequested;
        ViewModel.Dispose();
    }

    private async void OnPendingApprovalPromptRequested(object? sender, PendingPeerApprovalNotice notice) =>
        await ShowSasApprovalDialogAsync(notice);

    private void OnBannerClosed(InfoBar sender, InfoBarClosedEventArgs args) => ViewModel.DismissBanner();

    private void OnIncludeRevokedChanged(object sender, RoutedEventArgs e)
    {
        if (IncludeRevokedCheckBox is not null) ViewModel.IncludeRevoked = IncludeRevokedCheckBox.IsChecked == true;
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e) => await ViewModel.ReconcileAsync();
    private void OnToggleEndpointClick(object sender, RoutedEventArgs e) => ViewModel.ToggleEndpointExpanded();
    private async void OnCopyEndpointClick(object sender, RoutedEventArgs e) => await ViewModel.CopyLocalEndpointIdAsync();
    private async void OnGenerateTicketClick(object sender, RoutedEventArgs e) => await ViewModel.ExportPairTicketAsync();
    private async void OnCopyTicketClick(object sender, RoutedEventArgs e) => await ViewModel.CopyPairTicketAsync();
    private async void OnImportTicketClick(object sender, RoutedEventArgs e) => await ViewModel.ImportPairTicketAsync(ViewModel.ImportTicketInput);
    private async void OnPasteAndImportClick(object sender, RoutedEventArgs e) => await ViewModel.PasteAndImportTicketAsync();

    private async void OnAutoTrustToggled(object sender, RoutedEventArgs e)
    {
        if (AutoTrustToggle is null || AutoTrustToggle.IsOn == ViewModel.IsAutoTrustSameAccount) return;
        await ViewModel.SetAutoTrustSameAccountAsync(AutoTrustToggle.IsOn);
    }

    private async void OnApprovePeerClick(object sender, RoutedEventArgs e)
    {
        if (PeerFromSender(sender) is not { } peer) return;
        if (ViewModel.BuildPendingApprovalNotice(peer) is { } notice) await ShowSasApprovalDialogAsync(notice);
    }

    private async void OnRevokePeerClick(object sender, RoutedEventArgs e)
    {
        if (PeerFromSender(sender) is not { } peer) return;
        await RunSerializedDialogAsync(async () =>
        {
            var dialog = new ContentDialog
            {
                XamlRoot = XamlRoot,
                Title = peer.IsPendingTrust ? "Reject device?" : "Revoke device trust?",
                Content = $"{peer.DisplayTitle} ({peer.ShortEndpointId}) will immediately stop exchanging clipboard metadata and transfer tasks. Re-pairing requires fresh authentication and approval.",
                PrimaryButtonText = peer.IsPendingTrust ? "Reject" : "Revoke",
                CloseButtonText = "Cancel",
                DefaultButton = ContentDialogButton.Close,
            };
            if (await dialog.ShowAsync() == ContentDialogResult.Primary) await ViewModel.RevokePeerAsync(peer.EndpointId);
        });
    }

    private async void OnToggleShareToClick(object sender, RoutedEventArgs e)
    {
        if (PeerFromSender(sender) is { } peer) await ViewModel.ToggleShareToAsync(peer);
    }

    private async void OnToggleAcceptFromClick(object sender, RoutedEventArgs e)
    {
        if (PeerFromSender(sender) is { } peer) await ViewModel.ToggleAcceptFromAsync(peer);
    }

    private async void OnCopyPeerInfoClick(object sender, RoutedEventArgs e)
    {
        if (PeerFromSender(sender) is { } peer) await ViewModel.CopyPeerInfoAsync(peer);
    }

    private async void OnEditLocalNoteClick(object sender, RoutedEventArgs e)
    {
        if (PeerFromSender(sender) is not { } peer) return;
        await RunSerializedDialogAsync(async () =>
        {
            var noteBox = new TextBox
            {
                Text = peer.LocalNote ?? string.Empty,
                PlaceholderText = "Optional display note (leave empty to clear)",
            };
            var panel = new StackPanel { Spacing = 8 };
            panel.Children.Add(new TextBlock
            {
                Text = $"Local display note for {peer.DeviceName}. Stored on this PC only; never synced or used for trust or sharing policy.",
                TextWrapping = TextWrapping.Wrap,
            });
            panel.Children.Add(noteBox);

            var dialog = new ContentDialog
            {
                XamlRoot = XamlRoot,
                Title = "Set local note",
                Content = panel,
                PrimaryButtonText = "Save",
                CloseButtonText = "Cancel",
                DefaultButton = ContentDialogButton.Primary,
            };
            if (await dialog.ShowAsync() == ContentDialogResult.Primary) await ViewModel.SaveLocalNoteAsync(peer.EndpointId, noteBox.Text);
        });
    }

    private async Task RunSerializedDialogAsync(Func<Task> showAsync)
    {
        if (_unloaded || XamlRoot is null) return;
        await _dialogGate.WaitAsync();
        try
        {
            if (!_unloaded && XamlRoot is not null) await showAsync();
        }
        finally
        {
            _dialogGate.Release();
        }
    }

    private static PeerItemView? PeerFromSender(object sender) =>
        sender is FrameworkElement element
            ? element.Tag as PeerItemView ?? element.DataContext as PeerItemView
            : null;

    private static string FormatSasForDisplay(string sas)
    {
        var trimmed = sas.Trim();
        return trimmed.Length == 6 ? $"{trimmed[..3]} {trimmed[3..]}" : trimmed;
    }
}
