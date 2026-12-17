using ClipBridgeShell_CS.Helpers;

using Microsoft.UI.Xaml;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Applies the persisted host theme to the window content. Light/Dark/System are
/// stored as stable strings in <see cref="HostPreferences"/>.
/// </summary>
public sealed class ThemeSelectorService
{
    private readonly LocalSettingsService _settings;

    public ThemeSelectorService(LocalSettingsService settings)
    {
        _settings = settings;
    }

    public ElementTheme Theme { get; private set; } = ElementTheme.Default;

    public async Task InitializeAsync(CancellationToken cancellationToken = default)
    {
        try
        {
            var preferences = await _settings.LoadAsync(cancellationToken).ConfigureAwait(true);
            Theme = ParseTheme(preferences.Theme);
        }
        catch (Exception)
        {
            Theme = ElementTheme.Default;
        }
    }

    public async Task SetThemeAsync(
        string themeName,
        CancellationToken cancellationToken = default)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(themeName);
        var preferences = _settings.Current with { Theme = themeName };
        await _settings.SaveAsync(preferences, cancellationToken).ConfigureAwait(true);
        Theme = ParseTheme(themeName);
        ApplyToMainWindow();
    }

    public void ApplyToMainWindow()
    {
        if (App.MainWindow?.Content is FrameworkElement root)
        {
            root.RequestedTheme = Theme;
            TitleBarHelper.UpdateTitleBar(Theme);
        }
    }

    private static ElementTheme ParseTheme(string? themeName) =>
        themeName?.Trim().ToLowerInvariant() switch
        {
            "light" => ElementTheme.Light,
            "dark" => ElementTheme.Dark,
            _ => ElementTheme.Default,
        };
}
