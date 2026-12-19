using ClipBridgeShell_CS.Core.Models;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Resolves the ownership boundaries used by the shell. Core owns
/// <see cref="DataRoot"/>; the shell owns <see cref="AppDataDir"/>,
/// <see cref="LogDir"/> and <see cref="SecretDir"/> and never writes inside the
/// Core-owned Profile tree.
/// </summary>
public sealed record AppPaths(
    string DataRoot,
    string AppDataDir,
    string LogDir,
    bool IsPortable = false)
{
    /// <summary>
    /// DPAPI ciphertext directory used by the portable-mode file backend. Installed
    /// builds keep DeviceKeys and unlock credentials in Credential Manager.
    /// </summary>
    public string SecretDir => Path.Combine(AppDataDir, "secrets");

    public static AppPaths Resolve(LaunchOptions options)
    {
        ArgumentNullException.ThrowIfNull(options);
        if (options.TestMode && !string.IsNullOrWhiteSpace(options.DataRoot))
        {
            var testRoot = options.DataRoot!;
            var testAppData = Path.Combine(testRoot, "app_data");
            return new AppPaths(
                testRoot,
                testAppData,
                Path.Combine(testAppData, "logs"),
                IsPortable: true);
        }

        return ResolveDefault();
    }

    public static AppPaths ResolveDefault()
    {
        var executableDir = AppContext.BaseDirectory;
        if (File.Exists(Path.Combine(executableDir, "ClipBridge.portable")))
        {
            var portableRoot = Path.Combine(executableDir, "data");
            var portableAppData = Path.Combine(portableRoot, "app_data");
            return new AppPaths(
                portableRoot,
                portableAppData,
                Path.Combine(portableAppData, "logs"),
                IsPortable: true);
        }

        var localAppData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
        if (string.IsNullOrWhiteSpace(localAppData))
        {
            localAppData = Path.Combine(executableDir, "data");
        }

        var dataRoot = Path.Combine(localAppData, "ClipBridge");
        var appDataDir = Path.Combine(dataRoot, "app_data");
        var logDir = Path.Combine(appDataDir, "logs");
        return new AppPaths(dataRoot, appDataDir, logDir);
    }
}
