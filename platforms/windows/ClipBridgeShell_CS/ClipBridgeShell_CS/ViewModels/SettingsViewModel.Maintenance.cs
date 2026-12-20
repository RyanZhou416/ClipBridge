using System.Diagnostics;
using System.Text;

using ClipBridgeShell_CS.Core.Services;

using Microsoft.UI.Xaml.Controls;

using NativeCore = global::ClipBridge.Native.Core;
using NativeLog = global::ClipBridge.Native.LogStore;

namespace ClipBridgeShell_CS.ViewModels;

// Maintenance & security actions: GC, account password rotation, data backup
// export/restore, and encrypted identity bundle export/import. Secrets are only
// passed through to Core and are never stored, logged, or echoed back. Also owns
// diagnostics copying, cache cleanup and the data-directory shortcut.
public sealed partial class SettingsViewModel
{
    private int _gcScopeIndex;
    private bool _maintenanceBusy;
    private string _maintenanceStatusText = string.Empty;
    private bool _includeBlobs = true;
    private string _diagnosticsCoreState = string.Empty;
    private string _diagnosticsPathsSummary = string.Empty;
    private string _diagnosticsHotkeyState = string.Empty;
    private string _diagnosticsLogStats = string.Empty;
    public int GcScopeIndex
    {
        get => _gcScopeIndex;
        set => SetProperty(ref _gcScopeIndex, value);
    }
    public bool IncludeBlobs
    {
        get => _includeBlobs;
        set
        {
            if (SetProperty(ref _includeBlobs, value)) OnPropertyChanged(nameof(IncludeBlobsChecked));
        }
    }
    public bool? IncludeBlobsChecked
    {
        get => _includeBlobs;
        set
        {
            var next = value ?? false;
            if (next == _includeBlobs) return;
            IncludeBlobs = next;
        }
    }

    public string MaintenanceStatusText
    {
        get => _maintenanceStatusText;
        private set => SetProperty(ref _maintenanceStatusText, value);
    }
    public string DiagnosticsCoreState
    {
        get => _diagnosticsCoreState;
        private set => SetProperty(ref _diagnosticsCoreState, value);
    }
    public string DiagnosticsPathsSummary
    {
        get => _diagnosticsPathsSummary;
        private set => SetProperty(ref _diagnosticsPathsSummary, value);
    }
    public string DiagnosticsHotkeyState
    {
        get => _diagnosticsHotkeyState;
        private set => SetProperty(ref _diagnosticsHotkeyState, value);
    }
    public string DiagnosticsLogStats
    {
        get => _diagnosticsLogStats;
        private set => SetProperty(ref _diagnosticsLogStats, value);
    }
    public bool CanRunMaintenance => IsCoreReady && !_maintenanceBusy;
    public async Task RunGcAsync()
    {
        if (!CanRunMaintenance) return;
        SetMaintenanceBusy(true);
        MaintenanceStatusText = "正在执行垃圾回收…";
        try
        {
            var scope = (NativeCore.GcScope)Math.Clamp(_gcScopeIndex, 0, 4);
            var report = await Core.TriggerGcAsync(scope).ConfigureAwait(true);
            var builder = new StringBuilder();
            builder.Append($"GC 释放 {TransferTaskItemView.FormatBytes(report.TotalBytesFreed)}，用时 {report.ElapsedMs} ms。");
            foreach (var item in report.Scopes)
            {
                builder.AppendLine();
                builder.Append($"  {item.Scope}: 释放 {TransferTaskItemView.FormatBytes(item.BytesFreed)}，"
                    + $"淘汰 {item.BlobsEvicted}，删除 {item.BlobsDeleted}，墓碑 {item.ItemsTombstoned}，"
                    + $"清理墓碑 {item.TombstonesPurged}，暂存 {item.StagingFilesRemoved}。");
            }
            MaintenanceStatusText = builder.ToString();
        }
        catch (Exception error)
        {
            MaintenanceStatusText = "GC 失败: " + DevicesViewModel.DescribeCoreError(error);
        }
        finally
        {
            SetMaintenanceBusy(false);
        }
    }
    public async Task<bool> ChangePasswordAsync(
        string oldPassword, string newPassword, string confirmation)
    {
        if (!CanRunMaintenance) return false;
        if (string.IsNullOrEmpty(oldPassword) || string.IsNullOrEmpty(newPassword))
        {
            MaintenanceStatusText = "请输入旧口令和新口令。";
            return false;
        }
        if (!string.Equals(newPassword, confirmation, StringComparison.Ordinal))
        {
            MaintenanceStatusText = "两次输入的新口令不一致。";
            return false;
        }
        SetMaintenanceBusy(true);
        MaintenanceStatusText = "正在更新账号口令…";
        try
        {
            var profileId = Core.ProfileId;
            var hadSaved = false;
            if (profileId is not null)
            {
                try
                {
                    hadSaved = _unlockStore.LoadAccountPassword(profileId) is { Length: > 0 };
                }
                catch (Exception)
                {
                    hadSaved = false;
                }
            }
            var outcome = await Core.RotateAccountPasswordAsync(
                new NativeCore.RotatePasswordRequest(oldPassword, newPassword)).ConfigureAwait(true);
            var saved = false;
            if (hadSaved && profileId is not null)
            {
                try
                {
                    _unlockStore.SaveAccountPassword(profileId, newPassword);
                    saved = true;
                }
                catch (Exception)
                {
                    saved = false;
                }
            }
            MaintenanceStatusText = (hadSaved && !saved
                    ? "账号口令已更新，但本机保存的解锁凭据同步失败；请锁定后重新用新口令解锁。"
                    : "账号口令已更新。")
                + $"（AccountKey epoch {outcome.AccountKeyEpoch}，重包裹 Space {outcome.RewrappedSpaces}）";
            return true;
        }
        catch (Exception error)
        {
            MaintenanceStatusText = "修改口令失败: " + DevicesViewModel.DescribeCoreError(error);
            return false;
        }
        finally
        {
            SetMaintenanceBusy(false);
        }
    }
    public async Task ExportDataBackupAsync(string destinationDir, bool includeBlobs, string? passphrase)
    {
        if (!CanRunMaintenance) return;
        if (string.IsNullOrWhiteSpace(destinationDir) || !Directory.Exists(destinationDir))
        {
            MaintenanceStatusText = "请选择一个已存在的空目录作为备份目标。";
            return;
        }
        try
        {
            if (Directory.EnumerateFileSystemEntries(destinationDir).Any())
            {
                MaintenanceStatusText = "备份目标目录必须为空目录。";
                return;
            }
        }
        catch (Exception error)
        {
            MaintenanceStatusText = $"无法访问备份目标目录（{error.GetType().Name}）。";
            return;
        }
        var secret = string.IsNullOrWhiteSpace(passphrase) ? null : passphrase;
        SetMaintenanceBusy(true);
        MaintenanceStatusText = "正在导出数据备份…";
        try
        {
            var receipt = await Core.ExportDataBackupAsync(
                new NativeCore.ExportBackupRequest(destinationDir, includeBlobs, secret)).ConfigureAwait(true);
            MaintenanceStatusText = $"数据备份已导出：{receipt.FilesWritten} 个文件，"
                + $"{TransferTaskItemView.FormatBytes(receipt.BytesWritten)}，包含 {receipt.BlobsIncluded} 个对象；"
                + $"清单 BLAKE3 {receipt.ManifestBlake3Hex}。";
        }
        catch (Exception error)
        {
            MaintenanceStatusText = "导出数据备份失败: " + DevicesViewModel.DescribeCoreError(error);
        }
        finally
        {
            SetMaintenanceBusy(false);
        }
    }

    public async Task RestoreDataBackupAsync(string sourceDir, string? passphrase)
    {
        if (!CanRunMaintenance) return;
        if (string.IsNullOrWhiteSpace(sourceDir) || !Directory.Exists(sourceDir))
        {
            MaintenanceStatusText = "请选择要恢复的数据备份目录。";
            return;
        }

        var secret = string.IsNullOrWhiteSpace(passphrase) ? null : passphrase;
        SetMaintenanceBusy(true);
        MaintenanceStatusText = "正在恢复数据备份…";
        try
        {
            var receipt = await Core.RestoreDataBackupAsync(
                new NativeCore.RestoreBackupRequest(sourceDir, secret)).ConfigureAwait(true);
            MaintenanceStatusText = FormatReceipt(
                "数据备份已恢复",
                receipt,
                "恢复后本机成为新的设备身份，原信任关系不延续。");
        }
        catch (Exception error)
        {
            MaintenanceStatusText = "恢复数据备份失败: " + DevicesViewModel.DescribeCoreError(error);
        }
        finally
        {
            SetMaintenanceBusy(false);
        }
    }

    public async Task ExportIdentityBundleAsync(string destinationFile, string passphrase)
    {
        if (!CanRunMaintenance) return;
        if (string.IsNullOrWhiteSpace(destinationFile))
        {
            MaintenanceStatusText = "请选择身份迁移包的目标文件。";
            return;
        }

        if (string.IsNullOrWhiteSpace(passphrase))
        {
            MaintenanceStatusText = "导出身份迁移包需要迁移口令。";
            return;
        }

        SetMaintenanceBusy(true);
        MaintenanceStatusText = "正在导出身份迁移包…";
        try
        {
            var receipt = await Core.ExportIdentityBundleAsync(
                new NativeCore.ExportIdentityRequest(destinationFile, passphrase)).ConfigureAwait(true);
            MaintenanceStatusText = $"身份迁移包已导出到 {receipt.DestinationFile}"
                + $"（{TransferTaskItemView.FormatBytes(receipt.BytesWritten)}，包含 {receipt.BlobsIncluded} 个对象，"
                + $"清单 BLAKE3 {receipt.ManifestBlake3Hex}）。迁移口令不会被保存。";
        }
        catch (Exception error)
        {
            MaintenanceStatusText = "导出身份迁移包失败: " + DevicesViewModel.DescribeCoreError(error);
        }
        finally
        {
            SetMaintenanceBusy(false);
        }
    }

    public async Task ImportIdentityBundleAsync(string sourceFile, string passphrase)
    {
        if (!CanRunMaintenance) return;
        if (string.IsNullOrWhiteSpace(sourceFile) || !File.Exists(sourceFile))
        {
            MaintenanceStatusText = "请选择要导入的 .cbid 身份迁移包。";
            return;
        }

        if (string.IsNullOrWhiteSpace(passphrase))
        {
            MaintenanceStatusText = "导入身份迁移包需要迁移口令。";
            return;
        }

        SetMaintenanceBusy(true);
        MaintenanceStatusText = "正在导入身份迁移包…";
        try
        {
            var receipt = await Core.ImportIdentityBundleAsync(
                new NativeCore.ImportIdentityRequest(sourceFile, passphrase)).ConfigureAwait(true);
            MaintenanceStatusText = FormatReceipt(
                "身份迁移包已导入",
                receipt,
                "设备身份已替换；原 EndpointId 与信任关系延续。");
        }
        catch (Exception error)
        {
            MaintenanceStatusText = "导入身份迁移包失败: " + DevicesViewModel.DescribeCoreError(error);
        }
        finally
        {
            SetMaintenanceBusy(false);
        }
    }

    public async Task ClearLocalCacheAsync()
    {
        if (!CanRunMaintenance) return;
        SetMaintenanceBusy(true);
        MaintenanceStatusText = "正在清理本地缓存…";
        try
        {
            var report = await Core.TriggerGcAsync(NativeCore.GcScope.Cache).ConfigureAwait(true);
            MaintenanceStatusText = $"本地缓存已清理：释放 {TransferTaskItemView.FormatBytes(report.TotalBytesFreed)}。";
        }
        catch (Exception error)
        {
            MaintenanceStatusText = "清理本地缓存失败: " + DevicesViewModel.DescribeCoreError(error);
        }
        finally
        {
            SetMaintenanceBusy(false);
        }
    }

    public Task OpenDataDirectoryAsync()
    {
        try
        {
            var path = _paths.DataRoot;
            if (!Directory.Exists(path))
            {
                SetBanner("数据目录不存在", path, InfoBarSeverity.Warning);
                return Task.CompletedTask;
            }
            Process.Start(new ProcessStartInfo { FileName = path, UseShellExecute = true });
        }
        catch (Exception error)
        {
            SetBanner("无法打开数据目录", $"{error.GetType().Name}: {error.Message}", InfoBarSeverity.Warning);
        }
        return Task.CompletedTask;
    }

    public async Task CopyDiagnosticsAsync()
    {
        NativeLog.LogStats? stats = null;
        try
        {
            stats = _logStore.Stats();
        }
        catch (Exception)
        {
            // Diagnostics still copy when the log store cannot report stats.
        }

        var version = typeof(SettingsViewModel).Assembly.GetName().Version?.ToString() ?? "unknown";
        var summary = LogExportFormatter.BuildDiagnosticsSummary(
            version,
            Core.ProfileId ?? "(none)",
            Core.EndpointId ?? "(none)",
            Core.State.ToString(),
            _policyStore.Current,
            stats);
        summary += App.GetService<Services.DiagnosticsLedgerService>().BuildHumanSummarySection();
        var result = await _clipboard.WriteInternalTextAsync(summary).ConfigureAwait(true);
        if (result.Succeeded)
        {
            SetBanner(
                "已复制诊断信息",
                "诊断信息已复制（内部写入，不产生剪贴板历史）。",
                InfoBarSeverity.Informational);
        }
        else
        {
            SetBanner("复制失败", result.ErrorMessage ?? "无法写入剪贴板。", InfoBarSeverity.Warning);
        }
    }

    private void SetMaintenanceBusy(bool busy)
    {
        _maintenanceBusy = busy;
        OnPropertyChanged(nameof(CanRunMaintenance));
    }

    private void RefreshDiagnostics()
    {
        var appVersion = typeof(SettingsViewModel).Assembly.GetName().Version?.ToString() ?? "unknown";
        DiagnosticsCoreState =
            $"CoreState: {Core.State} · Core {CoreVersionText} · App {appVersion} · Profile {Core.ProfileId ?? "(none)"}";
        var portable = _paths.IsPortable ? Environment.NewLine + "portable: true" : string.Empty;
        DiagnosticsPathsSummary =
            $"data_root: {_paths.DataRoot}{Environment.NewLine}"
            + $"log_dir: {_paths.LogDir}{Environment.NewLine}"
            + $"app_data_dir: {_paths.AppDataDir}{portable}";
        RefreshHotkeyDiagnostic();
        DiagnosticsLogStats = ReadLogStats();
    }

    private void RefreshHotkeyDiagnostic()
    {
        var hotkey = _settings.Current.HotkeyToggleQuickPaste;
        DiagnosticsHotkeyState = _quickPaste.IsHotkeyRegistered
            ? $"HotkeyState: Registered ({hotkey})"
            : $"HotkeyState: NotRegistered/Conflict ({hotkey})";
    }

    private string ReadLogStats()
    {
        try
        {
            var stats = _logStore.Stats();
            return $"LogStore: {(_logStore.IsAvailable ? "Available" : "Unavailable")}"
                + $" · rows={stats.TotalRows} · db_bytes={stats.DbBytes}"
                + $" · dropped={stats.DroppedTotal} · flush_failures={stats.FlushFailures}";
        }
        catch (Exception error)
        {
            return $"LogStore: Unavailable ({error.GetType().Name})";
        }
    }

    private static string FormatReceipt(string prefix, NativeCore.MaintenanceReceipt receipt, string detail)
    {
        var message = string.IsNullOrWhiteSpace(receipt.Message) ? string.Empty : " " + receipt.Message.Trim();
        return receipt.RestartRequired
            ? $"{prefix}（Profile {receipt.ProfileId}）。请立即重启应用以重新打开 Core。{detail}{message}"
            : $"{prefix}（Profile {receipt.ProfileId}）。{detail}{message}";
    }
}
