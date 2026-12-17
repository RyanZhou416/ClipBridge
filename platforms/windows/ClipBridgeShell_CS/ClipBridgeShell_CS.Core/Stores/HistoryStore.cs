using ClipBridgeShell_CS.Core.Services;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Stores;

/// <summary>
/// Thread-safe ordered projection of Core history. The order is
/// <c>(SortTsMs DESC, ItemId DESC)</c>; entries are deduplicated by item id.
/// Only lightweight metadata is stored, never content bytes. Subscribers must
/// marshal <see cref="Changed"/> to their own UI dispatcher.
/// </summary>
public sealed class HistoryStore
{
    private readonly object _gate = new();
    private readonly Dictionary<string, NativeCore.HistoryItem> _items =
        new(StringComparer.Ordinal);
    private NativeCore.HistoryItem[] _ordered = [];

    public event EventHandler? Changed;

    public IReadOnlyList<NativeCore.HistoryItem> GetSnapshot()
    {
        lock (_gate)
        {
            return _ordered;
        }
    }

    public NativeCore.HistoryItem? FindById(string itemId)
    {
        ArgumentException.ThrowIfNullOrEmpty(itemId);
        lock (_gate)
        {
            return _items.TryGetValue(itemId, out var item) ? item : null;
        }
    }

    public void ReplaceAll(IEnumerable<NativeCore.HistoryItem> items)
    {
        ArgumentNullException.ThrowIfNull(items);
        lock (_gate)
        {
            _items.Clear();
            foreach (var item in items)
            {
                _items[item.ItemId] = item;
            }

            RebuildLocked();
        }

        RaiseChanged();
    }

    public void ApplyAdded(NativeCore.HistoryItem item) => Upsert(item);

    public void ApplyUpdated(NativeCore.HistoryItem item) => Upsert(item);

    public void ApplyDeleted(string itemId)
    {
        ArgumentException.ThrowIfNullOrEmpty(itemId);
        var removed = false;
        lock (_gate)
        {
            removed = _items.Remove(itemId);
            if (removed)
            {
                RebuildLocked();
            }
        }

        if (removed)
        {
            RaiseChanged();
        }
    }

    public void Clear()
    {
        var changed = false;
        lock (_gate)
        {
            changed = _items.Count > 0;
            if (changed)
            {
                _items.Clear();
                _ordered = [];
            }
        }

        if (changed)
        {
            RaiseChanged();
        }
    }

    /// <summary>
    /// Re-pulls the first history page from Core and replaces the projection.
    /// Used after a stream gap or an event-channel overflow.
    /// </summary>
    public async Task ReconcileAsync(CoreLifecycleHost host, uint limit = 50)
    {
        ArgumentNullException.ThrowIfNull(host);
        var page = await host.ListHistoryAsync(new NativeCore.HistoryQuery(
            null,
            limit,
            null,
            null,
            null,
            false,
            null,
            null)).ConfigureAwait(false);
        ReplaceAll(page.Items);
    }

    private void Upsert(NativeCore.HistoryItem item)
    {
        ArgumentNullException.ThrowIfNull(item);
        lock (_gate)
        {
            _items[item.ItemId] = item;
            RebuildLocked();
        }

        RaiseChanged();
    }

    private void RebuildLocked()
    {
        var ordered = _items.Values.ToArray();
        Array.Sort(ordered, static (left, right) =>
        {
            var byTime = right.SortTsMs.CompareTo(left.SortTsMs);
            return byTime != 0
                ? byTime
                : string.CompareOrdinal(right.ItemId, left.ItemId);
        });
        _ordered = ordered;
    }

    private void RaiseChanged()
    {
        var handlers = Changed;
        if (handlers is null)
        {
            return;
        }

        foreach (var handler in handlers.GetInvocationList())
        {
            try
            {
                ((EventHandler)handler)(this, EventArgs.Empty);
            }
            catch (Exception)
            {
                // A subscriber failure must not corrupt the projection.
            }
        }
    }
}
