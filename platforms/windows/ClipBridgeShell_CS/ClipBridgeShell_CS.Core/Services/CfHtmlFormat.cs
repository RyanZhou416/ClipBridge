using System.Globalization;
using System.Text;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Windows <c>CF_HTML</c> (<c>Version:0.9</c>) header writer and reader. Every
/// offset is a UTF-8 byte offset measured from the first byte of the clipboard
/// payload; character counts are never used because Chinese and Emoji fragments
/// are multi-byte in UTF-8.
/// </summary>
public static class CfHtmlFormat
{
    private const string VersionLine = "Version:0.9\r\n";
    private const string StartHtmlKey = "StartHTML:";
    private const string EndHtmlKey = "EndHTML:";
    private const string StartFragmentKey = "StartFragment:";
    private const string EndFragmentKey = "EndFragment:";
    private const string StartMarker = "<!--StartFragment-->";
    private const string EndMarker = "<!--EndFragment-->";
    private const string HtmlPrefix = "<html><body>\r\n" + StartMarker;
    private const string HtmlSuffix = EndMarker + "\r\n</body></html>";
    private const int OffsetDigits = 8;
    private const long MaxOffset = 99_999_999L;

    /// <summary>
    /// Builds a complete <c>CF_HTML</c> payload (header, markers and the fragment)
    /// as UTF-8 bytes.
    /// </summary>
    public static byte[] Format(string htmlFragment)
    {
        ArgumentNullException.ThrowIfNull(htmlFragment);
        var prefixBytes = Encoding.UTF8.GetByteCount(HtmlPrefix);
        var fragmentBytes = Encoding.UTF8.GetByteCount(htmlFragment);
        var suffixBytes = Encoding.UTF8.GetByteCount(HtmlSuffix);
        var headerLength = GetHeaderLength();
        var startHtml = (long)headerLength;
        var startFragment = startHtml + prefixBytes;
        var endFragment = startFragment + fragmentBytes;
        var endHtml = endFragment + suffixBytes;
        if (endHtml > MaxOffset)
        {
            throw new ArgumentException(
                "CF_HTML payload exceeds the 8-digit offset range.",
                nameof(htmlFragment));
        }

        var header = BuildHeader(startHtml, endHtml, startFragment, endFragment);
        var headerBytes = Encoding.ASCII.GetBytes(header);
        if (headerBytes.Length != headerLength)
        {
            throw new InvalidOperationException("CF_HTML header length changed unexpectedly.");
        }

        var htmlBytes = Encoding.UTF8.GetBytes(string.Concat(HtmlPrefix, htmlFragment, HtmlSuffix));
        var result = new byte[headerBytes.Length + htmlBytes.Length];
        headerBytes.CopyTo(result, 0);
        htmlBytes.CopyTo(result, headerBytes.Length);
        return result;
    }

    /// <summary>
    /// Extracts the fragment between <c>StartFragment</c> and <c>EndFragment</c>.
    /// Returns <c>null</c> when the header is missing or the offsets are invalid.
    /// </summary>
    public static string? TryExtractFragment(ReadOnlySpan<byte> cfHtmlUtf8)
    {
        if (cfHtmlUtf8.IsEmpty)
        {
            return null;
        }

        var startFragment = -1;
        var endFragment = -1;
        var index = 0;
        for (var lineNumber = 0; lineNumber < 64 && index < cfHtmlUtf8.Length; lineNumber++)
        {
            var remaining = cfHtmlUtf8[index..];
            var newline = remaining.IndexOf((byte)'\n');
            ReadOnlySpan<byte> line;
            int next;
            if (newline < 0)
            {
                line = remaining;
                next = cfHtmlUtf8.Length;
            }
            else
            {
                line = remaining[..newline];
                next = index + newline + 1;
            }

            if (!line.IsEmpty && line[^1] == (byte)'\r')
            {
                line = line[..^1];
            }

            if (line.IsEmpty || line[0] == (byte)'<')
            {
                break;
            }

            if (TryReadOffset(line, StartFragmentKey, out var parsedStart))
            {
                startFragment = parsedStart;
            }
            else if (TryReadOffset(line, EndFragmentKey, out var parsedEnd))
            {
                endFragment = parsedEnd;
            }

            index = next;
            if (startFragment >= 0 && endFragment >= 0)
            {
                break;
            }
        }

        if (startFragment < 0
            || endFragment < 0
            || startFragment > endFragment
            || endFragment > cfHtmlUtf8.Length)
        {
            return null;
        }

        return Encoding.UTF8.GetString(cfHtmlUtf8[startFragment..endFragment]);
    }

    private static int GetHeaderLength() => BuildHeader(0, 0, 0, 0).Length;

    private static string BuildHeader(
        long startHtml,
        long endHtml,
        long startFragment,
        long endFragment)
    {
        var builder = new StringBuilder(128);
        builder.Append(VersionLine);
        builder.Append(StartHtmlKey).Append(FormatOffset(startHtml)).Append("\r\n");
        builder.Append(EndHtmlKey).Append(FormatOffset(endHtml)).Append("\r\n");
        builder.Append(StartFragmentKey).Append(FormatOffset(startFragment)).Append("\r\n");
        builder.Append(EndFragmentKey).Append(FormatOffset(endFragment)).Append("\r\n");
        return builder.ToString();
    }

    private static string FormatOffset(long value) =>
        value.ToString(
            "D" + OffsetDigits.ToString(CultureInfo.InvariantCulture),
            CultureInfo.InvariantCulture);

    private static bool TryReadOffset(ReadOnlySpan<byte> line, string key, out int value)
    {
        value = 0;
        if (line.Length < key.Length + 1)
        {
            return false;
        }

        for (var index = 0; index < key.Length; index++)
        {
            if (line[index] != (byte)key[index])
            {
                return false;
            }
        }

        var parsed = 0;
        foreach (var digit in line[key.Length..])
        {
            if (digit < (byte)'0' || digit > (byte)'9')
            {
                return false;
            }

            var numeric = digit - (byte)'0';
            if (parsed > (int.MaxValue - numeric) / 10)
            {
                return false;
            }

            parsed = (parsed * 10) + numeric;
        }

        value = parsed;
        return true;
    }
}
