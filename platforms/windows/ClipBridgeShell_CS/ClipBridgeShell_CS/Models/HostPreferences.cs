using System.Text.Json.Serialization;

namespace ClipBridgeShell_CS.Models;

/// <summary>
/// Host UI preferences only. Business policy, limits, trust rules, and clipboard
/// state stay in Core's <c>profile_policy</c> and are never mirrored here.
/// </summary>
public sealed record HostPreferences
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

    /// <summary>
    /// Machine-local opt-in toggle for the local stdio/pipe MCP bridge (off by default).
    /// Never exported or overwritten by portable settings import.
    /// </summary>
    public bool EnableLocalMcp { get; init; } = false;

    /// <summary>
    /// Machine-local opt-in toggle granting MCP clients write access to clipboard.
    /// Ignored unless <see cref="EnableLocalMcp"/> is true; never imported from files.
    /// </summary>
    public bool LocalMcpAllowWrite { get; init; } = false;

    /// <summary>Machine-local remembered main window bounds; never exported/imported.</summary>
    public int? WindowX
    {
        get; init;
    }

    public int? WindowY
    {
        get; init;
    }

    public int? WindowWidth
    {
        get; init;
    }

    public int? WindowHeight
    {
        get; init;
    }

    public bool WindowMaximized { get; init; } = false;

    /// <summary>
    /// Display-only local notes keyed by peer EndpointId. Never synced across
    /// devices and never used for trust, sharing policy, or security decisions.
    /// </summary>
    public Dictionary<string, string> PeerNotes { get; init; } = new(StringComparer.OrdinalIgnoreCase);
}

[JsonSourceGenerationOptions(
    WriteIndented = true,
    PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase)]
[JsonSerializable(typeof(HostPreferences))]
internal sealed partial class HostPreferencesJsonContext : JsonSerializerContext
{
}
