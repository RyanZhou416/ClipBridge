using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Data;
using Microsoft.UI.Xaml.Media;

namespace ClipBridgeShell_CS.Helpers;

/// <summary>
/// Converts the "disable acrylic" flag into a background brush: when disabled the
/// theme's <c>CardSolidBackgroundBrush</c> is used, otherwise the system acrylic
/// brush with a themed solid fallback.
/// </summary>
public sealed class AcrylicBrushConverter : IValueConverter
{
    private const string AcrylicKey = "AcrylicBackgroundFillColorDefaultBrush";
    private const string SolidKey = "CardSolidBackgroundBrush";

    private static readonly Dictionary<(ApplicationTheme Theme, bool DisableAcrylic), Brush> s_brushCache = new();
    private static readonly object s_cacheLock = new();

    private static readonly Brush s_lightSolidFallback =
        new SolidColorBrush(ColorHelper.FromArgb(0xFF, 0xF6, 0xF1, 0xF6));

    private static readonly Brush s_darkSolidFallback =
        new SolidColorBrush(ColorHelper.FromArgb(0xFF, 0x2A, 0x2A, 0x2A));

    public object Convert(object value, Type targetType, object parameter, string language)
    {
        var theme = ResolveEffectiveTheme();

        if (value is not bool disableAcrylic)
        {
            return GetSolidFallback(theme);
        }

        var key = (theme, disableAcrylic);
        lock (s_cacheLock)
        {
            if (s_brushCache.TryGetValue(key, out var cached))
            {
                return cached;
            }
        }

        Brush result;
        try
        {
            var resources = Application.Current?.Resources;
            if (resources is null)
            {
                return GetSolidFallback(theme);
            }

            if (disableAcrylic)
            {
                result = GetThemeBrush(resources, SolidKey, theme) ?? GetSolidFallback(theme);
            }
            else if (resources.TryGetValue(AcrylicKey, out var acrylic) && acrylic is Brush acrylicBrush)
            {
                result = acrylicBrush;
            }
            else
            {
                result = GetThemeBrush(resources, SolidKey, theme) ?? GetSolidFallback(theme);
            }
        }
        catch (Exception)
        {
            return GetSolidFallback(theme);
        }

        lock (s_cacheLock)
        {
            s_brushCache[key] = result;
        }

        return result;
    }

    private static ApplicationTheme ResolveEffectiveTheme()
    {
        if (App.MainWindow?.Content is FrameworkElement root)
        {
            return root.ActualTheme == ElementTheme.Light
                ? ApplicationTheme.Light
                : ApplicationTheme.Dark;
        }

        return Application.Current?.RequestedTheme ?? ApplicationTheme.Dark;
    }

    public object ConvertBack(object value, Type targetType, object parameter, string language)
    {
        throw new NotImplementedException();
    }

    private static Brush? GetThemeBrush(ResourceDictionary resources, string key, ApplicationTheme theme)
    {
        try
        {
            var themeKey = theme == ApplicationTheme.Light ? "Light" : "Dark";
            if (resources.ThemeDictionaries?.TryGetValue(themeKey, out var themeDictionary) == true
                && themeDictionary is ResourceDictionary dictionary
                && dictionary.TryGetValue(key, out var brush)
                && brush is Brush typed)
            {
                return typed;
            }
        }
        catch (Exception)
        {
        }

        return null;
    }

    private static Brush GetSolidFallback(ApplicationTheme theme) =>
        theme == ApplicationTheme.Light ? s_lightSolidFallback : s_darkSolidFallback;
}

/// <summary>Converts a bool to an online/offline color: true = green, false = red.</summary>
public sealed class BooleanToColorConverter : IValueConverter
{
    public object Convert(object value, Type targetType, object parameter, string language) =>
        value is bool flag ? (flag ? Colors.Green : Colors.Red) : Colors.Gray;

    public object ConvertBack(object value, Type targetType, object parameter, string language)
    {
        throw new NotImplementedException();
    }
}

/// <summary>Shows non-empty strings and collapses null/whitespace.</summary>
public sealed class StringToVisibilityConverter : IValueConverter
{
    public object Convert(object value, Type targetType, object parameter, string language) =>
        value is string text && !string.IsNullOrWhiteSpace(text)
            ? Visibility.Visible
            : Visibility.Collapsed;

    public object ConvertBack(object value, Type targetType, object parameter, string language)
    {
        throw new NotImplementedException();
    }
}

/// <summary>true = Visible, false = Collapsed.</summary>
public sealed class BoolToVisibilityConverter : IValueConverter
{
    public object Convert(object value, Type targetType, object parameter, string language) =>
        value is bool flag && flag ? Visibility.Visible : Visibility.Collapsed;

    public object ConvertBack(object value, Type targetType, object parameter, string language) =>
        value is Visibility visibility && visibility == Visibility.Visible;
}

/// <summary>Negates a bool; non-bool values collapse to the neutral defaults.</summary>
public sealed class InverseBoolConverter : IValueConverter
{
    public object Convert(object value, Type targetType, object parameter, string language) =>
        value is bool flag ? !flag : true;

    public object ConvertBack(object value, Type targetType, object parameter, string language) =>
        value is bool flag && !flag;
}
