using System.Globalization;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Services;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.ViewModels;

public sealed class SettingsViewModel : CoreAwareViewModel
{
    private readonly LocalSettingsService _settings;
    private readonly ThemeSelectorService _themeSelector;
    private readonly ProfileUnlockOrchestrator _orchestrator;
    private NativeCore.ProfilePolicy? _policy;

    public SettingsViewModel(
        CoreLifecycleHost core,
        ProfileUnlockOrchestrator orchestrator,
        LocalSettingsService settings,
        ThemeSelectorService themeSelector)
        : base(core)
    {
        _orchestrator = orchestrator;
        _settings = settings;
        _themeSelector = themeSelector;
        _settings.Changed += OnSettingsChanged;
        core.DiagnosticsChanged += OnCoreChanged;
        RefreshPolicy();
    }

    public string Title => "Settings";

    public string StageText =>
        "M5.1 lifecycle, Windows secure storage and live Core policy are active. Full settings editing arrives in M5.8.";

    public string SettingsPath => $"Settings file: {_settings.SettingsPath}";

    public string ThemeText => $"Theme: {_settings.Current.Theme}";

    public string LanguageText => $"Language: {_settings.Current.Language}";

    public string CloseBehaviorText => $"Close behavior: {_settings.Current.CloseBehavior}";

    public string HotkeyText => $"Quick Paste hotkey: {_settings.Current.HotkeyToggleQuickPaste}";

    public string AutoPasteText => $"Quick Paste auto paste: {(_settings.Current.QuickPasteAutoPaste ? "On" : "Off")}";

    public string LogsPageText => $"Logs page: {(_settings.Current.EnableLogsPage ? "Enabled" : "Disabled")}";

    public string LogRetentionText => $"Log retention: {_settings.Current.LogRetentionDays} days";

    public string PolicyCaptureLine => _policy is null
        ? "Capture enabled: (Core not ready)"
        : $"Capture enabled: {(_policy.Capture.Enabled ? "On" : "Off")}";

    public string PolicySyncLine => _policy is null
        ? "Sync enabled: (Core not ready)"
        : $"Sync enabled: {(_policy.Sync.Enabled ? "On" : "Off")}";

    public string PolicyCacheLine => _policy is null
        ? "Cache max bytes: (Core not ready)"
        : $"Cache max bytes: {_policy.Cache.MaxBytes.ToString(CultureInfo.InvariantCulture)}";

    public string PolicyDownloadDirLine => _policy is null
        ? "Download dir: (Core not ready)"
        : $"Download dir: {_policy.Transfer.DownloadDir}";

    public Task SetThemeAsync(string themeName) => _themeSelector.SetThemeAsync(themeName);

    public Task LockAsync() => _orchestrator.LockAsync(clearSavedCredential: true);

    protected override void DisposeCore()
    {
        Core.DiagnosticsChanged -= OnCoreChanged;
        _settings.Changed -= OnSettingsChanged;
        base.DisposeCore();
    }

    private void OnSettingsChanged(object? sender, HostPreferences preferences)
    {
        RunOnUi(RefreshSettings);
    }

    private void OnCoreChanged(CoreDiagnostics diagnostics)
    {
        RunOnUi(RefreshPolicy);
    }

    private void RefreshSettings()
    {
        OnPropertyChanged(nameof(ThemeText));
        OnPropertyChanged(nameof(LanguageText));
        OnPropertyChanged(nameof(CloseBehaviorText));
        OnPropertyChanged(nameof(HotkeyText));
        OnPropertyChanged(nameof(AutoPasteText));
        OnPropertyChanged(nameof(LogsPageText));
        OnPropertyChanged(nameof(LogRetentionText));
    }

    private void RefreshPolicy()
    {
        NativeCore.ProfilePolicy? policy = null;
        if (Core.State == CoreState.Ready)
        {
            try
            {
                policy = Core.GetPolicy();
            }
            catch (Exception)
            {
                policy = null;
            }
        }

        _policy = policy;
        OnPropertyChanged(nameof(PolicyCaptureLine));
        OnPropertyChanged(nameof(PolicySyncLine));
        OnPropertyChanged(nameof(PolicyCacheLine));
        OnPropertyChanged(nameof(PolicyDownloadDirLine));
    }
}
