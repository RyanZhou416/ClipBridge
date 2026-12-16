using ClipBridgeShell_CS.Views;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Fixed navigation keys for the M5.0 shell. The page set is intentionally flat:
/// Home / History / Transfers / Devices / Logs / Settings.
/// </summary>
public static class ShellPageKeys
{
    public const string Home = "Home";

    public const string History = "History";

    public const string Transfers = "Transfers";

    public const string Devices = "Devices";

    public const string Logs = "Logs";

    public const string Settings = "Settings";
}

public sealed class PageService
{
    private static readonly IReadOnlyDictionary<string, Type> PageTypes =
        new Dictionary<string, Type>(StringComparer.Ordinal)
        {
            [ShellPageKeys.Home] = typeof(HomePage),
            [ShellPageKeys.History] = typeof(HistoryPage),
            [ShellPageKeys.Transfers] = typeof(TransfersPage),
            [ShellPageKeys.Devices] = typeof(DevicesPage),
            [ShellPageKeys.Logs] = typeof(LogsPage),
            [ShellPageKeys.Settings] = typeof(SettingsPage),
        };

    public Type GetPageType(string key)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(key);
        if (PageTypes.TryGetValue(key, out var pageType))
        {
            return pageType;
        }

        throw new ArgumentException($"Unknown page key: {key}", nameof(key));
    }
}
