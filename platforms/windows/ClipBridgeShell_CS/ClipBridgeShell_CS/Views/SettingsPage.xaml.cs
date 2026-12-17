using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

using Windows.Storage.Pickers;

namespace ClipBridgeShell_CS.Views;

public sealed partial class SettingsPage : Page
{
    private readonly SemaphoreSlim _dialogGate = new(1, 1);
    private bool _unloaded;

    public SettingsPage()
    {
        ViewModel = App.GetService<SettingsViewModel>();
        InitializeComponent();
        Unloaded += OnUnloaded;
    }

    public SettingsViewModel ViewModel
    {
        get;
    }

    private void OnUnloaded(object sender, RoutedEventArgs e)
    {
        _unloaded = true;
        ViewModel.Dispose();
    }

    private void OnBannerClosed(InfoBar sender, InfoBarClosedEventArgs args) => ViewModel.DismissBanner();

    private async void OnLockClick(object sender, RoutedEventArgs e)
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

    private async void OnApplyLimitsClick(object sender, RoutedEventArgs e) => await ViewModel.ApplyLimitsAsync();

    private async void OnPickDownloadDirClick(object sender, RoutedEventArgs e)
    {
        var path = await PickFolderAsync(PickerLocationId.Downloads);
        if (!string.IsNullOrWhiteSpace(path)) await ViewModel.SetDownloadDirAsync(path);
    }

    private async void OnApplyNetworkClick(object sender, RoutedEventArgs e) => await ViewModel.ApplyNetworkAsync();

    private async void OnApplyStorageClick(object sender, RoutedEventArgs e) => await ViewModel.ApplyStorageAsync();

    private async void OnSaveHotkeyClick(object sender, RoutedEventArgs e) => await ViewModel.SaveHotkeyAsync();

    private async void OnCopyDiagnosticsClick(object sender, RoutedEventArgs e) => await ViewModel.CopyDiagnosticsAsync();

    private async void OnRunGcClick(object sender, RoutedEventArgs e)
    {
        await RunSerializedDialogAsync(async () =>
        {
            var dialog = new ContentDialog
            {
                XamlRoot = XamlRoot,
                Title = "执行垃圾回收？",
                Content = "将按 Core GC 配额清理可回收缓存；不影响传输任务暂存与历史元数据。",
                PrimaryButtonText = "执行",
                CloseButtonText = "取消",
                DefaultButton = ContentDialogButton.Close,
            };
            if (await dialog.ShowAsync() == ContentDialogResult.Primary)
            {
                await ViewModel.RunGcAsync();
            }
        });
    }

    private async void OnChangePasswordClick(object sender, RoutedEventArgs e)
    {
        await ViewModel.ChangePasswordAsync(
            OldPasswordBox.Password,
            NewPasswordBox.Password,
            ConfirmPasswordBox.Password);
        OldPasswordBox.Password = string.Empty;
        NewPasswordBox.Password = string.Empty;
        ConfirmPasswordBox.Password = string.Empty;
    }

    private async void OnExportBackupClick(object sender, RoutedEventArgs e)
    {
        var path = await PickFolderAsync(PickerLocationId.DocumentsLibrary);
        if (string.IsNullOrWhiteSpace(path)) return;
        await ViewModel.ExportDataBackupAsync(path, ViewModel.IncludeBlobs, BackupPassphraseBox.Password);
        BackupPassphraseBox.Password = string.Empty;
    }

    private async void OnRestoreBackupClick(object sender, RoutedEventArgs e)
    {
        var path = await PickFolderAsync(PickerLocationId.DocumentsLibrary);
        if (string.IsNullOrWhiteSpace(path)) return;
        await RunSerializedDialogAsync(async () =>
        {
            var dialog = new ContentDialog
            {
                XamlRoot = XamlRoot,
                Title = "恢复数据备份？",
                Content = "将用所选备份覆盖当前 Profile 数据。恢复到新机/新 Profile 会成为新的设备身份，原信任关系不延续。此操作不可撤销。",
                PrimaryButtonText = "恢复",
                CloseButtonText = "取消",
                DefaultButton = ContentDialogButton.Close,
            };
            if (await dialog.ShowAsync() == ContentDialogResult.Primary)
            {
                await ViewModel.RestoreDataBackupAsync(path, BackupPassphraseBox.Password);
                BackupPassphraseBox.Password = string.Empty;
            }
        });
    }

    private async void OnExportIdentityClick(object sender, RoutedEventArgs e)
    {
        if (App.MainWindow is not { } window) return;
        var picker = new FileSavePicker
        {
            SuggestedStartLocation = PickerLocationId.DocumentsLibrary,
            SuggestedFileName = "clipbridge-identity",
        };
        picker.FileTypeChoices.Add("ClipBridge identity bundle", new List<string> { ".cbid" });
        InitializePicker(picker, window);
        var file = await picker.PickSaveFileAsync();
        if (file is null) return;
        await ViewModel.ExportIdentityBundleAsync(file.Path, IdentityPassphraseBox.Password);
        IdentityPassphraseBox.Password = string.Empty;
    }

    private async void OnImportIdentityClick(object sender, RoutedEventArgs e)
    {
        if (App.MainWindow is not { } window) return;
        var picker = new FileOpenPicker
        {
            SuggestedStartLocation = PickerLocationId.DocumentsLibrary,
            ViewMode = PickerViewMode.List,
        };
        picker.FileTypeFilter.Add(".cbid");
        InitializePicker(picker, window);
        var file = await picker.PickSingleFileAsync();
        if (file is null) return;
        await RunSerializedDialogAsync(async () =>
        {
            var dialog = new ContentDialog
            {
                XamlRoot = XamlRoot,
                Title = "导入身份迁移包？",
                Content = "将覆盖当前设备身份（DeviceKey 与 Profile）；导入成功后沿用原 EndpointId 与信任关系。需要迁移口令，且口令不会被保存。",
                PrimaryButtonText = "导入并覆盖",
                CloseButtonText = "取消",
                DefaultButton = ContentDialogButton.Close,
            };
            if (await dialog.ShowAsync() == ContentDialogResult.Primary)
            {
                await ViewModel.ImportIdentityBundleAsync(file.Path, IdentityPassphraseBox.Password);
                IdentityPassphraseBox.Password = string.Empty;
            }
        });
    }

    private async Task<string?> PickFolderAsync(PickerLocationId startLocation)
    {
        if (App.MainWindow is not { } window) return null;
        try
        {
            var picker = new FolderPicker { SuggestedStartLocation = startLocation };
            picker.FileTypeFilter.Add("*");
            InitializePicker(picker, window);
            var folder = await picker.PickSingleFolderAsync();
            return folder?.Path;
        }
        catch (Exception)
        {
            return null;
        }
    }

    private static void InitializePicker(object picker, Window window) =>
        WinRT.Interop.InitializeWithWindow.Initialize(
            picker, WinRT.Interop.WindowNative.GetWindowHandle(window));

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
}
