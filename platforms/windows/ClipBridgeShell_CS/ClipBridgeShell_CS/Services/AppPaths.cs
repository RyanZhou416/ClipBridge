namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Resolves the three ownership boundaries used by the shell. Core owns
/// <see cref="DataRoot"/>; the shell owns <see cref="AppDataDir"/> and
/// <see cref="LogDir"/> and never writes inside the Core-owned Profile tree.
/// </summary>
public sealed record AppPaths(string DataRoot, string AppDataDir, string LogDir)
{
    public static AppPaths ResolveDefault()
    {
        var localAppData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        if (string.IsNullOrWhiteSpace(localAppData))
        {
            localAppData = Path.Combine(AppContext.BaseDirectory, "data");
        }

        var dataRoot = Path.Combine(localAppData, "ClipBridge");
        var appDataDir = Path.Combine(dataRoot, "app_data");
        var logDir = Path.Combine(appDataDir, "logs");
        return new AppPaths(dataRoot, appDataDir, logDir);
    }
}
