using System.Text;

using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Navigation;

using NativeLog = global::ClipBridge.Native.LogStore;

namespace ClipBridgeShell_CS.Views;

public sealed partial class LogsPage : Page
{
    private readonly SemaphoreSlim _dialogGate = new(1, 1);
    private bool _navigated;
    private bool _activating;

    public LogsPage()
    {
        ViewModel = App.GetService<LogsViewModel>();
        InitializeComponent();
        NavigationCacheMode = Microsoft.UI.Xaml.Navigation.NavigationCacheMode.Required;
        Loaded += OnLoaded;
    }

    public LogsViewModel ViewModel
    {
        get;
    }

    protected override void OnNavigatedTo(NavigationEventArgs e)
    {
        base.OnNavigatedTo(e);
        _navigated = true;
        ViewModel.InspectRequested -= OnInspectRequested;
        ViewModel.InspectRequested += OnInspectRequested;
        ViewModel.DeleteRequested -= OnDeleteRequested;
        ViewModel.DeleteRequested += OnDeleteRequested;
        ViewModel.OnPageActivated();
        if (IsLoaded) _ = ActivateAsync();
    }

    protected override void OnNavigatedFrom(NavigationEventArgs e)
    {
        _navigated = false;
        ViewModel.InspectRequested -= OnInspectRequested;
        ViewModel.DeleteRequested -= OnDeleteRequested;
        ViewModel.OnPageDeactivated();
        base.OnNavigatedFrom(e);
    }

    private void OnLoaded(object sender, RoutedEventArgs e)
    {
        if (_navigated) _ = ActivateAsync();
    }

    private async Task ActivateAsync()
    {
        if (_activating || !_navigated) return;
        _activating = true;
        try
        {
            await ViewModel.ActivateAsync(EditorContainer);
        }
        finally
        {
            _activating = false;
        }
    }

    private async void OnRefreshClick(object sender, RoutedEventArgs e) => await ViewModel.RefreshAsync();

    private async void OnClearFiltersClick(object sender, RoutedEventArgs e)
    {
        ViewModel.LevelIndex = 0;
        ViewModel.SourceIndex = 0;
        ViewModel.ModulePrefix = string.Empty;
        ViewModel.Keyword = string.Empty;
        await ViewModel.RefreshAsync();
    }

    private async void OnExportCsvClick(object sender, RoutedEventArgs e) => await ViewModel.ExportCsvAsync();

    private async void OnCopyDiagnosticsClick(object sender, RoutedEventArgs e) => await ViewModel.CopyDiagnosticsAsync();

    private async void OnPruneOldClick(object sender, RoutedEventArgs e)
    {
        await RunSerializedDialogAsync(async () =>
        {
            var dialog = new ContentDialog
            {
                XamlRoot = XamlRoot,
                Title = "清理 7 天前日志",
                Content = "将从 logs.db 永久删除 7 天前的日志记录，当前版本、筛选与后续日志不受影响。此操作无法撤销。",
                PrimaryButtonText = "清理",
                CloseButtonText = "取消",
                DefaultButton = ContentDialogButton.Close,
            };
            if (await dialog.ShowAsync() == ContentDialogResult.Primary)
            {
                await ViewModel.PruneOlderThanAsync(7);
            }
        });
    }

    private async void OnInspectRequested(object? sender, NativeLog.StoredLogEntry entry) =>
        await ShowInspectDialogAsync(entry);

    private async void OnDeleteRequested(object? sender, IReadOnlyList<long> ids) =>
        await ShowDeleteDialogAsync(ids);

    private Task ShowInspectDialogAsync(NativeLog.StoredLogEntry entry) => RunSerializedDialogAsync(async () =>
    {
        var builder = new StringBuilder();
        builder.AppendLine($"Log ID: {entry.LogId}");
        builder.AppendLine($"时间: {DateTimeOffset.FromUnixTimeMilliseconds(entry.TsMs).ToLocalTime():yyyy-MM-dd HH:mm:ss.fff}");
        builder.AppendLine($"级别: {entry.Level}");
        builder.AppendLine($"来源: {entry.Source}");
        builder.AppendLine($"模块: {entry.Module}");
        builder.AppendLine($"Trace ID: {entry.TraceId ?? "(无)"}");
        builder.AppendLine($"Profile: {entry.ProfileId ?? "(无)"}");
        builder.AppendLine("消息:");
        builder.AppendLine(entry.Message);
        builder.AppendLine("字段:");
        builder.AppendLine(entry.FieldsJson ?? "(无)");
        var dialog = new ContentDialog
        {
            XamlRoot = XamlRoot,
            Title = "日志记录详情",
            Content = new ScrollViewer
            {
                MaxHeight = 420,
                Content = new TextBox
                {
                    Text = builder.ToString(),
                    IsReadOnly = true,
                    AcceptsReturn = true,
                    TextWrapping = TextWrapping.Wrap,
                    FontFamily = new Microsoft.UI.Xaml.Media.FontFamily("Consolas"),
                },
            },
            CloseButtonText = "关闭",
        };
        await dialog.ShowAsync();
    });

    private Task ShowDeleteDialogAsync(IReadOnlyList<long> ids) => RunSerializedDialogAsync(async () =>
    {
        if (ids.Count == 0) return;
        var dialog = new ContentDialog
        {
            XamlRoot = XamlRoot,
            Title = "删除选中日志",
            Content = $"将从 logs.db 永久删除 {ids.Count} 条选中日志记录。此操作无法撤销，其他设备与 Core 不受影响。",
            PrimaryButtonText = "删除",
            CloseButtonText = "取消",
            DefaultButton = ContentDialogButton.Close,
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary)
        {
            await ViewModel.DeleteEntriesAsync(ids);
        }
    });

    private async Task RunSerializedDialogAsync(Func<Task> showAsync)
    {
        if (!_navigated || XamlRoot is null) return;
        await _dialogGate.WaitAsync();
        try
        {
            if (_navigated && XamlRoot is not null) await showAsync();
        }
        finally
        {
            _dialogGate.Release();
        }
    }
}
