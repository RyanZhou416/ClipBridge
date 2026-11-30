using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text;
using ClipBridgeShell_CS.Interop;

namespace ClipBridgeShell_CS.Models;

/// <summary>
/// 日志行排序 / 去重身份。全部是纯函数，便于无 UI 的 headless 测试。
/// </summary>
internal static class LogRowIdentity
{
    /// <summary>
    /// 内容身份：时间戳、级别、组件、分类、显示消息、异常、属性。
    /// 使用“长度前缀 + 字段”编码，字段内容即使包含分隔符也不会产生歧义；
    /// 暂存日志与已回写数据库行若这些字段全相同才视为同一条日志。
    /// </summary>
    public static string ContentKey(LogRow row)
    {
        ArgumentNullException.ThrowIfNull(row);
        var builder = new StringBuilder(256);
        AppendField(builder, row.Time_Unix.ToString(CultureInfo.InvariantCulture));
        AppendField(builder, row.Level.ToString(CultureInfo.InvariantCulture));
        AppendField(builder, row.Component);
        AppendField(builder, row.Category);
        AppendField(builder, row.Message);
        AppendField(builder, row.Exception);
        AppendField(builder, row.Props_Json);
        return builder.ToString();
    }

    private static void AppendField(StringBuilder builder, string? value)
    {
        value ??= string.Empty;
        builder.Append(value.Length);
        builder.Append(':');
        builder.Append(value);
    }

    /// <summary>
    /// 显示顺序：时间升序；同一时间戳下真实数据库 ID 升序。
    /// 暂存日志使用负数临时 ID，同一时间戳下按分配顺序（ID 递减）排列，保证先读到的更旧行在前。
    /// </summary>
    public static int Compare(LogRow? left, LogRow? right)
    {
        if (ReferenceEquals(left, right))
        {
            return 0;
        }

        if (left is null)
        {
            return -1;
        }

        if (right is null)
        {
            return 1;
        }

        var byTime = left.Time_Unix.CompareTo(right.Time_Unix);
        if (byTime != 0)
        {
            return byTime;
        }

        if (left.Id < 0 && right.Id < 0)
        {
            return right.Id.CompareTo(left.Id);
        }

        if (left.Id < 0)
        {
            return -1;
        }

        if (right.Id < 0)
        {
            return 1;
        }

        return left.Id.CompareTo(right.Id);
    }
}

/// <summary>
/// 已加载窗口的过滤条件。搜索匹配 <see cref="LogRow.DisplayMessage"/>（当前语言）、
/// 分类、组件、异常与级别名；组件/分类集合为空表示不过滤。
/// </summary>
internal sealed class LogFilterCriteria
{
    public static LogFilterCriteria Empty
    {
        get;
    } = new(
        searchText: null,
        startTime: null,
        endTime: null,
        levels: new[] { 0, 1, 2, 3, 4, 5 },
        components: Array.Empty<string>(),
        categories: Array.Empty<string>());

    private readonly HashSet<int> _levels;
    private readonly HashSet<string> _components;
    private readonly HashSet<string> _categories;

    public LogFilterCriteria(
        string? searchText,
        DateTimeOffset? startTime,
        DateTimeOffset? endTime,
        IEnumerable<int>? levels,
        IEnumerable<string>? components,
        IEnumerable<string>? categories)
    {
        SearchText = string.IsNullOrWhiteSpace(searchText) ? null : searchText.Trim();
        StartTime = startTime;
        EndTime = endTime;
        _levels = levels is null ? new HashSet<int>() : new HashSet<int>(levels);
        _components = components is null
            ? new HashSet<string>(StringComparer.Ordinal)
            : new HashSet<string>(components, StringComparer.Ordinal);
        _categories = categories is null
            ? new HashSet<string>(StringComparer.Ordinal)
            : new HashSet<string>(categories, StringComparer.Ordinal);
    }

    public string? SearchText
    {
        get;
    }

    public DateTimeOffset? StartTime
    {
        get;
    }

    public DateTimeOffset? EndTime
    {
        get;
    }

    public bool Matches(LogRow row)
    {
        if (row is null)
        {
            return false;
        }

        // 分隔符始终显示，不受过滤条件影响。
        if (row.Id < 0 && string.Equals(row.Category, "Separator", StringComparison.Ordinal))
        {
            return true;
        }

        if (StartTime is { } start && row.Time < start)
        {
            return false;
        }

        if (EndTime is { } end && row.Time > end)
        {
            return false;
        }

        if (!_levels.Contains(row.Level))
        {
            return false;
        }

        if (_components.Count > 0 && !_components.Contains(row.Component))
        {
            return false;
        }

        if (_categories.Count > 0 && !_categories.Contains(row.Category))
        {
            return false;
        }

        if (SearchText is { } term)
        {
            return Contains(row.DisplayMessage, term)
                || Contains(row.Category, term)
                || Contains(row.Component, term)
                || Contains(row.Exception, term)
                || Contains(row.LevelName, term);
        }

        return true;
    }

    private static bool Contains(string? value, string term)
        => !string.IsNullOrEmpty(value)
           && value.IndexOf(term, StringComparison.OrdinalIgnoreCase) >= 0;
}

/// <summary>一次状态变更的结果。游标推进使用 <see cref="MaxDatabaseId"/>，即使该批次全部是重复行。</summary>
internal readonly struct LogStateChange
{
    public LogStateChange(int addedCount, long maxDatabaseId, long minDatabaseId)
    {
        AddedCount = addedCount;
        MaxDatabaseId = maxDatabaseId;
        MinDatabaseId = minDatabaseId;
    }

    public int AddedCount
    {
        get;
    }

    public long MaxDatabaseId
    {
        get;
    }

    public long MinDatabaseId
    {
        get;
    }
}

/// <summary>
/// 无 UI 依赖的已加载日志窗口：
/// <list type="bullet">
/// <item>按 (时间升序, ID 升序) 维护；</item>
/// <item>数据库 ID 与“时间戳+组件+分类+消息”内容身份双去重；</item>
/// <item>暂存日志分配负数临时 ID（绝不与数据库 ID 冲突，也绝不推进数据库游标）；</item>
/// <item>最多 <see cref="Capacity"/> 行，超出时按加载方向丢弃另一端数据库 ID。</item>
/// </list>
/// 所有方法都不是线程安全的；调用方（LogsViewModel）在串行更新路径/UI 线程上使用。
/// </summary>
internal enum LogRetentionDirection
{
    /// <summary>跟随最新：窗口超限时按 ID 丢弃最旧（最小 ID）的数据库行。</summary>
    KeepNewestIds,

    /// <summary>加载更早历史：窗口超限时按 ID 丢弃最新（最大 ID）的数据库行。</summary>
    KeepOldestIds
}

internal sealed class LogViewState
{
    public const int DefaultCapacity = 5000;

    private readonly List<LogRow> _items = new();
    private readonly HashSet<long> _databaseIds = new();
    private readonly Dictionary<long, LogRow> _temporaryRows = new();
    private readonly Dictionary<string, LogRow> _temporaryByContent = new(StringComparer.Ordinal);
    private readonly Dictionary<string, int> _contentCounts = new(StringComparer.Ordinal);
    private long _nextTemporaryId = -1;

    // DB-only follow hot path: content keys are only required for stash/temp content dedupe.
    // While disabled no ContentKey is built and _contentCounts is stale/empty.
    private bool _contentIdentityEnabled;
    private bool _contentCountsCurrent;

    public LogViewState(int capacity = DefaultCapacity)
    {
        if (capacity <= 0)
        {
            throw new ArgumentOutOfRangeException(nameof(capacity));
        }

        Capacity = capacity;
    }

    public int Capacity
    {
        get;
    }

    /// <summary>
    /// 后台 live 合并用的隔离副本：先在副本上合并整段页，成功发表后再一次性替换拥有者状态。
    /// </summary>
    public LogViewState Clone()
    {
        var copy = new LogViewState(Capacity);
        copy.FirstDatabaseId = FirstDatabaseId;
        copy.LastDatabaseId = LastDatabaseId;
        copy._nextTemporaryId = _nextTemporaryId;
        copy._contentIdentityEnabled = _contentIdentityEnabled;
        copy._contentCountsCurrent = _contentCountsCurrent;
        copy._items.AddRange(_items);
        copy._databaseIds.UnionWith(_databaseIds);
        foreach (var pair in _temporaryRows)
        {
            copy._temporaryRows[pair.Key] = pair.Value;
        }

        foreach (var pair in _temporaryByContent)
        {
            copy._temporaryByContent[pair.Key] = pair.Value;
        }

        foreach (var pair in _contentCounts)
        {
            copy._contentCounts[pair.Key] = pair.Value;
        }

        return copy;
    }

    public IReadOnlyList<LogRow> Items => _items;

    public int Count => _items.Count;

    public int DatabaseRowCount => _databaseIds.Count;

    public int TemporaryRowCount => _temporaryRows.Count;

    /// <summary>该内容身份是否已经在窗口中（无论数据库行还是暂存行）。</summary>
    public bool ContainsContent(LogRow row)
    {
        ArgumentNullException.ThrowIfNull(row);
        EnsureContentIdentity();
        return _contentCounts.ContainsKey(LogRowIdentity.ContentKey(row));
    }

    /// <summary>当前窗口内最小的真实数据库 ID；没有时为 0（用于向上加载更早日志）。</summary>
    public long FirstDatabaseId
    {
        get; private set;
    }

    /// <summary>当前窗口内最大的真实数据库 ID；没有时为 0。暂存日志不会影响该值。</summary>
    public long LastDatabaseId
    {
        get; private set;
    }

    /// <summary>
    /// 合并一批数据库行（latest / after / before 都适用）。内部统一按时间升序排序，
    /// 因此不会出现“更早批次插到顶部却反序”的问题。
    /// </summary>
    /// <param name="retentionDirection">
    /// 超限时按数据库 ID 丢弃另一端：跟随最新保留最大 ID，加载历史保留最小 ID。
    /// </param>
    public LogStateChange AddDatabaseRows(
        IEnumerable<LogRow>? rows,
        LogRetentionDirection retentionDirection = LogRetentionDirection.KeepNewestIds)
    {
        if (rows is null)
        {
            return default;
        }

        var incoming = new List<LogRow>();
        long maxDatabaseId = 0;
        long minDatabaseId = 0;

        foreach (var row in rows)
        {
            if (row is null || row.Id <= 0)
            {
                continue;
            }

            if (maxDatabaseId == 0 || row.Id > maxDatabaseId)
            {
                maxDatabaseId = row.Id;
            }

            if (minDatabaseId == 0 || row.Id < minDatabaseId)
            {
                minDatabaseId = row.Id;
            }

            if (_databaseIds.Contains(row.Id))
            {
                continue;
            }

            incoming.Add(row);
        }

        if (incoming.Count == 0)
        {
            return new LogStateChange(0, maxDatabaseId, minDatabaseId);
        }

        incoming.Sort(LogRowIdentity.Compare);
        if (_temporaryByContent.Count > 0)
        {
            // 只有存在暂存外观时才需要内容身份；一次性补齐后由后续增删维护。
            EnsureContentIdentity();
        }

        var added = 0;
        foreach (var row in incoming)
        {
            if (!_databaseIds.Add(row.Id))
            {
                continue;
            }

            string? contentKey = null;
            if (_temporaryByContent.Count > 0)
            {
                // 如果同一内容已经以暂存日志显示过，用真实数据库行替换它（意味着已被回写）。
                contentKey = LogRowIdentity.ContentKey(row);
                if (_temporaryByContent.TryGetValue(contentKey, out var temporary))
                {
                    RemoveRowInternal(temporary);
                }
            }

            InsertSorted(row);
            if (_contentIdentityEnabled)
            {
                IncrementContent(contentKey ?? LogRowIdentity.ContentKey(row));
            }
            else
            {
                _contentCountsCurrent = false;
            }

            added++;
        }

        TrimToCapacity(retentionDirection);
        RecalculateDatabaseBounds();
        return new LogStateChange(added, maxDatabaseId, minDatabaseId);
    }

    /// <summary>
    /// 合并暂存日志：只添加尚未以相同内容出现过的行，并分配负数临时 ID。
    /// 不修改 <see cref="FirstDatabaseId"/> / <see cref="LastDatabaseId"/>。
    /// </summary>
    public int MergeStashRows(IEnumerable<LogRow>? rows)
    {
        if (rows is null)
        {
            return 0;
        }

        var incoming = new List<LogRow>();
        foreach (var row in rows)
        {
            if (row is not null)
            {
                incoming.Add(row);
            }
        }

        if (incoming.Count == 0)
        {
            return 0;
        }

        incoming.Sort(LogRowIdentity.Compare);
        EnsureContentIdentity();

        var added = 0;
        foreach (var row in incoming)
        {
            var key = LogRowIdentity.ContentKey(row);
            if (_contentCounts.ContainsKey(key))
            {
                continue;
            }

            var temporary = CopyWithTemporaryId(row, _nextTemporaryId--);
            InsertSorted(temporary);
            _temporaryRows[temporary.Id] = temporary;
            _temporaryByContent[key] = temporary;
            _contentCounts[key] = 1;
            added++;
        }

        TrimToCapacity(LogRetentionDirection.KeepNewestIds);
        return added;
    }

    /// <summary>
    /// 重新本地化一个已覆盖的数据库 ID 区间：移除区间内旧行，加入新查询结果。
    /// 不跳到最新页；区间外行与暂存行保持不变。返回实际加入的数据库行数。
    /// </summary>
    public int ReplaceDatabaseRowsInRange(long minDatabaseId, long maxDatabaseId, IEnumerable<LogRow>? rows)
    {
        if (minDatabaseId <= 0 || maxDatabaseId < minDatabaseId)
        {
            return 0;
        }

        for (var i = _items.Count - 1; i >= 0; i--)
        {
            var row = _items[i];
            if (row.Id >= minDatabaseId && row.Id <= maxDatabaseId)
            {
                _items.RemoveAt(i);
                RemoveFromIndexes(row);
            }
        }

        var added = AddDatabaseRows(rows, LogRetentionDirection.KeepNewestIds);
        return added.AddedCount;
    }

    /// <summary>移除全部负数暂存行（用于切换语言后按新语言重建暂存投影）。</summary>
    public int ClearTemporaryRows()
    {
        var removed = 0;
        for (var i = _items.Count - 1; i >= 0; i--)
        {
            var row = _items[i];
            if (row.Id < 0)
            {
                _items.RemoveAt(i);
                RemoveFromIndexes(row);
                removed++;
            }
        }

        return removed;
    }

    /// <summary>移除真实数据库行（用于删除选中日志后同步内存窗口）。</summary>
    public int RemoveDatabaseIds(IEnumerable<long>? ids)
    {
        if (ids is null)
        {
            return 0;
        }

        var set = new HashSet<long>();
        foreach (var id in ids)
        {
            if (id > 0)
            {
                set.Add(id);
            }
        }

        if (set.Count == 0)
        {
            return 0;
        }

        var removed = 0;
        for (var i = _items.Count - 1; i >= 0; i--)
        {
            var row = _items[i];
            if (row.Id > 0 && set.Contains(row.Id))
            {
                _items.RemoveAt(i);
                RemoveFromIndexes(row);
                removed++;
            }
        }

        if (removed > 0)
        {
            RecalculateDatabaseBounds();
        }

        return removed;
    }

    /// <summary>移除负数临时行（暂存日志只从视图移除，不触碰暂存文件）。</summary>
    public int RemoveTemporaryIds(IEnumerable<long>? ids)
    {
        if (ids is null)
        {
            return 0;
        }

        var set = new HashSet<long>();
        foreach (var id in ids)
        {
            if (id < 0)
            {
                set.Add(id);
            }
        }

        if (set.Count == 0)
        {
            return 0;
        }

        var removed = 0;
        for (var i = _items.Count - 1; i >= 0; i--)
        {
            var row = _items[i];
            if (row.Id < 0 && set.Contains(row.Id))
            {
                _items.RemoveAt(i);
                RemoveFromIndexes(row);
                removed++;
            }
        }

        return removed;
    }

    public void Clear()
    {
        _items.Clear();
        _databaseIds.Clear();
        _temporaryRows.Clear();
        _temporaryByContent.Clear();
        _contentCounts.Clear();
        _contentCountsCurrent = true;
        _nextTemporaryId = -1;
        FirstDatabaseId = 0;
        LastDatabaseId = 0;
    }

    /// <summary>返回按显示顺序排列的可见行（新列表，调用方可以安全遍历/替换）。</summary>
    public List<LogRow> BuildVisible(LogFilterCriteria? filter)
    {
        filter ??= LogFilterCriteria.Empty;
        var visible = new List<LogRow>(Math.Min(_items.Count, Capacity));
        foreach (var row in _items)
        {
            if (filter.Matches(row))
            {
                visible.Add(row);
            }
        }

        return visible;
    }

    public SourceStats GetSourceStats()
    {
        var stats = new SourceStats();
        foreach (var item in _items)
        {
            if (!string.IsNullOrEmpty(item.Component))
            {
                stats.Components[item.Component] = stats.Components.TryGetValue(item.Component, out var componentCount)
                    ? componentCount + 1
                    : 1;
            }

            if (!string.IsNullOrEmpty(item.Category))
            {
                stats.Categories[item.Category] = stats.Categories.TryGetValue(item.Category, out var categoryCount)
                    ? categoryCount + 1
                    : 1;
            }
        }

        return stats;
    }

    private static LogRow CopyWithTemporaryId(LogRow source, long temporaryId)
    {
        return new LogRow
        {
            Id = temporaryId,
            Time_Unix = source.Time_Unix,
            Level = source.Level,
            Component = source.Component,
            Category = source.Category,
            Message = source.Message,
            Exception = source.Exception,
            Props_Json = source.Props_Json
        };
    }

    private void InsertSorted(LogRow row)
    {
        var low = 0;
        var high = _items.Count;
        while (low < high)
        {
            var mid = low + ((high - low) / 2);
            if (LogRowIdentity.Compare(_items[mid], row) <= 0)
            {
                low = mid + 1;
            }
            else
            {
                high = mid;
            }
        }

        _items.Insert(low, row);
    }

    /// <summary>
    /// 按数据库 ID 方向淘汰：跟随最新丢最小 ID，加载历史丢最大 ID。
    /// 不按时间戳显示位置裁剪，避免时钟回拨时错误移出窗口；暂存行只在没有数据库行可淘汰时按显示端淘汰。
    /// </summary>
    private void TrimToCapacity(LogRetentionDirection direction)
    {
        var excess = _items.Count - Capacity;
        if (excess <= 0)
        {
            return;
        }

        var databaseRows = new List<LogRow>(_items.Count);
        foreach (var row in _items)
        {
            if (row.Id > 0)
            {
                databaseRows.Add(row);
            }
        }

        if (databaseRows.Count >= excess)
        {
            databaseRows.Sort((left, right) => direction == LogRetentionDirection.KeepNewestIds
                ? left.Id.CompareTo(right.Id)
                : right.Id.CompareTo(left.Id));
            var victims = new HashSet<LogRow>(databaseRows.GetRange(0, excess));
            for (var i = _items.Count - 1; i >= 0; i--)
            {
                var row = _items[i];
                if (victims.Contains(row))
                {
                    _items.RemoveAt(i);
                    RemoveFromIndexes(row);
                }
            }

            return;
        }

        // 数据库行不足以填满淘汰量（例如只剩暂存行）：先淘汰数据库行，再按显示端淘汰暂存行。
        foreach (var row in databaseRows)
        {
            _items.Remove(row);
            RemoveFromIndexes(row);
        }

        while (_items.Count > Capacity)
        {
            var index = direction == LogRetentionDirection.KeepNewestIds ? 0 : _items.Count - 1;
            var row = _items[index];
            _items.RemoveAt(index);
            RemoveFromIndexes(row);
        }
    }

    private void RemoveRowInternal(LogRow row)
    {
        _items.Remove(row);
        RemoveFromIndexes(row);
    }

    private void RemoveFromIndexes(LogRow row)
    {
        if (row.Id < 0)
        {
            // 临时行必须维护内容映射；计数只在内容身份启用时维护。
            var key = LogRowIdentity.ContentKey(row);
            if (_contentIdentityEnabled)
            {
                DecrementContent(key);
            }
            else
            {
                _contentCountsCurrent = false;
            }

            _temporaryRows.Remove(row.Id);
            if (_temporaryByContent.TryGetValue(key, out var mapped) && ReferenceEquals(mapped, row))
            {
                _temporaryByContent.Remove(key);
            }

            return;
        }

        if (_contentIdentityEnabled)
        {
            DecrementContent(LogRowIdentity.ContentKey(row));
        }
        else
        {
            _contentCountsCurrent = false;
        }

        _databaseIds.Remove(row.Id);
    }

    private void IncrementContent(string key)
    {
        _contentCounts[key] = _contentCounts.TryGetValue(key, out var count) ? count + 1 : 1;
    }

    private void DecrementContent(string key)
    {
        if (_contentCounts.TryGetValue(key, out var count))
        {
            if (count <= 1)
            {
                _contentCounts.Remove(key);
            }
            else
            {
                _contentCounts[key] = count - 1;
            }
        }
    }

    /// <summary>
    /// 内容身份仅用于暂存/已回写内容的去重。DB-only 跟随路径不构建 key；
    /// 首次需要时一次性重建，之后随增删维护。
    /// </summary>
    private void EnsureContentIdentity()
    {
        if (_contentIdentityEnabled && _contentCountsCurrent)
        {
            return;
        }

        _contentCounts.Clear();
        foreach (var row in _items)
        {
            var key = LogRowIdentity.ContentKey(row);
            _contentCounts[key] = _contentCounts.TryGetValue(key, out var count) ? count + 1 : 1;
        }

        _contentIdentityEnabled = true;
        _contentCountsCurrent = true;
    }

    private void RecalculateDatabaseBounds()
    {
        long first = 0;
        long last = 0;
        foreach (var row in _items)
        {
            if (row.Id <= 0)
            {
                continue;
            }

            if (first == 0 || row.Id < first)
            {
                first = row.Id;
            }

            if (last == 0 || row.Id > last)
            {
                last = row.Id;
            }
        }

        FirstDatabaseId = first;
        LastDatabaseId = last;
    }
}
