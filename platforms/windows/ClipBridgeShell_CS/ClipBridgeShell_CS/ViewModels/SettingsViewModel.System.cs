using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.ViewLogic;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Services;

using Microsoft.UI.Xaml.Controls;

namespace ClipBridgeShell_CS.ViewModels;

// M5.9 system integration and shell preferences: theme, live language switch,
// home hero background, acrylic/logs gates, close-window behavior, real HKCU
// startup registration, and localized shell labels. Diagnostics live in the
// maintenance partial.
public sealed partial class SettingsViewModel
{
    private readonly StartupService _startup;
    private readonly ClipboardAdapter _clipboard;
    private readonly LogStoreBridge _logStore;
    private readonly AppPaths _paths;
    private readonly QuickPasteCoordinator _quickPaste;
    private StartupState _startupState = StartupState.Unknown;

    /// <summary>Localized labels owned by the ViewModel (used by x:Bind).</summary>
    public sealed record SettingsText(
        string FollowSystem,
        string CloseMinimizeToTray,
        string CloseExitApp,
        string HotkeyPlaceholder,
        string HotkeyApply,
        string HotkeyCurrentFormat,
        string HotkeyRegistered,
        string HotkeyNotRegistered,
        string TransferAutoAccept,
        string TransferAskFirst,
        string SoftText,
        string SoftImage,
        string SoftFiles,
        string HardText,
        string HardImage,
        string HardFiles,
        string HistoryMaxItems,
        string HistoryMaxAgeDays,
        string CacheMaxMiB,
        string SaveLimits,
        string OldPassword,
        string NewPassword,
        string ConfirmPassword,
        string ChangePasswordButton,
        string LockButton,
        string BackupPassphrase,
        string IdentityPassphrase,
        string ExportIdentityButton,
        string ImportIdentityButton,
        string OpenDataDirectoryTitle,
        string OpenDataDirectoryDescription,
        string OpenDataDirectoryButton,
        string BackgroundDefaultSummary);

    public SettingsText UiText { get; private set; } = null!;

    public int CloseBehaviorIndex
    {
        get => string.Equals(_settings.Current.CloseBehavior, "ExitApp", StringComparison.OrdinalIgnoreCase) ? 1 : 0;
        set => _ = SaveCloseBehaviorAsync(value == 1 ? "ExitApp" : "MinimizeToTray");
    }

    public int ThemeIndex
    {
        get => _settings.Current.Theme?.Trim().ToLowerInvariant() switch
        {
            "light" => 1,
            "dark" => 2,
            _ => 0,
        };
        set
        {
            if (value == ThemeIndex) return;
            _ = SetThemeAsync(value);
        }
    }

    public int LanguageIndex
    {
        get
        {
            var preference = _localization.CurrentLanguage;
            if (string.IsNullOrWhiteSpace(preference)) preference = _settings.Current.Language;
            return preference.Trim().ToLowerInvariant() switch
            {
                "zh-cn" => 1,
                "en-us" => 2,
                _ => 0,
            };
        }
        set
        {
            if (value == LanguageIndex) return;
            _ = SetLanguageAsync(value);
        }
    }

    public string BackgroundImagePath => _settings.Current.BackgroundImagePath;

    public string BackgroundImagesDirectory => Path.Combine(_paths.AppDataDir, "BackgroundImages");

    public string BackgroundImageSummary
    {
        get
        {
            var path = _settings.Current.BackgroundImagePath;
            return string.IsNullOrWhiteSpace(path) ? UiText.BackgroundDefaultSummary : Path.GetFileName(path);
        }
    }

    public bool DisableAcrylicOnStatsCards
    {
        get => _settings.Current.DisableAcrylicOnStatsCards;
        set
        {
            if (value == DisableAcrylicOnStatsCards) return;
            _ = SavePreferenceAsync(
                preferences => preferences with { DisableAcrylicOnStatsCards = value },
                nameof(DisableAcrylicOnStatsCards));
        }
    }

    public bool EnableLogsPage
    {
        get => _settings.Current.EnableLogsPage;
        set
        {
            if (value == EnableLogsPage) return;
            _ = SavePreferenceAsync(
                preferences => preferences with { EnableLogsPage = value },
                nameof(EnableLogsPage));
        }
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

    public string HotkeyCurrentText
    {
        get
        {
            var hotkey = _settings.Current.HotkeyToggleQuickPaste;
            var state = _quickPaste.IsHotkeyRegistered ? UiText.HotkeyRegistered : UiText.HotkeyNotRegistered;
            return string.Format(UiText.HotkeyCurrentFormat, hotkey, state);
        }
    }

    /// <summary>
    /// Page-level localization helper: uses the resource Uid when present and the
    /// language-appropriate fallback otherwise.
    /// </summary>
    public string Localize(string uid, string chinese, string english) => T(uid, chinese, english);

    public async Task SaveHotkeyAsync()
    {
        var text = _hotkeyInput.Trim();
        var validation = HotkeyPolicy.Validate(text);
        if (!validation.IsValid || validation.NormalizedHotkey is not { } normalized)
        {
            SetBanner(
                Localize("Settings_HotkeyConflict_Title", "热键冲突或无效", "Invalid or reserved hotkey"),
                validation.ErrorMessage ?? "请使用带修饰键的组合，例如 Alt+V 或 Ctrl+Shift+V。",
                InfoBarSeverity.Warning);
            return;
        }

        if (!QuickPastePlacement.TryParseHotkey(normalized, out _, out _))
        {
            SetBanner("热键无效", "请使用带修饰键的组合，例如 Alt+V 或 Ctrl+Shift+V。", InfoBarSeverity.Warning);
            return;
        }

        try
        {
            _hotkeyInput = normalized;
            OnPropertyChanged(nameof(HotkeyInput));
            await _settings.SaveAsync(_settings.Current with { HotkeyToggleQuickPaste = normalized }).ConfigureAwait(true);
            SetBanner("热键已保存", $"QuickPaste 全局热键已设置为 {normalized}。", InfoBarSeverity.Informational);
        }
        catch (Exception error)
        {
            SetBanner("保存失败", $"无法保存热键（{error.GetType().Name}）。", InfoBarSeverity.Warning);
        }
    }

    public async Task<bool> SetBackgroundImageAsync(string path)
    {
        if (string.IsNullOrWhiteSpace(path)) return false;
        var previous = _settings.Current.BackgroundImagePath;
        try
        {
            await _settings.SaveAsync(_settings.Current with { BackgroundImagePath = path }).ConfigureAwait(true);
        }
        catch (Exception error)
        {
            SetBanner(
                T("Settings_BackgroundImage_Error_Title", "设置背景图片失败", "Failed to set background image"),
                $"（{error.GetType().Name}）",
                InfoBarSeverity.Warning);
            return false;
        }

        if (!string.Equals(previous, path, StringComparison.OrdinalIgnoreCase))
        {
            TryDeleteBackgroundFile(previous);
        }

        OnPropertyChanged(nameof(BackgroundImagePath));
        OnPropertyChanged(nameof(BackgroundImageSummary));
        SetBanner(
            T("Settings_BackgroundImage_Updated_Title", "背景图片已更新", "Background image updated"),
            T("Settings_BackgroundImage_Updated_Content", "首页 Hero 图已切换为新图片。", "The home hero image now uses the selected picture."),
            InfoBarSeverity.Success);
        return true;
    }

    public async Task ResetBackgroundImageAsync()
    {
        var previous = _settings.Current.BackgroundImagePath;
        try
        {
            await _settings.SaveAsync(_settings.Current with { BackgroundImagePath = string.Empty }).ConfigureAwait(true);
        }
        catch (Exception error)
        {
            SetBanner(
                T("Settings_BackgroundImage_Error_Title", "设置背景图片失败", "Failed to set background image"),
                $"（{error.GetType().Name}）",
                InfoBarSeverity.Warning);
            return;
        }

        TryDeleteBackgroundFile(previous);
        OnPropertyChanged(nameof(BackgroundImagePath));
        OnPropertyChanged(nameof(BackgroundImageSummary));
        SetBanner(
            T("Settings_BackgroundImage_ResetDone_Title", "已恢复默认背景", "Default background restored"),
            T("Settings_BackgroundImage_ResetDone", "背景图片已重置为默认图片。", "Background image has been reset to the default."),
            InfoBarSeverity.Informational);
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

    private async Task SavePreferenceAsync(Func<HostPreferences, HostPreferences> update, string propertyName)
    {
        try
        {
            await _settings.SaveAsync(update(_settings.Current)).ConfigureAwait(true);
        }
        catch (Exception error)
        {
            SetBanner("保存失败", $"无法保存设置（{error.GetType().Name}）。", InfoBarSeverity.Warning);
            OnPropertyChanged(propertyName);
        }
    }

    private async Task SetThemeAsync(int index)
    {
        var theme = index switch { 1 => "Light", 2 => "Dark", _ => "System" };
        try
        {
            await _themeSelector.SetThemeAsync(theme).ConfigureAwait(true);
        }
        catch (Exception error)
        {
            SetBanner(
                T("Settings_Theme_ApplyFailed_Title", "主题切换失败", "Theme switch failed"),
                $"（{error.GetType().Name}）",
                InfoBarSeverity.Warning);
        }
        OnPropertyChanged(nameof(ThemeIndex));
    }

    private async Task SetLanguageAsync(int index)
    {
        var preference = index switch { 1 => "zh-CN", 2 => "en-US", _ => "System" };
        try
        {
            await _localization.SetLanguageAsync(preference).ConfigureAwait(true);
        }
        catch (Exception error)
        {
            SetBanner(
                T("Settings_Language_SwitchFailed_Title", "语言切换失败", "Language switch failed"),
                $"（{error.GetType().Name}）",
                InfoBarSeverity.Warning);
        }
        OnPropertyChanged(nameof(LanguageIndex));
        RefreshLocalizedText();
    }

    private async Task SetStartupEnabledAsync(bool enabled)
    {
        var result = await Task.Run(() => _startup.SetEnabled(enabled)).ConfigureAwait(true);
        _startupState = result.State;
        if (!result.Success)
        {
            SetBanner(
                T("Settings_AutoStart_UpdateFailed_Title", "开机自启未更新", "Auto-start not updated"),
                DescribeStartupState() + (string.IsNullOrWhiteSpace(result.Error) ? string.Empty : Environment.NewLine + result.Error),
                InfoBarSeverity.Warning);
        }
        else
        {
            SetBanner(
                T("Settings_AutoStart_Updated_Title", "开机自启已更新", "Auto-start updated"),
                enabled
                    ? T("Settings_AutoStart_UpdatedOn_Content", "已开启：登录 Windows 后将静默启动并驻留托盘。", "Enabled: ClipBridge starts silently at sign-in and stays in the tray.")
                    : T("Settings_AutoStart_UpdatedOff_Content", "已关闭：登录 Windows 后不会自动启动。", "Disabled: ClipBridge will not start automatically at sign-in."),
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
        OnPropertyChanged(nameof(QuickPasteAutoPaste));
        OnPropertyChanged(nameof(HotkeyCurrentText));
        OnPropertyChanged(nameof(ThemeIndex));
        OnPropertyChanged(nameof(LanguageIndex));
        OnPropertyChanged(nameof(BackgroundImagePath));
        OnPropertyChanged(nameof(BackgroundImageSummary));
        OnPropertyChanged(nameof(DisableAcrylicOnStatsCards));
        OnPropertyChanged(nameof(EnableLogsPage));
        RefreshHotkeyDiagnostic();
    }

    private void RefreshLocalizedText()
    {
        UiText = new SettingsText(
            FollowSystem: T("Settings_Language_System", "跟随系统", "Follow system"),
            CloseMinimizeToTray: T("Settings_CloseBehavior_MinimizeToTray", "最小化到托盘", "Minimize to tray"),
            CloseExitApp: T("Settings_CloseBehavior_ExitApp", "退出应用", "Exit application"),
            HotkeyPlaceholder: T("Settings_QuickPasteHotkey_Placeholder", "例如 Alt+V", "e.g. Alt+V"),
            HotkeyApply: T("Settings_QuickPasteHotkey_ApplyButton", "应用", "Apply"),
            HotkeyCurrentFormat: T("Settings_QuickPasteHotkey_Current", "当前热键：{0}（{1}）", "Current hotkey: {0} ({1})"),
            HotkeyRegistered: T("Settings_QuickPasteHotkey_State_Registered", "已注册", "registered"),
            HotkeyNotRegistered: T("Settings_QuickPasteHotkey_State_NotRegistered", "未注册/冲突", "not registered / conflict"),
            TransferAutoAccept: T("Settings_TransferPolicy_AutoAccept", "自动接受", "Auto-accept"),
            TransferAskFirst: T("Settings_TransferPolicy_AskFirst", "需手动确认", "Ask for confirmation"),
            SoftText: T("Settings_SizeLimits_SoftText", "文本软限额 (MiB)", "Soft text (MiB)"),
            SoftImage: T("Settings_SizeLimits_SoftImage", "图片软限额 (MiB)", "Soft image (MiB)"),
            SoftFiles: T("Settings_SizeLimits_SoftFiles", "文件软限额 (MiB)", "Soft files (MiB)"),
            HardText: T("Settings_SizeLimits_HardText", "文本硬限额 (MiB)", "Hard text (MiB)"),
            HardImage: T("Settings_SizeLimits_HardImage", "图片硬限额 (MiB)", "Hard image (MiB)"),
            HardFiles: T("Settings_SizeLimits_HardFiles", "文件硬限额 (MiB)", "Hard files (MiB)"),
            HistoryMaxItems: T("Settings_SizeLimits_HistoryMaxItems", "保留条数", "Max retained items"),
            HistoryMaxAgeDays: T("Settings_SizeLimits_HistoryMaxAgeDays", "保留天数", "Retention days"),
            CacheMaxMiB: T("Settings_SizeLimits_CacheMaxMiB", "缓存上限 (MiB)", "Cache budget (MiB)"),
            SaveLimits: T("Settings_SizeLimits_SaveButton", "保存限额与保留策略", "Save limits & retention"),
            OldPassword: T("Settings_ChangePassword_OldPassword", "当前口令", "Current password"),
            NewPassword: T("Settings_ChangePassword_NewPassword", "新口令", "New password"),
            ConfirmPassword: T("Settings_ChangePassword_ConfirmPassword", "确认新口令", "Confirm new password"),
            ChangePasswordButton: T("Settings_ChangePassword_Button", "更新账号口令", "Update password"),
            LockButton: T("Settings_LockProfile_Button", "立即锁定", "Lock now"),
            BackupPassphrase: T("Settings_BackupData_Passphrase", "备份口令（可选，留空为明文备份）", "Backup passphrase (optional; leave blank for an unencrypted backup)"),
            IdentityPassphrase: T("Settings_IdentityBundle_Passphrase", "迁移口令（必填，不保存）", "Migration passphrase (required; never saved)"),
            ExportIdentityButton: T("Settings_IdentityBundle_ExportButton", "导出身份迁移包", "Export identity bundle"),
            ImportIdentityButton: T("Settings_IdentityBundle_ImportButton", "导入身份迁移包", "Import identity bundle"),
            OpenDataDirectoryTitle: T("Settings_OpenDataDirectory_SettingsCard", "打开本地数据目录", "Open local data directory"),
            OpenDataDirectoryDescription: T("Settings_OpenDataDirectory_Description", "在文件资源管理器中打开 data_root", "Open data_root in File Explorer"),
            OpenDataDirectoryButton: T("Settings_OpenDataDirectory_Button", "打开文件夹", "Open folder"),
            BackgroundDefaultSummary: T("Settings_BackgroundImage_DefaultSummary", "默认背景图（内置）", "Default background (built-in)"));
        OnPropertyChanged(nameof(UiText));
        OnPropertyChanged(nameof(StartupStateText));
        OnPropertyChanged(nameof(HotkeyCurrentText));
        OnPropertyChanged(nameof(BackgroundImageSummary));
        OnPropertyChanged(nameof(LanguageIndex));
    }

    private void OnLanguageChanged(object? sender, string language) => RunOnUi(RefreshLocalizedText);

    private string T(string uid, string chinese, string english)
    {
        var fallback = _localization.EffectiveLanguage.StartsWith("zh", StringComparison.OrdinalIgnoreCase) ? chinese : english;
        var value = LocalizationService.GetString(uid, fallback);
        return string.IsNullOrWhiteSpace(value) || string.Equals(value, uid, StringComparison.Ordinal)
            ? fallback
            : value;
    }

    private void TryDeleteBackgroundFile(string? path)
    {
        if (string.IsNullOrWhiteSpace(path)) return;
        try
        {
            var full = Path.GetFullPath(path);
            var root = Path.GetFullPath(BackgroundImagesDirectory) + Path.DirectorySeparatorChar;
            if (!full.StartsWith(root, StringComparison.OrdinalIgnoreCase) || !File.Exists(full)) return;
            File.Delete(full);
        }
        catch (Exception)
        {
            // A locked or already removed background file must not block the reset.
        }
    }

    private string DescribeStartupState()
    {
        var stateText = _startupState switch
        {
            StartupState.Enabled => T("Settings_Startup_State_Enabled", "自启已启用", "Auto-start is enabled"),
            StartupState.Disabled => T("Settings_Startup_State_Disabled", "自启已关闭", "Auto-start is disabled"),
            StartupState.DisabledByUser => T(
                "Settings_Startup_State_DisabledByUser",
                "当前方式已被系统禁用。请在任务管理器 > 启动 中启用，或切换其他自启方式",
                "This method is disabled by the system. Enable it in Task Manager > Startup, or choose another auto-start method."),
            StartupState.NotSupported => T("Settings_Startup_State_NotSupported", "当前系统不支持此自启方式", "This auto-start method is not supported on the current system."),
            _ => T("Settings_Startup_State_Unknown", "无法确定自启状态，操作可能未成功", "Unable to determine the auto-start state; the operation may have failed."),
        };
        return _paths.IsPortable
            ? stateText + T(
                "Settings_Startup_State_PortableSuffix",
                "（便携模式：自启指向当前目录的 ClipBridge 可执行文件；移动或删除便携目录前请先关闭自启。）",
                " (Portable mode: startup points to ClipBridge in this folder. Disable it before moving or deleting the portable folder.)")
            : stateText;
    }

}
