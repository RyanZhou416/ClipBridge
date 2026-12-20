using System.IO.Compression;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.RegularExpressions;

using ClipBridgeShell_CS.Core.ViewLogic;

namespace ClipBridgeShell_CS.Core.Services;

public sealed record DiagnosticsBundleInput(
    string AppVersion,
    string DiagnosticsSummaryText,
    PortablePreferencesRecord Preferences,
    IReadOnlyList<TelemetrySamplePoint> TelemetrySamples,
    string? RecentLogsText = null);

/// <summary>
/// Builds a Zero-PII, path-redacted diagnostic ZIP archive for triage without
/// ever including clipboard payloads, secrets, keys, or raw user profile paths.
/// Uses only .NET BCL compression APIs (zero NuGet, AOT/Trim clean).
/// </summary>
public static partial class DiagnosticsBundleBuilder
{
    public const int SchemaVersion = 1;
    public const int MaxLogChars = 64 * 1024;

    public static byte[] BuildZipBytes(DiagnosticsBundleInput input, DateTimeOffset? nowUtc = null)
    {
        ArgumentNullException.ThrowIfNull(input);
        var stamp = (nowUtc ?? DateTimeOffset.UtcNow).ToString("O");
        var prefsJson = SettingsTransfer.SerializeExport(input.Preferences, nowUtc);
        var csv = TelemetryExportFormatter.ToCsv(input.TelemetrySamples);
        var redactedSummary = RedactSensitivePaths(input.DiagnosticsSummaryText ?? string.Empty);
        var redactedLogs = RedactSensitivePaths(TruncateTail(input.RecentLogsText ?? string.Empty, MaxLogChars));

        var entries = new List<string>
        {
            "manifest.json",
            "preferences-redacted.json",
            "diagnostics-summary.txt",
            "telemetry-samples.csv",
        };
        if (!string.IsNullOrWhiteSpace(redactedLogs))
        {
            entries.Add("recent-logs-redacted.txt");
        }

        var manifest = new JsonObject
        {
            ["schemaVersion"] = SchemaVersion,
            ["zeroPii"] = true,
            ["exportedAtUtc"] = stamp,
            ["appVersion"] = input.AppVersion,
            ["osDescription"] = RuntimeInformation.OSDescription,
            ["processArchitecture"] = RuntimeInformation.ProcessArchitecture.ToString(),
            ["sampleCount"] = input.TelemetrySamples.Count,
            ["entries"] = new JsonArray(entries.Select(e => JsonValue.Create(e)).ToArray()),
        };

        using var memory = new MemoryStream();
        using (var archive = new ZipArchive(memory, ZipArchiveMode.Create, leaveOpen: true))
        {
            WriteUtf8Entry(archive, "manifest.json", manifest.ToJsonString(new JsonSerializerOptions { WriteIndented = true }));
            WriteUtf8Entry(archive, "preferences-redacted.json", prefsJson);
            WriteUtf8Entry(archive, "diagnostics-summary.txt", redactedSummary);
            WriteUtf8Entry(archive, "telemetry-samples.csv", csv);
            if (!string.IsNullOrWhiteSpace(redactedLogs))
            {
                WriteUtf8Entry(archive, "recent-logs-redacted.txt", redactedLogs);
            }
        }

        return memory.ToArray();
    }

    public static string RedactSensitivePaths(string text)
    {
        if (string.IsNullOrEmpty(text))
        {
            return string.Empty;
        }

        var scrubbed = WindowsUserPathRegex().Replace(text, @"$1\Users\<REDACTED>\");
        scrubbed = UnixHomePathRegex().Replace(scrubbed, "/home/<REDACTED>/");
        return scrubbed;
    }

    private static void WriteUtf8Entry(ZipArchive archive, string name, string content)
    {
        var entry = archive.CreateEntry(name, CompressionLevel.Optimal);
        using var stream = entry.Open();
        var bytes = Encoding.UTF8.GetBytes(content);
        stream.Write(bytes, 0, bytes.Length);
    }

    private static string TruncateTail(string text, int maxChars) =>
        text.Length <= maxChars ? text : text[^maxChars..];

    [GeneratedRegex(@"([A-Za-z]:)\\Users\\[^\\\r\n""'<>|]+\\", RegexOptions.IgnoreCase)]
    private static partial Regex WindowsUserPathRegex();

    [GeneratedRegex(@"/home/[^/\r\n""'<>|]+/", RegexOptions.IgnoreCase)]
    private static partial Regex UnixHomePathRegex();
}
