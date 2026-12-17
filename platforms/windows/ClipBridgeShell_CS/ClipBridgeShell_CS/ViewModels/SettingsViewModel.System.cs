using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Services;

using Microsoft.UI.Xaml.Controls;

using NativeLog = global::ClipBridge.Native.LogStore;

namespace ClipBridgeShell_CS.ViewModels;

// M5.9 system integration: close-window behavior, real HKCU startup registration,
// and the read-only "About & diagnostics" card. Diagnostics copying goes through
// ClipboardAdapter.WriteInternalTextAsync so it never creates a history item.
public sealed partial class SettingsViewModel
{
    private readonly StartupService _startup;
    private readonly ClipboardAdapter _clipboard;
    private readonly LogStoreBridge _logStore;
    private readonly AppPaths _paths;
    private readonly QuickPasteCoordinator _quickPaste;
    private StartupState _startupState = StartupState.Unknown;
    private string _diagnosticsCoreState = string.Empty;
    private string _diagnosticsPathsSummary = string.Empty;
    private string _diagnosticsHotkeyState = string.Empty;
    private string _diagnosticsLogStats = string.Empty;

    public int CloseBehaviorIndex
    {
        get => string.Equals(_settings.Current.CloseBehavior, "ExitApp", StringComparison.OrdinalIgnoreCase) ? 1 : 0;
        set => _ = SaveCloseBehaviorAsync(value == 1 ? "ExitApp" : "MinimizeToTray");
    }

    public bool IsStartupEnabled
    {
        get => _startupState == StartupState.Enabled;
        set
        {
            if (value == IsStartupEnabled) return;
            _ = SetStartupEnabledAsync(value);
        }
    }

    public string StartupStateText => DescribeStartupState();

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

    private async Task SaveCloseBehaviorAsync(string value)
    {
        if (string.Equals(_settings.Current.CloseBehavior, value, StringComparison.OrdinalIgnoreCase)) return;
        try
        {
            await _settings.SaveAsync(_settings.Current with { CloseBehavior = value }).ConfigureAwait(true);
        }
        catch (Exception error)
        {
            SetBanner(
                "保存失败",
                $"无法保存关闭窗口行为（{error.GetType().Name}）。",
                InfoBarSeverity.Warning);
            OnPropertyChanged(nameof(CloseBehaviorIndex));
        }
    }

    private async Task SetStartupEnabledAsync(bool enabled)
    {
        var result = await Task.Run(() => _startup.SetEnabled(enabled)).ConfigureAwait(true);
        _startupState = result.State;
        if (!result.Success)
        {
            SetBanner("开机自启未更新", result.Error ?? DescribeStartupState(), InfoBarSeverity.Warning);
        }
        else
        {
            SetBanner(
                "开机自启已更新",
                enabled
                    ? "已开启：登录 Windows 后将静默启动并驻留托盘。"
                    : "已关闭：登录 Windows 后不会自动启动。",
                InfoBarSeverity.Informational);
        }

        RefreshSystemProperties();
        RefreshDiagnostics();
    }

    private void RefreshSystemProperties()
    {
        _startupState = _startup.GetState();
        OnPropertyChanged(nameof(CloseBehaviorIndex));
        OnPropertyChanged(nameof(IsStartupEnabled));
        OnPropertyChanged(nameof(StartupStateText));
        RefreshHotkeyDiagnostic();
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

    private string DescribeStartupState()
    {
        var stateText = _startupState switch
        {
            StartupState.Enabled => "已启用（Enabled）：登录 Windows 后静默启动并驻留托盘。",
            StartupState.Disabled => "未启用（Disabled）：登录 Windows 后不会自动启动。",
            StartupState.DisabledByUser =>
                "已被系统“启动应用/任务管理器”禁用（DisabledByUser）：请在系统设置中重新启用；ClipBridge 不会自动覆盖系统禁用。",
            StartupState.NotSupported => "当前环境不支持（NotSupported）：权限或系统策略限制。",
            _ => "无法读取（Unknown）开机自启状态。",
        };
        return _paths.IsPortable
            ? stateText
                + "（便携模式：自启指向当前目录的 ClipBridge 可执行文件；移动或删除便携目录前请先关闭自启。）"
            : stateText;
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
}
