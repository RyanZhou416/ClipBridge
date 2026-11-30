using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;

namespace ClipBridgeShell_CS.Models;

/// <summary>The bounded, localized text and record ranges submitted together to the log editor.</summary>
internal sealed class LogDocumentProjection
{
    internal const int MaxRecords = 5000;
    internal const int MaxLineLength = 1024;

    private readonly record struct Entry(LogRow Row, string Text, int Start)
    {
        internal int End => Start + Text.Length;
    }

    private readonly Entry[] _entries;
    private readonly string[] _levelNames;

    private LogDocumentProjection(Entry[] entries, string language, string[] levelNames, int textLength)
    {
        _entries = entries;
        _levelNames = levelNames;
        Language = language;
        TextLength = textLength;
    }

    internal static LogDocumentProjection Empty { get; } = new([], "", [], 0);
    internal int Count => _entries.Length;
    internal int TextLength
    {
        get;
    }
    internal string Language
    {
        get;
    }

    internal static LogDocumentProjection Build(IReadOnlyList<LogRow> rows, string language, string[] levelNames,
        LogDocumentProjection previous)
    {
        if (rows.Count > MaxRecords || levelNames.Length != 7)
        {
            throw new ArgumentException("Invalid log document window or level names.");
        }

        Dictionary<long, Entry>? reusable = null;
        if (previous.Language == language && previous._levelNames.AsSpan().SequenceEqual(levelNames) && previous.Count != 0)
        {
            reusable = new Dictionary<long, Entry>(previous.Count);
            foreach (var entry in previous._entries)
            {
                reusable.Add(entry.Row.Id, entry);
            }
        }

        var entries = new Entry[rows.Count];
        var offset = 0;
        for (var i = 0; i < rows.Count; i++)
        {
            var row = rows[i];
            var text = reusable is not null && reusable.TryGetValue(row.Id, out var old) && ReferenceEquals(row, old.Row)
                ? old.Text : FormatLine(row, language, levelNames);
            entries[i] = new Entry(row, text, offset);
            offset += text.Length + 1;
        }

        return new LogDocumentProjection(entries, language, levelNames, Math.Max(0, offset - 1));
    }

    /// <summary>A single rolling operation is possible only when an old suffix is the new prefix.</summary>
    internal bool TryGetTailPatch(LogDocumentProjection next, out int removeHead, out string[] append)
    {
        removeHead = 0;
        append = [];
        if (Language != next.Language)
        {
            return false;
        }

        if (next.Count == 0)
        {
            removeHead = Count;
            return true;
        }

        if (Count == 0)
        {
            append = next.GetLines();
            return true;
        }

        var firstId = next._entries[0].Row.Id;
        while (removeHead < Count && _entries[removeHead].Row.Id != firstId)
        {
            removeHead++;
        }

        var retained = Count - removeHead;
        if (retained == 0 || retained > next.Count)
        {
            return false;
        }

        for (var i = 0; i < retained; i++)
        {
            var old = _entries[removeHead + i];
            var current = next._entries[i];
            if (old.Row.Id != current.Row.Id || !string.Equals(old.Text, current.Text, StringComparison.Ordinal))
            {
                return false;
            }
        }

        append = next.GetLines(retained);
        return true;
    }

    internal string[] GetLines(int start = 0)
    {
        var lines = new string[Count - start];
        for (var i = 0; i < lines.Length; i++)
        {
            lines[i] = _entries[start + i].Text;
        }

        return lines;
    }

    internal LogRow? GetRowAtLine(int line) => line >= 1 && line <= Count ? _entries[line - 1].Row : null;

    internal string GetLevelName(LogRow row) => _levelNames.Length == 7
        ? _levelNames[row.Level is >= 0 and <= 5 ? row.Level : 6]
        : row.LevelName;

    internal int FindLine(long id)
    {
        for (var i = 0; i < Count; i++)
        {
            if (_entries[i].Row.Id == id)
            {
                return i + 1;
            }
        }

        return 0;
    }

    internal LogRow? GetRowAtCaret(int position)
    {
        if (!IsValidSelection(position, position) || Count == 0)
        {
            return null;
        }

        var index = FindFirstEndingAtOrAfter(position);
        return index < Count && position >= _entries[index].Start ? _entries[index].Row : null;
    }

    internal bool IsValidSelection(int start, int end) => 0 <= start && start <= end && end <= TextLength
        && !SplitsSurrogatePair(start) && !SplitsSurrogatePair(end);

    private bool SplitsSurrogatePair(int offset)
    {
        var index = FindFirstEndingAtOrAfter(offset);
        return index < Count && offset > _entries[index].Start && offset < _entries[index].End
            && char.IsLowSurrogate(_entries[index].Text[offset - _entries[index].Start]);
    }

    internal List<LogRow> GetSelectedRows(int start, int end, int? pointer = null)
    {
        var result = new List<LogRow>();
        if (!IsValidSelection(start, end))
        {
            return result;
        }

        if (start == end)
        {
            if (GetRowAtCaret(pointer ?? start) is LogRow row)
            {
                result.Add(row);
            }

            return result;
        }

        for (var i = FindFirstEndingAtOrAfter(start); i < Count && _entries[i].Start < end; i++)
        {
            if (_entries[i].End > start)
            {
                result.Add(_entries[i].Row);
            }
        }

        return result;
    }

    internal string GetSelectedText(int start, int end)
    {
        if (!IsValidSelection(start, end) || start == end)
        {
            return "";
        }

        var text = new StringBuilder(end - start);
        for (var i = FindFirstEndingAtOrAfter(start); i < Count && _entries[i].Start < end; i++)
        {
            var entry = _entries[i];
            var from = Math.Max(start, entry.Start);
            var to = Math.Min(end, entry.End);
            if (to > from)
            {
                text.Append(entry.Text.AsSpan(from - entry.Start, to - from));
            }

            if (i < Count - 1 && entry.End >= start && entry.End < end)
            {
                text.Append('\n');
            }
        }

        return text.ToString();
    }

    private int FindFirstEndingAtOrAfter(int offset)
    {
        var lo = 0;
        var hi = Count;
        while (lo < hi)
        {
            var mid = lo + (hi - lo) / 2;
            if (_entries[mid].End < offset)
            {
                lo = mid + 1;
            }
            else
            {
                hi = mid;
            }
        }

        return lo;
    }

    private static string FormatLine(LogRow row, string language, string[] levelNames)
    {
        var text = new StringBuilder(192);
        var time = row.Time.ToLocalTime().ToString("MM-dd HH:mm:ss.fff", CultureInfo.InvariantCulture);
        var level = levelNames[row.Level is >= 0 and <= 5 ? row.Level : 6];
        AppendField(text, time, 24);
        text.Append("  ");
        AppendField(text, level, 20);
        text.Append("  ");
        AppendField(text, row.Component ?? "", 48);
        text.Append("  ");
        AppendField(text, row.CategoryDisplay ?? "", 80);
        text.Append("  ");
        AppendField(text, row.GetMessageForLanguage(language) ?? "", MaxLineLength - text.Length);
        return text.ToString();
    }

    private static void AppendField(StringBuilder result, string value, int budget)
    {
        var start = result.Length;
        var end = start + budget;
        var i = 0;
        while (i < value.Length && result.Length < end)
        {
            var ch = value[i++];
            if (char.IsHighSurrogate(ch) && i < value.Length && char.IsLowSurrogate(value[i]))
            {
                if (result.Length + 2 > end)
                {
                    i--;
                    break;
                }

                result.Append(ch).Append(value[i++]);
            }
            else
            {
                result.Append(ch switch
                {
                    '\r' or '\n' or '\u2028' or '\u2029' => '⏎',
                    '\t' => '⇥',
                    _ when char.IsControl(ch) || char.IsSurrogate(ch) => '�',
                    _ => ch
                });
            }
        }

        if (i < value.Length)
        {
            if (result.Length == end)
            {
                var remove = char.IsLowSurrogate(result[result.Length - 1]) ? 2 : 1;
                result.Length -= remove;
            }

            result.Append('…');
        }
    }
}
