using System.Text;
using System.Text.Json;
using ClipBridgeShell_CS.Models;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Persists host UI preferences as source-generated System.Text.Json in
/// <c>&lt;app_data_dir&gt;/settings.json</c>. No reflection serialization.
/// </summary>
public sealed class LocalSettingsService
{
    private readonly SemaphoreSlim _gate = new(1, 1);
    private HostPreferences _current = new();

    public LocalSettingsService(string appDataDir)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(appDataDir);
        AppDataDir = Path.GetFullPath(appDataDir);
        SettingsPath = Path.Combine(AppDataDir, "settings.json");
    }

    public string AppDataDir
    {
        get;
    }

    public string SettingsPath
    {
        get;
    }

    public HostPreferences Current => Volatile.Read(ref _current);

    public event EventHandler<HostPreferences>? Changed;

    public async Task<HostPreferences> LoadAsync(CancellationToken cancellationToken = default)
    {
        await _gate.WaitAsync(cancellationToken).ConfigureAwait(false);
        try
        {
            if (File.Exists(SettingsPath))
            {
                try
                {
                    var json = await File.ReadAllTextAsync(SettingsPath, cancellationToken)
                        .ConfigureAwait(false);
                    var loaded = JsonSerializer.Deserialize(
                        json,
                        HostPreferencesJsonContext.Default.HostPreferences);
                    if (loaded is not null)
                    {
                        Volatile.Write(ref _current, loaded);
                    }
                }
                catch (IOException)
                {
                    // A missing or unreadable preference file must not block startup.
                }
                catch (UnauthorizedAccessException)
                {
                    // Fall back to in-memory defaults; the caller can surface diagnostics.
                }
                catch (JsonException)
                {
                    // A corrupt preference file falls back to defaults instead of crashing.
                }
            }

            Changed?.Invoke(this, Current);
            return Current;
        }
        finally
        {
            _gate.Release();
        }
    }

    public async Task SaveAsync(
        HostPreferences preferences,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(preferences);
        await _gate.WaitAsync(cancellationToken).ConfigureAwait(false);
        try
        {
            Directory.CreateDirectory(AppDataDir);
            var json = JsonSerializer.Serialize(
                preferences,
                HostPreferencesJsonContext.Default.HostPreferences);
            var temporaryPath = SettingsPath + ".tmp";
            await File.WriteAllTextAsync(
                temporaryPath,
                json,
                Encoding.UTF8,
                cancellationToken).ConfigureAwait(false);
            File.Move(temporaryPath, SettingsPath, overwrite: true);
            Volatile.Write(ref _current, preferences);
            Changed?.Invoke(this, preferences);
        }
        finally
        {
            _gate.Release();
        }
    }
}
