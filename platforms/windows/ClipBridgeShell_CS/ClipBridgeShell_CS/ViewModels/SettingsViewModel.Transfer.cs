using System.Text;

using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Models;

using Microsoft.UI.Xaml.Controls;

namespace ClipBridgeShell_CS.ViewModels;

public sealed partial class SettingsViewModel
{
    public bool EnableLocalMcp
    {
        get => _settings.Current.EnableLocalMcp;
        set
        {
            if (value == _settings.Current.EnableLocalMcp) return;
            var updated = value
                ? _settings.Current with
                {
                    EnableLocalMcp = true
                }
                : _settings.Current with
                {
                    EnableLocalMcp = false,
                    LocalMcpAllowWrite = false
                };
            _ = SaveLocalMcpPreferencesAsync(updated);
        }
    }

    public bool LocalMcpAllowWrite
    {
        get => _settings.Current.EnableLocalMcp && _settings.Current.LocalMcpAllowWrite;
        set
        {
            var effective = _settings.Current.EnableLocalMcp && value;
            if (effective == _settings.Current.LocalMcpAllowWrite) return;
            _ = SaveLocalMcpPreferencesAsync(_settings.Current with { LocalMcpAllowWrite = effective });
        }
    }

    private async Task SaveLocalMcpPreferencesAsync(HostPreferences updated)
    {
        await _settings.SaveAsync(updated).ConfigureAwait(true);
        OnPropertyChanged(nameof(EnableLocalMcp));
        OnPropertyChanged(nameof(LocalMcpAllowWrite));
    }

    public async Task ExportPreferencesToFileAsync(string filePath)
    {
        if (string.IsNullOrWhiteSpace(filePath))
        {
            return;
        }

        try
        {
            var portable = ToPortable(_settings.Current);
            var json = SettingsTransfer.SerializeExport(portable);
            await AtomicFileWriter.WriteAllTextAtomicAsync(
                filePath,
                json,
                new UTF8Encoding(encoderShouldEmitUTF8Identifier: false)).ConfigureAwait(true);
            SetBanner(
                Localize("Settings_TransferExport_SuccessTitle", "已导出偏好设置", "Preferences exported"),
                Localize(
                    "Settings_TransferExport_SuccessDetail",
                    "已安全导出界面与操作偏好（已自动剥离本机路径、设备备注与安全开关）。",
                    "Exported portable preferences (machine-local paths, peer notes, and security toggles were automatically excluded)."),
                InfoBarSeverity.Success);
        }
        catch (Exception ex)
        {
            SetBanner(
                Localize("Settings_TransferExport_FailTitle", "导出偏好设置失败", "Export failed"),
                ex.Message,
                InfoBarSeverity.Error);
        }
    }

    public async Task ImportPreferencesFromFileAsync(string filePath)
    {
        if (string.IsNullOrWhiteSpace(filePath))
        {
            return;
        }

        try
        {
            var info = new FileInfo(filePath);
            if (!info.Exists)
            {
                throw new FileNotFoundException("Preference file not found.", filePath);
            }

            if (info.Length > SettingsTransfer.MaxImportBytes)
            {
                throw new InvalidDataException($"File exceeds maximum allowed size ({SettingsTransfer.MaxImportBytes} bytes).");
            }

            var json = await File.ReadAllTextAsync(filePath, Encoding.UTF8).ConfigureAwait(true);
            var merged = SettingsTransfer.DeserializeImport(json, ToPortable(_settings.Current));
            var updated = FromPortable(merged, _settings.Current);

            await _settings.SaveAsync(updated).ConfigureAwait(true);
            await _themeSelector.SetThemeAsync(updated.Theme).ConfigureAwait(true);
            await _localization.SetLanguageAsync(updated.Language).ConfigureAwait(true);
            RefreshPreferenceProperties();

            SetBanner(
                Localize("Settings_TransferImport_SuccessTitle", "已导入偏好设置", "Preferences imported"),
                Localize(
                    "Settings_TransferImport_SuccessDetail",
                    "已应用导入的界面与操作偏好，本机路径与安全设置保持不变。",
                    "Applied portable preferences while keeping machine-local paths and security settings intact."),
                InfoBarSeverity.Success);
        }
        catch (Exception ex)
        {
            SetBanner(
                Localize("Settings_TransferImport_FailTitle", "导入偏好设置失败", "Import failed"),
                ex.Message,
                InfoBarSeverity.Error);
        }
    }

    public async Task ExportDiagnosticsBundleAsync(string zipFilePath)
    {
        if (string.IsNullOrWhiteSpace(zipFilePath))
        {
            return;
        }

        try
        {
            var version = typeof(SettingsViewModel).Assembly.GetName().Version?.ToString() ?? "0.1.0";
            var summary = LogExportFormatter.BuildDiagnosticsSummary(
                version,
                Core.ProfileId ?? "(none)",
                Core.EndpointId ?? "(none)",
                Core.State.ToString(),
                _policyStore.Current,
                TryGetLogStats());
            summary += App.GetService<Services.DiagnosticsLedgerService>().BuildHumanSummarySection();
            var samples = App.GetService<Services.TelemetrySamplerService>().GetSamplesSnapshot();
            var zipBytes = DiagnosticsBundleBuilder.BuildZipBytes(new DiagnosticsBundleInput(
                AppVersion: version,
                DiagnosticsSummaryText: summary,
                Preferences: ToPortable(_settings.Current),
                TelemetrySamples: samples));
            await AtomicFileWriter.WriteAllBytesAtomicAsync(zipFilePath, zipBytes).ConfigureAwait(true);
            SetBanner(
                Localize("Settings_DiagBundle_SuccessTitle", "已导出脱敏诊断包", "Diagnostics ZIP exported"),
                Localize(
                    "Settings_DiagBundle_SuccessDetail",
                    "已打包 Zero-PII 诊断 ZIP（仅含脱敏偏好、指标账本与遥测样本，不含剪贴板内容或密钥）。",
                    "Exported Zero-PII diagnostics ZIP (redacted preferences, numeric ledger, and telemetry samples only)."),
                InfoBarSeverity.Success);
        }
        catch (Exception ex)
        {
            SetBanner(
                Localize("Settings_DiagBundle_FailTitle", "导出诊断包失败", "Diagnostics export failed"),
                ex.Message,
                InfoBarSeverity.Error);
        }
    }

    public async Task VerifyUpdateManifestFileAsync(string manifestPath, string publicKeyPemPath)
    {
        if (string.IsNullOrWhiteSpace(manifestPath) || string.IsNullOrWhiteSpace(publicKeyPemPath))
        {
            return;
        }

        try
        {
            var manifestJson = await File.ReadAllTextAsync(manifestPath).ConfigureAwait(true);
            var pem = await File.ReadAllTextAsync(publicKeyPemPath).ConfigureAwait(true);
            var rawVer = typeof(SettingsViewModel).Assembly.GetName().Version;
            var curVer = rawVer is not null ? $"{rawVer.Major}.{rawVer.Minor}.{Math.Max(0, rawVer.Build)}" : "0.1.0";
            var result = UpdateManifestVerifier.VerifyManifestJson(manifestJson, pem, curVer);
            if (!result.Valid || result.Payload is null)
            {
                SetBanner(
                    Localize("Settings_UpdateVerify_InvalidTitle", "更新清单验签失败", "Update manifest rejected"),
                    result.Error ?? "Signature or schema verification failed.",
                    InfoBarSeverity.Error);
                return;
            }

            var status = result.IsNewerThanCurrent
                ? $"发现已签名新版本 v{result.Payload.Version}（当前 v{curVer}，{result.Payload.Artifacts.Count} 个安装包通过 ES256 验签）。"
                : $"ES256 验签通过：清单版本 v{result.Payload.Version} 不高于当前版本 v{curVer}（已阻止降级）。";
            SetBanner(
                Localize("Settings_UpdateVerify_ValidTitle", "ES256 更新验签通过", "ES256 update manifest verified"),
                status,
                InfoBarSeverity.Success);
        }
        catch (Exception ex)
        {
            SetBanner(
                Localize("Settings_UpdateVerify_InvalidTitle", "更新清单验签失败", "Update manifest rejected"),
                ex.Message,
                InfoBarSeverity.Error);
        }
    }

    private global::ClipBridge.Native.LogStore.LogStats? TryGetLogStats()
    {
        try { return _logStore.Stats(); }
        catch (Exception) { return null; }
    }

    private static PortablePreferencesRecord ToPortable(HostPreferences prefs) => new()
    {
        Theme = prefs.Theme,
        Language = prefs.Language,
        BackgroundImagePath = prefs.BackgroundImagePath,
        DisableAcrylicOnStatsCards = prefs.DisableAcrylicOnStatsCards,
        CloseBehavior = prefs.CloseBehavior,
        ShowFirstCloseHint = prefs.ShowFirstCloseHint,
        HotkeyToggleQuickPaste = prefs.HotkeyToggleQuickPaste,
        QuickPasteAutoPaste = prefs.QuickPasteAutoPaste,
        EnableLogsPage = prefs.EnableLogsPage,
        LogRetentionDays = prefs.LogRetentionDays,
        ShellMinLogLevel = prefs.ShellMinLogLevel,
        LaunchOnStartup = prefs.LaunchOnStartup,
        HistorySelectWritesClipboard = prefs.HistorySelectWritesClipboard,
        EnableLocalMcp = prefs.EnableLocalMcp,
        LocalMcpAllowWrite = prefs.LocalMcpAllowWrite,
        PeerNotes = new Dictionary<string, string>(prefs.PeerNotes, StringComparer.OrdinalIgnoreCase),
    };

    private static HostPreferences FromPortable(PortablePreferencesRecord portable, HostPreferences fallbackLocal) =>
        fallbackLocal with
        {
            Theme = portable.Theme,
            Language = portable.Language,
            DisableAcrylicOnStatsCards = portable.DisableAcrylicOnStatsCards,
            CloseBehavior = portable.CloseBehavior,
            HotkeyToggleQuickPaste = portable.HotkeyToggleQuickPaste,
            QuickPasteAutoPaste = portable.QuickPasteAutoPaste,
            EnableLogsPage = portable.EnableLogsPage,
            LogRetentionDays = portable.LogRetentionDays,
            ShellMinLogLevel = portable.ShellMinLogLevel,
            HistorySelectWritesClipboard = portable.HistorySelectWritesClipboard,
        };
}
