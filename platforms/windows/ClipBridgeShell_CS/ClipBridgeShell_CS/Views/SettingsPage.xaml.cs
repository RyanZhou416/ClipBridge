using ClipBridgeShell_CS.Core.ViewLogic;
using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;

using Windows.Storage.Pickers;
using Windows.System;
using Windows.UI.Core;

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

    private async void OnApplyLimitsClick(object sender, RoutedEventArgs e) =>
        await ViewModel.ApplyLimitsAndRetentionAsync();

    private async void OnApplyHotkeyClick(object sender, RoutedEventArgs e) =>
        await ViewModel.SaveHotkeyAsync();

    private void OnHotkeyRecordToggleClick(object sender, RoutedEventArgs e)
    {
        if (HotkeyRecordToggle.IsChecked == true)
        {
            HotkeyInputBox.Focus(FocusState.Programmatic);
        }
    }

    private void OnHotkeyBoxPreviewKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (HotkeyRecordToggle.IsChecked != true)
        {
            return;
        }

        if (e.Key == VirtualKey.Escape)
        {
            HotkeyRecordToggle.IsChecked = false;
            e.Handled = true;
            return;
        }

        var ctrl = InputKeyboardSource.GetKeyStateForCurrentThread(VirtualKey.Control).HasFlag(CoreVirtualKeyStates.Down);
        var alt = InputKeyboardSource.GetKeyStateForCurrentThread(VirtualKey.Menu).HasFlag(CoreVirtualKeyStates.Down);
        var shift = InputKeyboardSource.GetKeyStateForCurrentThread(VirtualKey.Shift).HasFlag(CoreVirtualKeyStates.Down);
        var win = InputKeyboardSource.GetKeyStateForCurrentThread(VirtualKey.LeftWindows).HasFlag(CoreVirtualKeyStates.Down)
            || InputKeyboardSource.GetKeyStateForCurrentThread(VirtualKey.RightWindows).HasFlag(CoreVirtualKeyStates.Down);
        var formatted = HotkeyPolicy.TryFormatVirtualKey(ctrl, alt, shift, win, (int)e.Key);
        if (formatted is null)
        {
            return;
        }

        ViewModel.HotkeyInput = formatted;
        HotkeyRecordToggle.IsChecked = false;
        e.Handled = true;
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

    private async void OnCopyDiagnosticsClick(object sender, RoutedEventArgs e) =>
        await ViewModel.CopyDiagnosticsAsync();

    private async void OnExportDiagnosticsZipClick(object sender, RoutedEventArgs e)
    {
        if (App.MainWindow is null) return;
        var picker = new FileSavePicker
        {
            SuggestedFileName = $"clipbridge-diagnostics-{DateTimeOffset.Now:yyyyMMdd-HHmmss}",
            DefaultFileExtension = ".zip",
        };
        picker.FileTypeChoices.Add("ClipBridge Zero-PII Diagnostics Archive", new List<string> { ".zip" });
        InitializePicker(picker, App.MainWindow);
        var file = await picker.PickSaveFileAsync();
        if (file is not null)
        {
            await ViewModel.ExportDiagnosticsBundleAsync(file.Path);
        }
    }

    private async void OnVerifyUpdateManifestClick(object sender, RoutedEventArgs e)
    {
        if (App.MainWindow is null) return;
        var manifestPicker = new FileOpenPicker();
        manifestPicker.FileTypeFilter.Add(".json");
        InitializePicker(manifestPicker, App.MainWindow);
        var manifestFile = await manifestPicker.PickSingleFileAsync();
        if (manifestFile is null) return;

        var keyPicker = new FileOpenPicker();
        keyPicker.FileTypeFilter.Add(".pem");
        InitializePicker(keyPicker, App.MainWindow);
        var keyFile = await keyPicker.PickSingleFileAsync();
        if (keyFile is null) return;

        await ViewModel.VerifyUpdateManifestFileAsync(manifestFile.Path, keyFile.Path);
    }
    private async void OnOpenDataDirectoryClick(object sender, RoutedEventArgs e) =>
        await ViewModel.OpenDataDirectoryAsync();

    private async void OnExportPreferencesClick(object sender, RoutedEventArgs e)
    {
        if (App.MainWindow is null) return;
        var picker = new Windows.Storage.Pickers.FileSavePicker
        {
            SuggestedFileName = "clipbridge-preferences",
            DefaultFileExtension = ".json",
        };
        picker.FileTypeChoices.Add("ClipBridge Preferences", new List<string> { ".json" });
        InitializePicker(picker, App.MainWindow);
        var file = await picker.PickSaveFileAsync();
        if (file is not null)
        {
            await ViewModel.ExportPreferencesToFileAsync(file.Path);
        }
    }

    private async void OnImportPreferencesClick(object sender, RoutedEventArgs e)
    {
        if (App.MainWindow is null) return;
        var picker = new Windows.Storage.Pickers.FileOpenPicker();
        picker.FileTypeFilter.Add(".json");
        InitializePicker(picker, App.MainWindow);
        var file = await picker.PickSingleFileAsync();
        if (file is not null)
        {
            await ViewModel.ImportPreferencesFromFileAsync(file.Path);
        }
    }

    private async void OnClearCacheClick(object sender, RoutedEventArgs e)
    {
        var result = await ConfirmAsync(
            ViewModel.Localize("Settings_DeleteCacheConfirm_Title", "清理本地缓存？", "Clear local cache?"),
            ViewModel.Localize(
                "Settings_ClearLocalCacheConfirm_Content",
                "将清理 Core 可回收的缓存与临时文件，不影响历史元数据与传输任务。",
                "Reclaims reclaimable Core cache and temporary files; history metadata and transfer staging are untouched."),
            ViewModel.Localize("Settings_DeleteCacheConfirm_Primary", "清理", "Clear"),
            ViewModel.Localize("Settings_BackgroundImage_Cancel", "取消", "Cancel"));
        if (result != ContentDialogResult.Primary) return;
        await ViewModel.ClearLocalCacheAsync();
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
        var result = await ConfirmAsync(
            ViewModel.Localize("Settings_RestoreBackupConfirm_Title", "恢复数据备份？", "Restore data backup?"),
            ViewModel.Localize(
                "Settings_RestoreDataBackupConfirm_Content",
                "将用所选备份覆盖当前 Profile 数据。恢复到新机/新 Profile 会成为新的设备身份，原信任关系不延续。此操作不可撤销。",
                "The selected backup will replace the current Profile data. Restoring on a new device or profile creates a new device identity; trust does not carry over. This cannot be undone."),
            ViewModel.Localize("Settings_RestoreBackupConfirm_Primary", "恢复", "Restore"),
            ViewModel.Localize("Settings_RestoreBackupConfirm_Secondary", "取消", "Cancel"));
        if (result != ContentDialogResult.Primary) return;
        await ViewModel.RestoreDataBackupAsync(path, BackupPassphraseBox.Password);
        BackupPassphraseBox.Password = string.Empty;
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
        var result = await ConfirmAsync(
            ViewModel.Localize("Settings_ImportIdentityConfirm_Title", "导入身份迁移包？", "Import identity bundle?"),
            ViewModel.Localize(
                "Settings_ImportIdentityConfirm_Content",
                "将覆盖当前设备身份（DeviceKey 与 Profile）；导入成功后沿用原 EndpointId 与信任关系。需要迁移口令，且口令不会被保存。",
                "The current device identity (DeviceKey and Profile) will be replaced; the original EndpointId and trust relationships continue after a successful import. A migration passphrase is required and is never saved."),
            ViewModel.Localize("Settings_ImportIdentityConfirm_Primary", "导入并覆盖", "Import and overwrite"),
            ViewModel.Localize("Settings_BackgroundImage_Cancel", "取消", "Cancel"));
        if (result != ContentDialogResult.Primary) return;
        await ViewModel.ImportIdentityBundleAsync(file.Path, IdentityPassphraseBox.Password);
        IdentityPassphraseBox.Password = string.Empty;
    }

    private async void OnSelectBackgroundImageClick(object sender, RoutedEventArgs e)
    {
        if (App.MainWindow is not { } window) return;
        try
        {
            var picker = new FileOpenPicker
            {
                ViewMode = PickerViewMode.Thumbnail,
                SuggestedStartLocation = PickerLocationId.PicturesLibrary,
            };
            foreach (var extension in new[] { ".jpg", ".jpeg", ".png", ".webp", ".bmp" })
            {
                picker.FileTypeFilter.Add(extension);
            }
            InitializePicker(picker, window);
            var file = await picker.PickSingleFileAsync();
            if (file is null) return;

            var folder = ViewModel.BackgroundImagesDirectory;
            Directory.CreateDirectory(folder);
            var destination = Path.Combine(
                folder,
                $"background_{DateTime.UtcNow.Ticks}{Path.GetExtension(file.Path)}");
            File.Copy(file.Path, destination, overwrite: true);
            if (!await ViewModel.SetBackgroundImageAsync(destination))
            {
                try { File.Delete(destination); } catch (Exception) { }
            }
        }
        catch (Exception error)
        {
            await ShowMessageAsync(
                ViewModel.Localize("Settings_BackgroundImage_Error_Title", "设置背景图片失败", "Failed to set background image"),
                error.Message);
        }
    }

    private async void OnResetBackgroundImageClick(object sender, RoutedEventArgs e)
    {
        var result = await ConfirmAsync(
            ViewModel.Localize("Settings_BackgroundImage_ResetConfirm_Title", "重置背景图片", "Reset background image"),
            ViewModel.Localize(
                "Settings_BackgroundImage_ResetConfirm_Content",
                "确定要将背景图片重置为默认图片吗？当前自定义图片将被删除。",
                "Reset to the default background? The current custom image will be removed."),
            ViewModel.Localize("Settings_BackgroundImage_ResetConfirm_Primary", "重置", "Reset"),
            ViewModel.Localize("Settings_BackgroundImage_ResetConfirm_Secondary", "取消", "Cancel"));
        if (result != ContentDialogResult.Primary) return;
        await ViewModel.ResetBackgroundImageAsync();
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

    private async Task<ContentDialogResult> ConfirmAsync(string title, string content, string primary, string close)
    {
        if (_unloaded || XamlRoot is null) return ContentDialogResult.None;
        await _dialogGate.WaitAsync();
        try
        {
            if (_unloaded || XamlRoot is null) return ContentDialogResult.None;
            var dialog = new ContentDialog
            {
                XamlRoot = XamlRoot,
                Title = title,
                Content = content,
                PrimaryButtonText = primary,
                CloseButtonText = close,
                DefaultButton = ContentDialogButton.Close,
            };
            return await dialog.ShowAsync();
        }
        finally
        {
            _dialogGate.Release();
        }
    }

    private async Task ShowMessageAsync(string title, string message)
    {
        if (_unloaded || XamlRoot is null) return;
        await _dialogGate.WaitAsync();
        try
        {
            if (_unloaded || XamlRoot is null) return;
            var dialog = new ContentDialog
            {
                XamlRoot = XamlRoot,
                Title = title,
                Content = message,
                CloseButtonText = "OK",
            };
            await dialog.ShowAsync();
        }
        finally
        {
            _dialogGate.Release();
        }
    }

    private static void InitializePicker(object picker, Window window) =>
        WinRT.Interop.InitializeWithWindow.Initialize(
            picker, WinRT.Interop.WindowNative.GetWindowHandle(window));
}
