using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Portable representation of ClipBridge host preferences. Machine-bound and
/// security-sensitive fields are governed by the single-source boundary in
/// <see cref="SettingsTransfer.ApplyLocalBoundary"/>.
/// </summary>
public sealed record PortablePreferencesRecord
{
    public string Theme { get; init; } = "System";

    public string Language { get; init; } = "System";

    public string BackgroundImagePath { get; init; } = string.Empty;

    public bool DisableAcrylicOnStatsCards { get; init; } = false;

    public string CloseBehavior { get; init; } = "MinimizeToTray";

    public bool ShowFirstCloseHint { get; init; } = true;

    public string HotkeyToggleQuickPaste { get; init; } = "Alt+V";

    public bool QuickPasteAutoPaste { get; init; } = true;

    public bool EnableLogsPage { get; init; } = true;

    public int LogRetentionDays { get; init; } = 30;

    public string ShellMinLogLevel { get; init; } = "Info";

    public bool LaunchOnStartup { get; init; } = false;

    public bool HistorySelectWritesClipboard { get; init; } = false;

    public bool EnableLocalMcp { get; init; } = false;

    public bool LocalMcpAllowWrite { get; init; } = false;

    public Dictionary<string, string> PeerNotes { get; init; } = new(StringComparer.OrdinalIgnoreCase);
}

public sealed record SettingsTransferEnvelope(
    int SchemaVersion,
    string ExportedAtUtc,
    PortablePreferencesRecord Preferences);

[JsonSourceGenerationOptions(
    WriteIndented = true,
    PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase,
    DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull)]
[JsonSerializable(typeof(SettingsTransferEnvelope))]
[JsonSerializable(typeof(PortablePreferencesRecord))]
internal sealed partial class SettingsTransferJsonContext : JsonSerializerContext
{
}

/// <summary>
/// Portable export/import of host preferences using a single-source local
/// boundary (<see cref="ApplyLocalBoundary"/>) so machine-local paths,
/// startup registration, onboarding state, peer notes, and security-sensitive
/// local service toggles never leak on export and are never overwritten on import.
/// </summary>
public static class SettingsTransfer
{
    public const int FormatVersion = 1;
    public const int MaxImportBytes = 2 * 1024 * 1024;

    /// <summary>
    /// Single source of truth for machine-bound and security-sensitive fields.
    /// Export passes <c>new PortablePreferencesRecord()</c> as <paramref name="local"/>
    /// so local fields reset to defaults; import passes the running machine's
    /// current settings so local values survive untouched.
    /// </summary>
    public static PortablePreferencesRecord ApplyLocalBoundary(
        PortablePreferencesRecord target,
        PortablePreferencesRecord local)
    {
        ArgumentNullException.ThrowIfNull(target);
        ArgumentNullException.ThrowIfNull(local);
        return target with
        {
            BackgroundImagePath = local.BackgroundImagePath,
            ShowFirstCloseHint = local.ShowFirstCloseHint,
            LaunchOnStartup = local.LaunchOnStartup,
            EnableLocalMcp = local.EnableLocalMcp,
            LocalMcpAllowWrite = local.LocalMcpAllowWrite,
            PeerNotes = new Dictionary<string, string>(local.PeerNotes, StringComparer.OrdinalIgnoreCase),
        };
    }

    public static string SerializeExport(PortablePreferencesRecord current, DateTimeOffset? nowUtc = null)
    {
        ArgumentNullException.ThrowIfNull(current);
        var sanitized = ApplyLocalBoundary(current, new PortablePreferencesRecord());
        var envelope = new SettingsTransferEnvelope(
            FormatVersion,
            (nowUtc ?? DateTimeOffset.UtcNow).ToString("O"),
            sanitized);
        return JsonSerializer.Serialize(envelope, SettingsTransferJsonContext.Default.SettingsTransferEnvelope);
    }

    public static PortablePreferencesRecord DeserializeImport(
        string json,
        PortablePreferencesRecord currentLocal)
    {
        ArgumentNullException.ThrowIfNull(json);
        ArgumentNullException.ThrowIfNull(currentLocal);

        if (Encoding.UTF8.GetByteCount(json) > MaxImportBytes)
        {
            throw new InvalidDataException($"Settings import exceeds {MaxImportBytes} bytes.");
        }

        var envelope = JsonSerializer.Deserialize(json, SettingsTransferJsonContext.Default.SettingsTransferEnvelope)
            ?? throw new InvalidDataException("Settings import payload is empty or invalid.");

        if (envelope.SchemaVersion != FormatVersion)
        {
            throw new InvalidDataException($"Unsupported settings schemaVersion {envelope.SchemaVersion} (expected {FormatVersion}).");
        }

        if (envelope.Preferences is null)
        {
            throw new InvalidDataException("Settings import payload is missing preferences.");
        }

        var merged = ApplyLocalBoundary(envelope.Preferences, currentLocal);
        return merged with
        {
            LogRetentionDays = Math.Clamp(merged.LogRetentionDays, 1, 365),
        };
    }
}
