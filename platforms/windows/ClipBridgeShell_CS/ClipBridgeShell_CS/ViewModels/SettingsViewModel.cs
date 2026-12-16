using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Services;

namespace ClipBridgeShell_CS.ViewModels;

public sealed class SettingsViewModel : CoreAwareViewModel
{
    private readonly LocalSettingsService _settings;
    private readonly ThemeSelectorService _themeSelector;

    public SettingsViewModel(
        CoreLifecycleHost core,
        LocalSettingsService settings,
        ThemeSelectorService themeSelector)
        : base(core)
    {
        _settings = settings;
        _themeSelector = themeSelector;
        _settings.Changed += OnSettingsChanged;
    }

    public string Title => "Settings";

    public string StageText =>
        "M5.0 shell skeleton. Settings editing and system integration arrive in M5.8.";

    public string SettingsPath => $"Settings file: {_settings.SettingsPath}";

    public string ThemeText => $"Theme: {_settings.Current.Theme}";

    public string LanguageText => $"Language: {_settings.Current.Language}";

    public string CloseBehaviorText => $"Close behavior: {_settings.Current.CloseBehavior}";

    public string HotkeyText => $"Quick Paste hotkey: {_settings.Current.HotkeyToggleQuickPaste}";

    public string AutoPasteText => $"Quick Paste auto paste: {(_settings.Current.QuickPasteAutoPaste ? "On" : "Off")}";

    public string LogsPageText => $"Logs page: {(_settings.Current.EnableLogsPage ? "Enabled" : "Disabled")}";

    public string LogRetentionText => $"Log retention: {_settings.Current.LogRetentionDays} days";

    public Task SetThemeAsync(string themeName) => _themeSelector.SetThemeAsync(themeName);

    protected override void DisposeCore()
    {
        _settings.Changed -= OnSettingsChanged;
        base.DisposeCore();
    }

    private void OnSettingsChanged(object? sender, HostPreferences preferences)
    {
        RunOnUi(RefreshSettings);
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
}
