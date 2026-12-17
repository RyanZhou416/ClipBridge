using System.Globalization;
using System.Text;

using NativeLog = global::ClipBridge.Native.LogStore;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>One projected log record and the single display line it renders as.</summary>
public sealed record LogLineEntry(long LogId, string DisplayLine, NativeLog.StoredLogEntry Record);

/// <summary>
/// Builds the bounded, LF-only document consumed by the bundled offline Monaco
/// editor. Every displayed record is exactly one line that satisfies the
/// page's protocol checks: non-empty, at most 1024 UTF-16 code units and free of
/// all control / Unicode line-separator characters. Offsets are UTF-16 code
/// units over the LF-joined document; record spans exclude the separator.
/// </summary>
public sealed class LogDocumentProjection
{
    /// <summary>Protocol version shared with <c>Assets/LogDocument/editor.js</c>.</summary>
    public const int ProtocolVersion = 1;

    /// <summary>Maximum number of lines retained in the editor document.</summary>
    public const int MaxDocumentLines = 5000;

    /// <summary>Maximum UTF-16 length of one display line.</summary>
    public const int MaxLineLength = 1024;

    private const char Separator = '\n';

    private readonly object _gate = new();
    private LogLineEntry[] _entries = [];
    private string[] _lines = [];
    private int[] _starts = [];
    private int[] _ends = [];
    private int _documentLength;
    private long _lastLogId;

    /// <summary>Oldest-to-newest projected records (top to bottom).</summary>
    public IReadOnlyList<LogLineEntry> Entries
    {
        get
        {
            lock (_gate)
            {
                return _entries;
            }
        }
    }

    /// <summary>Highest retained <c>LogId</c>; zero when the document is empty.</summary>
    public long LastLogId
    {
        get
        {
            lock (_gate)
            {
                return _lastLogId;
            }
        }
    }

    /// <summary>
    /// Projects a raw string onto one protocol-valid display line: CR/LF/TAB
    /// become spaces, every other control character (including C1 controls and
    /// U+2028/U+2029) is removed, empty text becomes <c>(empty)</c>, and the
    /// result is truncated to 1024 UTF-16 units without splitting a surrogate pair.
    /// </summary>
    public static string SanitizeLine(string raw)
    {
        if (string.IsNullOrEmpty(raw))
        {
            return "(empty)";
        }

        var builder = new StringBuilder(Math.Min(raw.Length, MaxLineLength + 16));
        foreach (var value in raw)
        {
            if (value is '\r' or '\n' or '\t')
            {
                builder.Append(' ');
                continue;
            }

            if (IsForbidden(value))
            {
                continue;
            }

            builder.Append(value);
        }

        if (builder.Length == 0)
        {
            return "(empty)";
        }

        if (builder.Length <= MaxLineLength)
        {
            return builder.ToString();
        }

        var length = MaxLineLength;
        if (char.IsHighSurrogate(builder[length - 1]) && char.IsLowSurrogate(builder[length]))
        {
            length--;
        }

        return builder.ToString(0, length);
    }

    /// <summary>
    /// Formats one stored record as
    /// <c>"[yyyy-MM-dd HH:mm:ss.fff] [LEVEL] [SOURCE] module: message"</c> and
    /// sanitizes the composed line so it always satisfies the editor protocol.
    /// </summary>
    public static string FormatLine(NativeLog.StoredLogEntry entry)
    {
        ArgumentNullException.ThrowIfNull(entry);
        var composed = string.Concat(
            "[",
            FormatTimestamp(entry.TsMs),
            "] [",
            LevelText(entry.Level),
            "] [",
            SourceText(entry.Source),
            "] ",
            entry.Module,
            ": ",
            entry.Message);
        return SanitizeLine(composed);
    }

    /// <summary>
    /// Replaces the whole document from <paramref name="entries"/>, sorted by
    /// <c>LogId</c> ascending and keeping only the newest 5000 records.
    /// </summary>
    public string[] Replace(IReadOnlyList<NativeLog.StoredLogEntry> entries)
    {
        ArgumentNullException.ThrowIfNull(entries);
        var sorted = new List<NativeLog.StoredLogEntry>(entries.Count);
        foreach (var entry in entries)
        {
            if (entry is not null)
            {
                sorted.Add(entry);
            }
        }

        sorted.Sort(static (left, right) => left.LogId.CompareTo(right.LogId));
        var skip = Math.Max(0, sorted.Count - MaxDocumentLines);
        var count = sorted.Count - skip;
        var projected = new LogLineEntry[count];
        var lines = new string[count];
        for (var index = 0; index < count; index++)
        {
            var entry = sorted[skip + index];
            var line = FormatLine(entry);
            projected[index] = new LogLineEntry(entry.LogId, line, entry);
            lines[index] = line;
        }

        lock (_gate)
        {
            ApplyLocked(projected, lines);
            return (string[])lines.Clone();
        }
    }

    /// <summary>
    /// Appends records with <c>LogId &gt; LastLogId</c> and trims the head when
    /// the document would exceed 5000 lines. The result maps directly onto the
    /// protocol <c>patch</c> message (<c>removeHead</c>, <c>append</c>).
    /// </summary>
    public (int RemoveHead, string[] AppendLines) AppendIncremental(
        IReadOnlyList<NativeLog.StoredLogEntry> newerEntries)
    {
        ArgumentNullException.ThrowIfNull(newerEntries);
        lock (_gate)
        {
            var lastId = _lastLogId;
            var fresh = new List<NativeLog.StoredLogEntry>();
            foreach (var entry in newerEntries)
            {
                if (entry is not null && entry.LogId > lastId)
                {
                    fresh.Add(entry);
                }
            }

            if (fresh.Count == 0)
            {
                return (0, Array.Empty<string>());
            }

            fresh.Sort(static (left, right) => left.LogId.CompareTo(right.LogId));
            var existingCount = _entries.Length;
            var excess = Math.Max(0, existingCount + fresh.Count - MaxDocumentLines);
            var removeHead = Math.Min(excess, existingCount);
            var freshSkip = excess - removeHead;
            var appendCount = fresh.Count - freshSkip;
            var appendLines = new string[appendCount];
            for (var index = 0; index < appendCount; index++)
            {
                appendLines[index] = FormatLine(fresh[freshSkip + index]);
            }

            var kept = existingCount - removeHead;
            var total = kept + appendCount;
            var projected = new LogLineEntry[total];
            var lines = new string[total];
            Array.Copy(_entries, removeHead, projected, 0, kept);
            Array.Copy(_lines, removeHead, lines, 0, kept);
            for (var index = 0; index < appendCount; index++)
            {
                var entry = fresh[freshSkip + index];
                projected[kept + index] = new LogLineEntry(entry.LogId, appendLines[index], entry);
                lines[kept + index] = appendLines[index];
            }

            ApplyLocked(projected, lines);
            return (removeHead, appendLines);
        }
    }

    /// <summary>
    /// Maps a document selection back to the records it touches. A non-empty
    /// selection returns every line whose span intersects <c>[start, end)</c>.
    /// An empty selection uses <paramref name="pointerOffset"/> with caret
    /// semantics: a caret at a line's end addresses that line, a caret at the
    /// next line's start addresses the next line.
    /// </summary>
    public IReadOnlyList<LogLineEntry> ResolveSelection(
        int startOffset,
        int endOffset,
        int? pointerOffset = null)
    {
        lock (_gate)
        {
            if (_entries.Length == 0)
            {
                return Array.Empty<LogLineEntry>();
            }

            if (startOffset == endOffset)
            {
                if (!pointerOffset.HasValue)
                {
                    return Array.Empty<LogLineEntry>();
                }

                var caret = Clamp(pointerOffset.Value, 0, _documentLength);
                for (var index = 0; index < _entries.Length; index++)
                {
                    if (_starts[index] <= caret && caret <= _ends[index])
                    {
                        return new[] { _entries[index] };
                    }
                }

                return Array.Empty<LogLineEntry>();
            }

            var start = Clamp(Math.Min(startOffset, endOffset), 0, _documentLength);
            var end = Clamp(Math.Max(startOffset, endOffset), 0, _documentLength);
            if (start >= end)
            {
                return Array.Empty<LogLineEntry>();
            }

            var selected = new List<LogLineEntry>();
            for (var index = 0; index < _entries.Length; index++)
            {
                if (_starts[index] < end && _ends[index] > start)
                {
                    selected.Add(_entries[index]);
                }
            }

            return selected;
        }
    }

    /// <summary>Returns the exact characters of the selection, clamped to the document.</summary>
    public string ExtractSelectionText(int startOffset, int endOffset)
    {
        if (endOffset <= startOffset)
        {
            return string.Empty;
        }

        string[] lines;
        lock (_gate)
        {
            lines = _lines;
        }

        var text = string.Join(Separator, lines);
        var start = Clamp(startOffset, 0, text.Length);
        var end = Clamp(endOffset, 0, text.Length);
        return end > start ? text.Substring(start, end - start) : string.Empty;
    }

    /// <summary>Copies the selected records as full sanitized display lines.</summary>
    public static string FormatFullRecords(IEnumerable<NativeLog.StoredLogEntry> entries)
    {
        if (entries is null)
        {
            return string.Empty;
        }

        var builder = new StringBuilder();
        var first = true;
        foreach (var entry in entries)
        {
            if (entry is null)
            {
                continue;
            }

            if (!first)
            {
                builder.Append(Separator);
            }

            builder.Append(FormatLine(entry));
            first = false;
        }

        return builder.ToString();
    }

    /// <summary>
    /// Copies only the record bodies. Newlines inside a body are preserved; no
    /// metadata is included.
    /// </summary>
    public static string FormatMessagesOnly(IEnumerable<NativeLog.StoredLogEntry> entries)
    {
        if (entries is null)
        {
            return string.Empty;
        }

        var builder = new StringBuilder();
        var first = true;
        foreach (var entry in entries)
        {
            if (entry is null)
            {
                continue;
            }

            if (!first)
            {
                builder.Append(Separator);
            }

            builder.Append(entry.Message);
            first = false;
        }

        return builder.ToString();
    }

    private void ApplyLocked(LogLineEntry[] entries, string[] lines)
    {
        _entries = entries;
        _lines = lines;
        _starts = new int[entries.Length];
        _ends = new int[entries.Length];
        var offset = 0;
        for (var index = 0; index < entries.Length; index++)
        {
            _starts[index] = offset;
            _ends[index] = offset + lines[index].Length;
            offset = _ends[index] + 1;
        }

        _documentLength = entries.Length == 0 ? 0 : _ends[^1];
        _lastLogId = entries.Length == 0 ? 0 : entries[^1].LogId;
    }

    private static int Clamp(int value, int min, int max) =>
        value < min ? min : value > max ? max : value;

    private static bool IsForbidden(char value) =>
        value < '\u0020'
        || (value >= '\u007f' && value <= '\u009f')
        || value == '\u2028'
        || value == '\u2029';

    private static string FormatTimestamp(long tsMs)
    {
        const long MinTsMs = -62135596800000L;
        const long MaxTsMs = 253402300799999L;
        var clamped = tsMs < MinTsMs ? MinTsMs : tsMs > MaxTsMs ? MaxTsMs : tsMs;
        return DateTimeOffset.FromUnixTimeMilliseconds(clamped)
            .ToLocalTime()
            .ToString("yyyy-MM-dd HH:mm:ss.fff", CultureInfo.InvariantCulture);
    }

    private static string LevelText(NativeLog.StoreLogLevel level) => level switch
    {
        NativeLog.StoreLogLevel.Trace => "TRACE",
        NativeLog.StoreLogLevel.Debug => "DEBUG",
        NativeLog.StoreLogLevel.Info => "INFO",
        NativeLog.StoreLogLevel.Warn => "WARN",
        NativeLog.StoreLogLevel.Error => "ERROR",
        _ => "INFO",
    };

    private static string SourceText(NativeLog.StoreLogSource source) => source switch
    {
        NativeLog.StoreLogSource.Core => "CORE",
        NativeLog.StoreLogSource.HostILogger => "HOSTILOGGER",
        NativeLog.StoreLogSource.OsLog => "OSLOG",
        NativeLog.StoreLogSource.Bootstrap => "BOOTSTRAP",
        NativeLog.StoreLogSource.LogStore => "LOGSTORE",
        _ => "CORE",
    };
}
