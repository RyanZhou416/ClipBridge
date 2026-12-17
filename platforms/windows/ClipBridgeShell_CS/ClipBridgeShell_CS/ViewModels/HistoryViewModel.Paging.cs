using ClipBridgeShell_CS.Core.Models;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.ViewModels;

// Cursor paging and Core query loading for HistoryViewModel.
public sealed partial class HistoryViewModel
{
    public async Task InitializeAsync()
    {
        var generation = Interlocked.Increment(ref _generation);
        await LoadFirstPageAsync(generation);
    }

    public async Task LoadMoreAsync()
    {
        if (_nextCursor is not { } cursor) return;
        var generation = Volatile.Read(ref _generation);
        try
        {
            NativeCore.HistoryItem[] items;
            if (_query.Length == 0)
            {
                var page = await Core.ListHistoryAsync(new NativeCore.HistoryQuery(
                    SpaceId: null, Limit: PageSize, Cursor: cursor, Kind: _kind,
                    OriginDeviceId: null, PinnedOnly: _pinnedOnly, FromMs: null, ToMs: null));
                if (generation != Volatile.Read(ref _generation)) return;
                _nextCursor = page.NextCursor;
                items = page.Items;
            }
            else
            {
                var page = await Core.SearchHistoryAsync(new NativeCore.SearchQuery(
                    Query: _query, SpaceId: null, Kind: _kind, OriginDeviceId: null,
                    PinnedOnly: _pinnedOnly, FromMs: null, ToMs: null, CandidateWindow: null,
                    Limit: PageSize, Cursor: cursor));
                if (generation != Volatile.Read(ref _generation)) return;
                _nextCursor = page.NextCursor;
                items = page.Items;
            }

            foreach (var item in items)
            {
                Items.Add(ClipboardItemView.Create(item, _content));
            }

            OnPropertyChanged(nameof(CanLoadMore));
        }
        catch (Exception error)
        {
            StatusText = $"Load failed: {error.Message}";
        }
    }

    private Task ReloadAsync()
    {
        var generation = Interlocked.Increment(ref _generation);
        CancelPendingQuery();
        return LoadFirstPageAsync(generation);
    }

    private async Task LoadFirstPageAsync(int generation)
    {
        if (Core.State != CoreState.Ready)
        {
            StatusText = "Core is not ready.";
            return;
        }

        StatusText = "Loading…";
        try
        {
            NativeCore.HistoryItem[] items;
            NativeCore.HistoryCursor? next;
            if (_query.Length == 0)
            {
                var page = await Core.ListHistoryAsync(new NativeCore.HistoryQuery(
                    SpaceId: null, Limit: PageSize, Cursor: null, Kind: _kind,
                    OriginDeviceId: null, PinnedOnly: _pinnedOnly, FromMs: null, ToMs: null));
                if (generation != Volatile.Read(ref _generation)) return;
                items = page.Items;
                next = page.NextCursor;
            }
            else
            {
                var page = await Core.SearchHistoryAsync(new NativeCore.SearchQuery(
                    Query: _query, SpaceId: null, Kind: _kind, OriginDeviceId: null,
                    PinnedOnly: _pinnedOnly, FromMs: null, ToMs: null, CandidateWindow: null,
                    Limit: PageSize, Cursor: null));
                if (generation != Volatile.Read(ref _generation)) return;
                items = page.Items;
                next = page.NextCursor;
            }

            _nextCursor = next;
            var previousId = _selectedItem?.ItemId;
            Items.Clear();
            foreach (var item in items)
            {
                Items.Add(ClipboardItemView.Create(item, _content));
            }

            SelectedItem = Items.FirstOrDefault(view => view.ItemId == previousId) ?? Items.FirstOrDefault();
            StatusText = Items.Count == 0 ? "No items." : string.Empty;
            OnPropertyChanged(nameof(CanLoadMore));
        }
        catch (Exception error)
        {
            StatusText = $"Load failed: {error.Message}";
        }
    }

    private void SeedFromStore()
    {
        var snapshot = _history.GetSnapshot();
        for (var index = 0; index < snapshot.Count && index < (int)PageSize; index++)
        {
            Items.Add(ClipboardItemView.Create(snapshot[index], _content));
        }

        SelectedItem = Items.FirstOrDefault();
    }

    private void CancelPendingQuery()
    {
        var cancellation = Interlocked.Exchange(ref _queryCancellation, null);
        if (cancellation is null) return;
        try
        {
            cancellation.Cancel();
        }
        catch (ObjectDisposedException)
        {
            // Already disposed by a newer request.
        }

        cancellation.Dispose();
    }
}
