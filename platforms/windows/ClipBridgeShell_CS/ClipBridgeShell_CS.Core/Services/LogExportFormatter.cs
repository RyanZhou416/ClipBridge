using System.Globalization;
using System.Text;

using NativeCore = global::ClipBridge.Native.Core;
using NativeLog = global::ClipBridge.Native.LogStore;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// CSV and redacted diagnostics formatting for the Logs page. CSV is RFC 4180
/// (CRLF records, quoted fields, doubled quotes) and emits stable enum names.
/// Diagnostics output only contains version, profile id, an abbreviated endpoint
/// id, Core state, policy shape and log counters; never passwords, SAS values,
/// pair tickets, relay URLs or clipboard content.
/// </summary>
public static class LogExportFormatter
{
    private const string CsvHeader =
        "log_id,ts_ms,level,source,module,trace_id,profile_id,message,fields_json";

    private static readonly char[] CsvSpecialChars = new[] { ',', '"', '\r', '\n' };

    private static readonly string[] ByteUnits = new[] { "B", "KiB", "MiB", "GiB", "TiB" };

    public static string FormatCsv(IEnumerable<NativeLog.StoredLogEntry> entries)
    {
        var builder = new StringBuilder();
        builder.Append(CsvHeader).Append("\r\n");
        if (entries is null)
        {
            return builder.ToString();
        }

        foreach (var entry in entries)
        {
            if (entry is null)
            {
                continue;
            }

            builder.Append(entry.LogId.ToString(CultureInfo.InvariantCulture)).Append(',');
            builder.Append(entry.TsMs.ToString(CultureInfo.InvariantCulture)).Append(',');
            AppendCsvField(builder, LevelName(entry.Level));
            builder.Append(',');
            AppendCsvField(builder, SourceName(entry.Source));
            builder.Append(',');
            AppendCsvField(builder, entry.Module);
            builder.Append(',');
            AppendCsvField(builder, entry.TraceId);
            builder.Append(',');
            AppendCsvField(builder, entry.ProfileId);
            builder.Append(',');
            AppendCsvField(builder, entry.Message);
            builder.Append(',');
            AppendCsvField(builder, entry.FieldsJson);
            builder.Append("\r\n");
        }

        return builder.ToString();
    }

    public static string BuildDiagnosticsSummary(
        string appVersion,
        string profileId,
        string endpointId,
        string coreState,
        NativeCore.ProfilePolicy? policy,
        NativeLog.LogStats? logStats)
    {
        var builder = new StringBuilder();
        builder.AppendLine("ClipBridge diagnostics summary");
        builder.Append("app_version: ").AppendLine(OrPlaceholder(appVersion));
        builder.Append("profile_id: ").AppendLine(OrPlaceholder(profileId));
        builder.Append("endpoint_id: ").AppendLine(SummarizeEndpoint(endpointId));
        builder.Append("core_state: ").AppendLine(OrPlaceholder(coreState));
        if (policy is null)
        {
            builder.AppendLine("network: n/a");
            builder.AppendLine("download_dir: n/a");
            builder.AppendLine("hard_limits: n/a");
        }
        else
        {
            builder.Append("network: mdns=")
                .Append(policy.Network.MdnsEnabled ? "on" : "off")
                .Append(", relay=")
                .AppendLine(RelayMode(policy.Network.Relay));
            builder.Append("download_dir: ").AppendLine(RedactDirectory(policy.Transfer.DownloadDir));
            builder.Append("hard_limits: text=")
                .Append(FormatBytes(policy.Limits.HardTextBytes))
                .Append(", image=")
                .Append(FormatBytes(policy.Limits.HardImageBytes))
                .Append(", file_total=")
                .AppendLine(FormatBytes(policy.Limits.HardFileTotalBytes));
        }

        if (logStats is null)
        {
            builder.AppendLine("log_stats: n/a");
        }
        else
        {
            builder.Append("log_stats: rows=")
                .Append(logStats.TotalRows.ToString(CultureInfo.InvariantCulture))
                .Append(", dropped=")
                .Append(logStats.DroppedTotal.ToString(CultureInfo.InvariantCulture))
                .Append(", db_bytes=")
                .Append(logStats.DbBytes.ToString(CultureInfo.InvariantCulture))
                .Append(", flush_failures=")
                .AppendLine(logStats.FlushFailures.ToString(CultureInfo.InvariantCulture));
        }

        return builder.ToString();
    }

    private static void AppendCsvField(StringBuilder builder, string? value)
    {
        if (string.IsNullOrEmpty(value))
        {
            return;
        }

        if (value.IndexOfAny(CsvSpecialChars) < 0)
        {
            builder.Append(value);
            return;
        }

        builder.Append('"');
        foreach (var character in value)
        {
            if (character == '"')
            {
                builder.Append('"');
            }

            builder.Append(character);
        }

        builder.Append('"');
    }

    private static string OrPlaceholder(string? value) =>
        string.IsNullOrWhiteSpace(value) ? "n/a" : value.Trim();

    private static string SummarizeEndpoint(string? endpointId)
    {
        if (string.IsNullOrWhiteSpace(endpointId))
        {
            return "n/a";
        }

        var trimmed = endpointId.Trim();
        return trimmed.Length <= 8 ? trimmed : trimmed[..8] + "...";
    }

    private static string RelayMode(NativeCore.RelayConfig? relay) => relay switch
    {
        NativeCore.RelayConfig.Disabled => "disabled",
        NativeCore.RelayConfig.Default => "default",
        NativeCore.RelayConfig.Custom => "custom",
        _ => "unknown",
    };

    private static string RedactDirectory(string? path)
    {
        if (string.IsNullOrWhiteSpace(path))
        {
            return "n/a";
        }

        try
        {
            var trimmed = path.TrimEnd(
                Path.DirectorySeparatorChar,
                Path.AltDirectorySeparatorChar);
            var name = Path.GetFileName(trimmed);
            return string.IsNullOrEmpty(name) ? "n/a" : name;
        }
        catch (Exception)
        {
            return "n/a";
        }
    }

    private static string FormatBytes(ulong bytes)
    {
        var value = (double)bytes;
        var unit = 0;
        while (value >= 1024d && unit < ByteUnits.Length - 1)
        {
            value /= 1024d;
            unit++;
        }

        return unit == 0
            ? bytes.ToString(CultureInfo.InvariantCulture) + " B"
            : value.ToString("0.##", CultureInfo.InvariantCulture) + " " + ByteUnits[unit];
    }

    private static string LevelName(NativeLog.StoreLogLevel level) => level switch
    {
        NativeLog.StoreLogLevel.Trace => "Trace",
        NativeLog.StoreLogLevel.Debug => "Debug",
        NativeLog.StoreLogLevel.Info => "Info",
        NativeLog.StoreLogLevel.Warn => "Warn",
        NativeLog.StoreLogLevel.Error => "Error",
        _ => "Info",
    };

    private static string SourceName(NativeLog.StoreLogSource source) => source switch
    {
        NativeLog.StoreLogSource.Core => "Core",
        NativeLog.StoreLogSource.HostILogger => "HostILogger",
        NativeLog.StoreLogSource.OsLog => "OsLog",
        NativeLog.StoreLogSource.Bootstrap => "Bootstrap",
        NativeLog.StoreLogSource.LogStore => "LogStore",
        _ => "Core",
    };
}
