using System.Globalization;

using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

using WinUI3Localizer;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Owns the WinUI3Localizer instance and switches languages without restarting.
/// The shipped resw files are mirrored into the app-data directory; unpackaged
/// mode never calls ApplicationData.Current.
/// </summary>
public sealed class LocalizationService
{
    private const string ResourceFileName = "Resources.resw";
    private static readonly string[] SupportedLanguages = { "zh-CN", "en-US" };
    private readonly AppPaths _paths;
    private readonly LocalSettingsService _settings;
    private bool _initialized;

    public LocalizationService(AppPaths paths, LocalSettingsService settings)
    {
        _paths = paths ?? throw new ArgumentNullException(nameof(paths));
        _settings = settings ?? throw new ArgumentNullException(nameof(settings));
    }

    public string CurrentLanguage { get; private set; } = "System";
    public string EffectiveLanguage { get; private set; } = "zh-CN";
    public event EventHandler<string>? LanguageChanged;

    public async Task InitializeAsync()
    {
        if (_initialized)
        {
            await ApplyToLocalizerAsync(EffectiveLanguage);
            UpdateShellTexts();
            return;
        }

        var stringsDir = Path.Combine(_paths.AppDataDir, "Strings");
        try { SyncStringResources(Path.Combine(AppContext.BaseDirectory, "Strings"), stringsDir); }
        catch (Exception) { }
        CurrentLanguage = NormalizePreference(_settings.Current.Language);
        EffectiveLanguage = ResolveEffectiveLanguage(CurrentLanguage);
        if (!HasLanguageResources(stringsDir))
        {
            stringsDir = Path.Combine(AppContext.BaseDirectory, "Strings");
        }

        try
        {
            await new LocalizerBuilder()
                .AddStringResourcesFolderForLanguageDictionaries(stringsDir)
                .SetOptions(options => options.DefaultLanguage = EffectiveLanguage)
                .Build();
            _initialized = true;
            await ApplyToLocalizerAsync(EffectiveLanguage);
            UpdateShellTexts();
        }
        catch (Exception)
        {
            // Missing or unreadable resources must not block the shell; GetString falls back.
        }
    }

    public async Task SetLanguageAsync(string languagePreference)
    {
        var preference = NormalizePreference(languagePreference);
        var effective = ResolveEffectiveLanguage(preference);
        try { await _settings.SaveAsync(_settings.Current with { Language = preference }); }
        catch (Exception)
        {
            // A read-only settings file must not prevent the in-memory switch.
        }

        CurrentLanguage = preference;
        EffectiveLanguage = effective;
        if (_initialized)
        {
            await ApplyToLocalizerAsync(effective);
        }

        UpdateShellTexts();
        LanguageChanged?.Invoke(this, effective);
    }

    /// <summary>Reads a localized string; empty results and failures fall back to the literal.</summary>
    public static string GetString(string uid, string fallback)
    {
        try
        {
            var value = Localizer.Get().GetLocalizedString(uid);
            return string.IsNullOrEmpty(value) ? fallback : value;
        }
        catch (Exception)
        {
            return fallback;
        }
    }

    private static string NormalizePreference(string? value)
    {
        var trimmed = value?.Trim() ?? string.Empty;
        if (trimmed.Length == 0 || trimmed.Equals("System", StringComparison.OrdinalIgnoreCase)) { return "System"; }
        if (trimmed.StartsWith("zh", StringComparison.OrdinalIgnoreCase)) { return "zh-CN"; }
        if (trimmed.StartsWith("en", StringComparison.OrdinalIgnoreCase)) { return "en-US"; }
        return "System";
    }

    private static string ResolveEffectiveLanguage(string preference) =>
        string.Equals(preference, "System", StringComparison.Ordinal)
            ? (CultureInfo.CurrentUICulture.Name.StartsWith("zh", StringComparison.OrdinalIgnoreCase) ? "zh-CN" : "en-US")
            : preference;

    private static async Task ApplyToLocalizerAsync(string effective)
    {
        try
        {
            var localizer = Localizer.Get();
            var language = localizer.GetAvailableLanguages()
                .FirstOrDefault(candidate => string.Equals(candidate, effective, StringComparison.OrdinalIgnoreCase))
                ?? effective;
            await localizer.SetLanguage(language);
        }
        catch (Exception)
        {
        }
    }

    private static void UpdateShellTexts()
    {
        var appName = GetString("AppDisplayName", "ClipBridge");
        if (App.MainWindow is { } window) { window.Title = appName; }
        if (App.AppTitlebar is TextBlock titleText) { titleText.Text = appName; }
        if (App.SettingsNavItem is { } settings)
        {
            var label = GetString("Shell_Settings.Text", "Settings");
            settings.Content = label;
            AutomationProperties.SetName(settings, label);
        }
    }

    private static void SyncStringResources(string sourceRoot, string targetRoot)
    {
        if (!Directory.Exists(sourceRoot)) { return; }
        Directory.CreateDirectory(targetRoot);
        foreach (var language in SupportedLanguages)
        {
            var sourceDir = FindLanguageDirectory(sourceRoot, language);
            if (sourceDir is null) { continue; }
            var sourceFile = Path.Combine(sourceDir, ResourceFileName);
            if (!File.Exists(sourceFile)) { continue; }
            var targetDir = FindLanguageDirectory(targetRoot, language) ?? Path.Combine(targetRoot, language);
            Directory.CreateDirectory(targetDir);
            var targetFile = Path.Combine(targetDir, ResourceFileName);
            if (File.Exists(targetFile)
                && File.ReadAllBytes(targetFile).AsSpan().SequenceEqual(File.ReadAllBytes(sourceFile)))
            {
                continue;
            }

            File.Copy(sourceFile, targetFile, overwrite: true);
        }
    }

    private static string? FindLanguageDirectory(string root, string language) =>
        Directory.Exists(root)
            ? Directory.GetDirectories(root).FirstOrDefault(directory =>
                string.Equals(Path.GetFileName(directory), language, StringComparison.OrdinalIgnoreCase))
            : null;

    private static bool HasLanguageResources(string root) =>
        Directory.Exists(root) && SupportedLanguages.All(language =>
        {
            var directory = FindLanguageDirectory(root, language);
            return directory is not null && File.Exists(Path.Combine(directory, ResourceFileName));
        });
}
