using System.Collections.ObjectModel;
using System.Collections.Specialized;
using System.ComponentModel;
using System.Runtime.CompilerServices;

using ClipBridgeShell_CS.Core.Stores;
using ClipBridgeShell_CS.Core.ViewLogic;
using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Text;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;

using Windows.ApplicationModel.DataTransfer;
using Windows.Storage.Pickers;

namespace ClipBridgeShell_CS.Views;

public sealed partial class DevicesPage : Page, INotifyPropertyChanged
{
    private readonly SemaphoreSlim _dialogGate = new(1, 1);
    private bool _unloaded;
    private bool _isSendingFiles;
    private TransfersViewModel? _transferSender;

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

    /// <summary>View-side projection of peers that currently await SAS confirmation.</summary>
    public ObservableCollection<PeerItemView> PendingPeers { get; } = new();

    public Visibility PendingSectionVisibility =>
        PendingPeers.Count > 0 ? Visibility.Visible : Visibility.Collapsed;

    public int OutboundAllowedCount =>
        DisplayFormatters.SummarizePeers(
            ViewModel.Peers.Select(p => (p.IsTrusted, p.ShareTo, p.AcceptFrom, p.Peer.Online)))
            .OutboundAllowedCount;

    public int InboundAllowedCount =>
        DisplayFormatters.SummarizePeers(
            ViewModel.Peers.Select(p => (p.IsTrusted, p.ShareTo, p.AcceptFrom, p.Peer.Online)))
            .InboundAllowedCount;

    public bool IsActionBannerOpen
    {
        get; private set;
    }

    public string ActionBannerTitle { get; private set; } = string.Empty;

    public string ActionBannerMessage { get; private set; } = string.Empty;

    public InfoBarSeverity ActionBannerSeverity { get; private set; } = InfoBarSeverity.Informational;

    public event PropertyChangedEventHandler? PropertyChanged;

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
        _unloaded = false;
        ViewModel.PendingApprovalPromptRequested -= OnPendingApprovalPromptRequested;
        ViewModel.PendingApprovalPromptRequested += OnPendingApprovalPromptRequested;
        ViewModel.Peers.CollectionChanged -= OnPeersCollectionChanged;
        ViewModel.Peers.CollectionChanged += OnPeersCollectionChanged;
        RebuildDerivedState();
        await ViewModel.InitializeAsync();
    }

    private void OnUnloaded(object sender, RoutedEventArgs e)
    {
        _unloaded = true;
        ViewModel.PendingApprovalPromptRequested -= OnPendingApprovalPromptRequested;
        ViewModel.Peers.CollectionChanged -= OnPeersCollectionChanged;
        _transferSender?.Dispose();
        _transferSender = null;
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
        if (sender is not ToggleSwitch toggle) return;
        if (toggle.IsOn == ViewModel.IsAutoTrustSameAccount) return;
        await ViewModel.SetAutoTrustSameAccountAsync(toggle.IsOn);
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

    private async void OnShareToToggled(object sender, RoutedEventArgs e)
    {
        if (sender is not ToggleSwitch toggle || PeerFromSender(toggle) is not { } peer) return;
        if (toggle.IsOn == peer.ShareTo) return;
        await ViewModel.ToggleShareToAsync(peer);
    }

    private async void OnAcceptFromToggled(object sender, RoutedEventArgs e)
    {
        if (sender is not ToggleSwitch toggle || PeerFromSender(toggle) is not { } peer) return;
        if (toggle.IsOn == peer.AcceptFrom) return;
        await ViewModel.ToggleAcceptFromAsync(peer);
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

    private void OnPeersCollectionChanged(object? sender, NotifyCollectionChangedEventArgs e) =>
        RebuildDerivedState();

    private void RebuildDerivedState()
    {
        PendingPeers.Clear();
        foreach (var peer in ViewModel.Peers)
        {
            if (peer.IsPendingTrust) PendingPeers.Add(peer);
        }

        OnPropertyChanged(nameof(PendingSectionVisibility));
        OnPropertyChanged(nameof(OutboundAllowedCount));
        OnPropertyChanged(nameof(InboundAllowedCount));
    }

    private void OnPropertyChanged([CallerMemberName] string? propertyName = null) =>
        PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(propertyName));

    private static bool CanSendFilesTo(PeerItemView peer) => peer.IsTrusted && peer.ShareTo;

    private void OnDeviceDragOver(object sender, DragEventArgs e)
    {
        if (sender is not Border border) return;
        var accepted = PeerFromSender(border) is { } peer
            && CanSendFilesTo(peer)
            && e.DataView.Contains(StandardDataFormats.StorageItems);
        e.AcceptedOperation = accepted ? DataPackageOperation.Copy : DataPackageOperation.None;
        SetDeviceDropHighlight(border, accepted);
    }

    private void OnDeviceDragLeave(object sender, DragEventArgs e)
    {
        if (sender is Border border) SetDeviceDropHighlight(border, false);
    }

    private async void OnDeviceDrop(object sender, DragEventArgs e)
    {
        if (sender is not Border border) return;
        SetDeviceDropHighlight(border, false);
        if (e.DataView.Contains(StandardDataFormats.StorageItems) is false) return;
        if (PeerFromSender(border) is not { } peer || CanSendFilesTo(peer) is false) return;

        var deferral = e.GetDeferral();
        try
        {
            var items = await e.DataView.GetStorageItemsAsync();
            var paths = items
                .Select(item => item.Path)
                .Where(path => !string.IsNullOrWhiteSpace(path))
                .ToArray();
            if (paths.Length > 0) await SendFilesToPeerAsync(peer, paths);
        }
        catch (Exception)
        {
            // A malformed drop must not crash the page.
        }
        finally
        {
            deferral.Complete();
        }
    }

    private void SetDeviceDropHighlight(Border border, bool active)
    {
        if (active)
        {
            if (Resources["DropTargetBorderBrush"] is Brush borderBrush) border.BorderBrush = borderBrush;
            if (Resources["DropTargetBackgroundBrush"] is Brush backgroundBrush) border.Background = backgroundBrush;
            return;
        }

        border.ClearValue(Border.BorderBrushProperty);
        border.ClearValue(Border.BackgroundProperty);
    }

    private async void OnSendFilesClick(object sender, RoutedEventArgs e)
    {
        if (PeerFromSender(sender) is not { } peer || CanSendFilesTo(peer) is false) return;
        if (App.MainWindow is not { } window) return;

        try
        {
            var picker = new FileOpenPicker
            {
                SuggestedStartLocation = PickerLocationId.DocumentsLibrary,
                ViewMode = PickerViewMode.List,
            };
            picker.FileTypeFilter.Add("*");
            WinRT.Interop.InitializeWithWindow.Initialize(
                picker, WinRT.Interop.WindowNative.GetWindowHandle(window));
            var files = await picker.PickMultipleFilesAsync();
            if (files is null || files.Count == 0) return;
            if (_unloaded) return;
            await SendFilesToPeerAsync(peer, files.Select(file => file.Path).ToArray());
        }
        catch (Exception)
        {
            // A cancelled or unavailable picker leaves the page usable.
        }
    }

    private async Task SendFilesToPeerAsync(PeerItemView peer, IReadOnlyList<string> paths)
    {
        if (_unloaded || paths.Count == 0 || CanSendFilesTo(peer) is false || _isSendingFiles) return;
        _isSendingFiles = true;
        try
        {
            var sender = EnsureTransferSender();
            sender.SelectedTarget = peer;
            var taskId = await sender.CreateTaskAsync(paths);
            if (taskId is null)
            {
                if (sender.IsBannerOpen)
                {
                    ShowActionBanner(sender.BannerTitle, sender.BannerMessage, sender.BannerSeverity);
                }
                else
                {
                    ShowActionBanner(
                        "Send failed",
                        "The file transfer task could not be created.",
                        InfoBarSeverity.Error);
                }

                return;
            }

            ShowActionBanner(
                sender.IsBannerOpen ? sender.BannerTitle : "File transfer submitted",
                sender.IsBannerOpen ? sender.BannerMessage : "Files were submitted to the trusted device.",
                sender.IsBannerOpen ? sender.BannerSeverity : InfoBarSeverity.Success);
        }
        finally
        {
            _isSendingFiles = false;
        }
    }

    private TransfersViewModel EnsureTransferSender() =>
        _transferSender ??= App.GetService<TransfersViewModel>();

    private void OnActionBannerClosed(InfoBar sender, InfoBarClosedEventArgs args)
    {
        IsActionBannerOpen = false;
        OnPropertyChanged(nameof(IsActionBannerOpen));
    }

    private void ShowActionBanner(string title, string message, InfoBarSeverity severity)
    {
        ActionBannerTitle = title;
        ActionBannerMessage = message;
        ActionBannerSeverity = severity;
        IsActionBannerOpen = true;
        OnPropertyChanged(nameof(ActionBannerTitle));
        OnPropertyChanged(nameof(ActionBannerMessage));
        OnPropertyChanged(nameof(ActionBannerSeverity));
        OnPropertyChanged(nameof(IsActionBannerOpen));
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

    private static string FormatSasForDisplay(string sas) => DisplayFormatters.FormatSas(sas);
}
