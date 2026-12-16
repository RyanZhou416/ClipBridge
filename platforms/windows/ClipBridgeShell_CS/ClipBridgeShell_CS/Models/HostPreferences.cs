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

    public string CloseBehavior { get; init; } = "MinimizeToTray";

    public string HotkeyToggleQuickPaste { get; init; } = "Alt+V";

    public bool QuickPasteAutoPaste { get; init; } = true;

    public bool EnableLogsPage { get; init; } = true;

    public int LogRetentionDays { get; init; } = 30;
}

[JsonSourceGenerationOptions(
    WriteIndented = true,
    PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase)]
[JsonSerializable(typeof(HostPreferences))]
internal sealed partial class HostPreferencesJsonContext : JsonSerializerContext
{
}
