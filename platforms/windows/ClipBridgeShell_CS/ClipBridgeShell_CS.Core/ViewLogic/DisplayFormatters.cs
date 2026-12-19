using System.Globalization;

namespace ClipBridgeShell_CS.Core.ViewLogic;

public readonly record struct PeerSharingSummary(
    int TrustedCount,
    int OutboundAllowedCount,
    int InboundAllowedCount,
    int OnlineCount);

/// <summary>
/// Pure, UI-framework-free display formatters and peer summary reducers
/// (mirrors Argus's argus-view-logic separation for deterministic unit testing).
/// </summary>
public static class DisplayFormatters
{
    public static string FormatSas(string? sas)
    {
        var trimmed = (sas ?? string.Empty).Trim();
        return trimmed.Length == 6 ? $"{trimmed[..3]} {trimmed[3..]}" : trimmed;
    }

    public static string FormatBytes(ulong bytes)
    {
        if (bytes < 1024)
        {
            return $"{bytes} B";
        }

        double value = bytes;
        string[] units = { "B", "KB", "MB", "GB", "TB" };
        var unitIndex = 0;
        while (value >= 1024.0 && unitIndex < units.Length - 1)
        {
            value /= 1024.0;
            unitIndex++;
        }

        return string.Format(CultureInfo.InvariantCulture, "{0:0.#} {1}", value, units[unitIndex]);
    }

    public static PeerSharingSummary SummarizePeers(
        IEnumerable<(bool IsTrusted, bool ShareTo, bool AcceptFrom, bool IsOnline)> peers)
    {
        ArgumentNullException.ThrowIfNull(peers);

        var trusted = 0;
        var outbound = 0;
        var inbound = 0;
        var online = 0;
        foreach (var peer in peers)
        {
            if (peer.IsOnline)
            {
                online++;
            }

            if (!peer.IsTrusted)
            {
                continue;
            }

            trusted++;
            if (peer.ShareTo)
            {
                outbound++;
            }

            if (peer.AcceptFrom)
            {
                inbound++;
            }
        }

        return new PeerSharingSummary(trusted, outbound, inbound, online);
    }

    public static string ResolveImageExtension(string? mime)
    {
        var normalized = (mime ?? string.Empty).Trim().ToLowerInvariant();
        var semi = normalized.IndexOf(';');
        if (semi >= 0)
        {
            normalized = normalized[..semi].Trim();
        }

        return normalized switch
        {
            "image/jpeg" or "image/jpg" => ".jpg",
            "image/webp" => ".webp",
            "image/gif" => ".gif",
            "image/bmp" => ".bmp",
            "image/tiff" => ".tiff",
            _ => ".png",
        };
    }
}
