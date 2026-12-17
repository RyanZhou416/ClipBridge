using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Data;
using Microsoft.UI.Xaml.Media;

using Windows.ApplicationModel.DataTransfer;
using Windows.Storage.Pickers;
using Windows.UI;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Views;

public sealed partial class TransfersPage : Page
{
    private readonly SemaphoreSlim _dialogGate = new(1, 1);
    private bool _unloaded;

    public TransfersPage()
    {
        ViewModel = App.GetService<TransfersViewModel>();
        InitializeComponent();
        Loaded += OnLoaded;
        Unloaded += OnUnloaded;
    }

    public TransfersViewModel ViewModel
    {
        get;
    }

    private async void OnLoaded(object sender, RoutedEventArgs e)
    {
        ViewModel.ApprovalPromptRequested -= OnApprovalPromptRequested;
        ViewModel.ApprovalPromptRequested += OnApprovalPromptRequested;
        await ViewModel.InitializeAsync();
    }

    private void OnUnloaded(object sender, RoutedEventArgs e)
    {
        _unloaded = true;
        ViewModel.ApprovalPromptRequested -= OnApprovalPromptRequested;
        ViewModel.Dispose();
    }

    private async void OnApprovalPromptRequested(object? sender, TransferTaskItemView item) =>
        await ShowApprovalDialogAsync(item);

    public Task ShowApprovalDialogAsync(TransferTaskItemView item) => RunSerializedDialogAsync(async () =>
    {
        var body = new StackPanel { Spacing = 8 };
        body.Children.Add(new TextBlock
        {
            Text = "来自其他设备的定向文件传输请求：",
            TextWrapping = TextWrapping.Wrap,
        });
        body.Children.Add(new TextBlock
        {
            Text = $"来源设备: {item.PeerName}",
            Opacity = 0.85,
        });
        body.Children.Add(new TextBlock
        {
            Text = $"文件数: {item.Task.FilesTotal}",
            Opacity = 0.85,
        });
        body.Children.Add(new TextBlock
        {
            Text = $"总大小: {TransferTaskItemView.FormatBytes(item.Task.BytesTotal)}",
            Opacity = 0.85,
        });
        body.Children.Add(new TextBlock
        {
            Text = $"目标目录: {item.Task.DestinationRoot ?? "(由 Core 决定)"}",
            TextWrapping = TextWrapping.Wrap,
            Opacity = 0.75,
        });
        body.Children.Add(new TextBlock
        {
            Text = "接受后文件由 Core 保存到它指定的目标目录；Shell 不写入对端提供的任何路径。",
            FontSize = 12,
            Opacity = 0.75,
            TextWrapping = TextWrapping.Wrap,
        });

        var dialog = new ContentDialog
        {
            XamlRoot = XamlRoot,
            Title = "接收文件传输请求",
            Content = body,
            PrimaryButtonText = "接受",
            SecondaryButtonText = "拒绝",
            CloseButtonText = "稍后",
            DefaultButton = ContentDialogButton.Close,
        };

        var result = await dialog.ShowAsync();
        if (result == ContentDialogResult.Primary) await ViewModel.AcceptAsync(item);
        else if (result == ContentDialogResult.Secondary) await ViewModel.RejectAsync(item);
    });

    private async void OnRefreshClick(object sender, RoutedEventArgs e) => await ViewModel.RefreshAsync();

    private async void OnSelectFilesClick(object sender, RoutedEventArgs e)
    {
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
            await ViewModel.CreateTaskAsync(files.Select(file => file.Path).ToArray());
        }
        catch (Exception)
        {
            // A cancelled or unavailable picker leaves the page usable.
        }
    }

    private async void OnPendingReviewClick(object sender, RoutedEventArgs e)
    {
        if (ViewModel.TakeFirstPendingApproval() is not { } item) return;
        await ShowApprovalDialogAsync(item);
    }

    private async void OnAcceptPendingClick(object sender, RoutedEventArgs e)
    {
        if (ViewModel.FirstPendingApproval is { } item) await ViewModel.AcceptAsync(item);
    }

    private async void OnRejectPendingClick(object sender, RoutedEventArgs e)
    {
        if (ViewModel.FirstPendingApproval is { } item) await ViewModel.RejectAsync(item);
    }

    private async void OnAcceptClick(object sender, RoutedEventArgs e)
    {
        if (ItemFromSender(sender) is { } item) await ViewModel.AcceptAsync(item);
    }

    private async void OnRejectClick(object sender, RoutedEventArgs e)
    {
        if (ItemFromSender(sender) is { } item) await ViewModel.RejectAsync(item);
    }

    private async void OnPauseClick(object sender, RoutedEventArgs e)
    {
        if (ItemFromSender(sender) is { } item) await ViewModel.PauseAsync(item);
    }

    private async void OnResumeClick(object sender, RoutedEventArgs e)
    {
        if (ItemFromSender(sender) is { } item) await ViewModel.ResumeAsync(item);
    }

    private async void OnCancelClick(object sender, RoutedEventArgs e)
    {
        if (ItemFromSender(sender) is { } item) await ViewModel.CancelAsync(item);
    }

    private async void OnRetryClick(object sender, RoutedEventArgs e)
    {
        if (ItemFromSender(sender) is { } item) await ViewModel.RetryAsync(item);
    }

    private void OnOpenDestinationClick(object sender, RoutedEventArgs e)
    {
        if (ItemFromSender(sender) is { } item) ViewModel.OpenDestination(item);
    }

    private void OnBannerClosed(InfoBar sender, InfoBarClosedEventArgs args) => ViewModel.DismissBanner();

    private void OnDragOver(object sender, DragEventArgs e)
    {
        e.AcceptedOperation = e.DataView.Contains(StandardDataFormats.StorageItems)
            ? DataPackageOperation.Copy
            : DataPackageOperation.None;
    }

    private void OnDragLeave(object sender, DragEventArgs e) => SetSendDropHighlight(false);

    private void OnSendZoneDragOver(object sender, DragEventArgs e)
    {
        var hasFiles = e.DataView.Contains(StandardDataFormats.StorageItems);
        e.AcceptedOperation = hasFiles ? DataPackageOperation.Copy : DataPackageOperation.None;
        SetSendDropHighlight(hasFiles);
    }

    private void OnSendZoneDragLeave(object sender, DragEventArgs e) => SetSendDropHighlight(false);

    private void SetSendDropHighlight(bool active)
    {
        if (SendDropHighlight is null) return;
        SendDropHighlight.Visibility = active ? Visibility.Visible : Visibility.Collapsed;
    }

    private async void OnDrop(object sender, DragEventArgs e)
    {
        SetSendDropHighlight(false);
        if (!e.DataView.Contains(StandardDataFormats.StorageItems)) return;
        var deferral = e.GetDeferral();
        try
        {
            var items = await e.DataView.GetStorageItemsAsync();
            var paths = items.Select(item => item.Path)
                .Where(path => !string.IsNullOrWhiteSpace(path))
                .ToArray();
            if (paths.Length > 0) await ViewModel.CreateTaskAsync(paths);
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

    private static TransferTaskItemView? ItemFromSender(object sender) =>
        sender is FrameworkElement element
            ? element.Tag as TransferTaskItemView ?? element.DataContext as TransferTaskItemView
            : null;
}

/// <summary>Uses the Fluent send / receive glyph for a transfer direction.</summary>
public sealed class TransferDirectionGlyphConverter : IValueConverter
{
    public object Convert(object value, Type targetType, object parameter, string language) =>
        value is NativeCore.TransferDirection direction
            && direction == NativeCore.TransferDirection.Incoming
                ? "\uE896"
                : "\uE898";

    public object ConvertBack(object value, Type targetType, object parameter, string language) =>
        throw new NotSupportedException();
}

/// <summary>Subtle translucent fills for the six core transfer states.</summary>
public sealed class TransferStateBrushConverter : IValueConverter
{
    public object Convert(object value, Type targetType, object parameter, string language)
    {
        var color = value is NativeCore.TransferTaskState state
            ? state switch
            {
                NativeCore.TransferTaskState.Queued => Color.FromArgb(0x33, 0x9E, 0x9E, 0x9E),
                NativeCore.TransferTaskState.Running => Color.FromArgb(0x33, 0x00, 0x78, 0xD4),
                NativeCore.TransferTaskState.Paused => Color.FromArgb(0x33, 0xFF, 0xB9, 0x00),
                NativeCore.TransferTaskState.Completed => Color.FromArgb(0x33, 0x10, 0x7C, 0x10),
                NativeCore.TransferTaskState.Failed => Color.FromArgb(0x33, 0xD1, 0x34, 0x38),
                NativeCore.TransferTaskState.Cancelled => Color.FromArgb(0x33, 0x9E, 0x9E, 0x9E),
                _ => Color.FromArgb(0x33, 0x9E, 0x9E, 0x9E),
            }
            : Color.FromArgb(0x33, 0x9E, 0x9E, 0x9E);

        return new SolidColorBrush(color);
    }

    public object ConvertBack(object value, Type targetType, object parameter, string language) =>
        throw new NotSupportedException();
}
