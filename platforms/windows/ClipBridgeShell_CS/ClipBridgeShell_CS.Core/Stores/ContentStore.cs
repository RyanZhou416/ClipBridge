using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Stores;

public enum ContentTransferState
{
    Ready,
    NeedsDownload,
    Fetching,
    Failed,
}

public sealed record ContentStateEntry(
    string ItemId,
    uint RepIndex,
    ContentTransferState State,
    string? FetchId = null,
    ulong BytesDone = 0,
    ulong TotalBytes = 0,
    string? ErrorMessage = null);

/// <summary>
/// Shell-session content state per <c>(item_id, rep_index)</c>. It is never
/// written back to Core; when no session entry exists the state is derived from
/// the supplied <c>HistoryItem</c> representation list.
/// Results carrying a fetch id that no longer matches the tracked fetch are
/// ignored so a stale terminal event cannot resurrect a canceled fetch.
/// </summary>
public sealed class ContentStore
{
    private readonly object _gate = new();
    private readonly Dictionary<ContentKey, ContentStateEntry> _entries = new();

    public event EventHandler? Changed;

    public ContentStateEntry GetState(NativeCore.HistoryItem item, uint repIndex = 0)
    {
        ArgumentNullException.ThrowIfNull(item);
        ContentStateEntry? stored;
        lock (_gate)
        {
            _entries.TryGetValue(new ContentKey(item.ItemId, repIndex), out stored);
        }

        if (stored is not null)
        {
            return stored;
        }

        var representation = FindRepresentation(item, repIndex);
        if (representation is null)
        {
            return new ContentStateEntry(item.ItemId, repIndex, ContentTransferState.NeedsDownload);
        }

        var ready = representation.State == NativeCore.RepresentationState.Ready;
        return new ContentStateEntry(
            item.ItemId,
            repIndex,
            ready ? ContentTransferState.Ready : ContentTransferState.NeedsDownload,
            null,
            ready ? representation.SizeBytes : 0,
            representation.SizeBytes,
            null);
    }

    public void MarkFetching(string itemId, uint repIndex, string fetchId, ulong totalBytes)
    {
        ArgumentException.ThrowIfNullOrEmpty(itemId);
        ArgumentException.ThrowIfNullOrEmpty(fetchId);
        lock (_gate)
        {
            _entries[new ContentKey(itemId, repIndex)] = new ContentStateEntry(
                itemId,
                repIndex,
                ContentTransferState.Fetching,
                fetchId,
                0,
                totalBytes,
                null);
        }

        RaiseChanged();
    }

    public void MarkReady(string itemId, uint repIndex, string? fetchId = null)
    {
        ArgumentException.ThrowIfNullOrEmpty(itemId);
        lock (_gate)
        {
            var key = new ContentKey(itemId, repIndex);
            if (_entries.TryGetValue(key, out var existing))
            {
                if (existing.State == ContentTransferState.Ready)
                {
                    return;
                }

                if (existing.State == ContentTransferState.Fetching
                    && fetchId is not null
                    && existing.FetchId is not null
                    && !string.Equals(existing.FetchId, fetchId, StringComparison.Ordinal))
                {
                    return;
                }

                var totalBytes = existing.TotalBytes;
                _entries[key] = new ContentStateEntry(
                    itemId,
                    repIndex,
                    ContentTransferState.Ready,
                    fetchId ?? existing.FetchId,
                    totalBytes,
                    totalBytes,
                    null);
            }
            else
            {
                _entries[key] = new ContentStateEntry(
                    itemId,
                    repIndex,
                    ContentTransferState.Ready,
                    fetchId,
                    0,
                    0,
                    null);
            }
        }

        RaiseChanged();
    }

    public void MarkFailed(string itemId, uint repIndex, string? fetchId, string? errorMessage)
    {
        ArgumentException.ThrowIfNullOrEmpty(itemId);
        lock (_gate)
        {
            var key = new ContentKey(itemId, repIndex);
            if (_entries.TryGetValue(key, out var existing))
            {
                if (existing.State == ContentTransferState.Ready)
                {
                    return;
                }

                if (existing.State == ContentTransferState.Fetching
                    && fetchId is not null
                    && existing.FetchId is not null
                    && !string.Equals(existing.FetchId, fetchId, StringComparison.Ordinal))
                {
                    return;
                }

                _entries[key] = new ContentStateEntry(
                    itemId,
                    repIndex,
                    ContentTransferState.Failed,
                    fetchId ?? existing.FetchId,
                    existing.BytesDone,
                    existing.TotalBytes,
                    errorMessage);
            }
            else
            {
                _entries[key] = new ContentStateEntry(
                    itemId,
                    repIndex,
                    ContentTransferState.Failed,
                    fetchId,
                    0,
                    0,
                    errorMessage);
            }
        }

        RaiseChanged();
    }

    public void MarkCanceled(string itemId, uint repIndex, string fetchId)
    {
        ArgumentException.ThrowIfNullOrEmpty(itemId);
        ArgumentException.ThrowIfNullOrEmpty(fetchId);
        var removed = false;
        lock (_gate)
        {
            var key = new ContentKey(itemId, repIndex);
            if (_entries.TryGetValue(key, out var existing)
                && string.Equals(existing.FetchId, fetchId, StringComparison.Ordinal))
            {
                removed = _entries.Remove(key);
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
            changed = _entries.Count > 0;
            if (changed)
            {
                _entries.Clear();
            }
        }

        if (changed)
        {
            RaiseChanged();
        }
    }

    private static NativeCore.RepresentationInfo? FindRepresentation(
        NativeCore.HistoryItem item,
        uint repIndex)
    {
        foreach (var representation in item.Representations)
        {
            if (representation.RepIndex == repIndex)
            {
                return representation;
            }
        }

        return null;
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

    private readonly record struct ContentKey(string ItemId, uint RepIndex);
}
