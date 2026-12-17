using System.Collections.ObjectModel;

using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;

using CommunityToolkit.Mvvm.ComponentModel;

using Microsoft.UI.Dispatching;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// QuickPaste projection: recent HistoryStore items by default, Core
/// <c>search_history</c> results with a 200 ms debounce and request-generation
/// guard while searching. Owns no content cache and never writes the clipboard.
/// </summary>
public sealed class QuickPasteViewModel : ObservableObject, IDisposable
{
    private const int RecentLimit = 50;
    private const uint SearchLimit = 50;
    private const int SearchDebounceMs = 200;
    private const int NoticeDurationMs = 6000;

    private readonly CoreLifecycleHost _core;
    private readonly HistoryStore _history;
    private readonly ContentStore _content;
    private readonly DispatcherQueue? _dispatcher;

    private CancellationTokenSource? _searchCancellation;
    private int _searchGeneration;
    private int _noticeGeneration;
    private int _disposed;
    private string _query = string.Empty;
    private string _statusText = string.Empty;
    private string _noticeText = string.Empty;
    private ClipboardItemView? _selectedItem;
    private NativeCore.HistoryItem[] _current = [];

    public QuickPasteViewModel(CoreLifecycleHost core, HistoryStore history, ContentStore content)
    {
        _core = core ?? throw new ArgumentNullException(nameof(core));
        _history = history ?? throw new ArgumentNullException(nameof(history));
        _content = content ?? throw new ArgumentNullException(nameof(content));
        _dispatcher = DispatcherQueue.GetForCurrentThread();
        _history.Changed += OnStoreChanged;
        _content.Changed += OnStoreChanged;
        RefreshRecent();
    }

    public ObservableCollection<ClipboardItemView> Items { get; } = new();

    public string ShortcutHint => "↑/↓ Select · Enter Paste · Shift+Enter Copy only · Esc Close · Ctrl+F Search";

    public string StatusText
    {
        get => _statusText;
        private set => SetProperty(ref _statusText, value);
    }

    public string NoticeText
    {
        get => _noticeText;
        private set => SetProperty(ref _noticeText, value);
    }

    public ClipboardItemView? SelectedItem
    {
        get => _selectedItem;
        set => SetProperty(ref _selectedItem, value);
    }

    public void RefreshRecent()
    {
        _query = string.Empty;
        var snapshot = _history.GetSnapshot();
        var items = new List<NativeCore.HistoryItem>(Math.Min(RecentLimit, snapshot.Count));
        for (var index = 0; index < snapshot.Count && index < RecentLimit; index++)
        {
            items.Add(snapshot[index]);
        }

        ReplaceItems(items);
        StatusText = items.Count == 0 ? "Clipboard history is empty." : string.Empty;
    }

    public void MoveSelection(int delta)
    {
        if (Items.Count == 0) return;
        var index = SelectedItem is null ? -1 : Items.IndexOf(SelectedItem);
        if (index < 0) index = delta < 0 ? Items.Count : -1;
        SelectedItem = Items[Math.Clamp(index + delta, 0, Items.Count - 1)];
    }

    public async Task SetQueryAsync(string text)
    {
        var query = text ?? string.Empty;
        var generation = Interlocked.Increment(ref _searchGeneration);
        var previous = Interlocked.Exchange(ref _searchCancellation, null);
        if (previous is not null)
        {
            try { previous.Cancel(); } catch (ObjectDisposedException) { }
            previous.Dispose();
        }

        if (string.IsNullOrWhiteSpace(query))
        {
            RefreshRecent();
            return;
        }

        _query = query;
        var cancellation = new CancellationTokenSource();
        Interlocked.Exchange(ref _searchCancellation, cancellation);
        StatusText = "Searching…";
        try
        {
            await Task.Delay(SearchDebounceMs, cancellation.Token).ConfigureAwait(false);
            if (generation != Volatile.Read(ref _searchGeneration)) return;
            var page = await _core.SearchHistoryAsync(new NativeCore.SearchQuery(
                Query: query, SpaceId: null, Kind: null, OriginDeviceId: null, PinnedOnly: false,
                FromMs: null, ToMs: null, CandidateWindow: null, Limit: SearchLimit, Cursor: null))
                .ConfigureAwait(false);
            if (generation != Volatile.Read(ref _searchGeneration)) return;
            RunOnUi(() =>
            {
                ReplaceItems(page.Items);
                StatusText = page.Items.Length == 0 ? "No matches." : $"{page.Items.Length} match(es).";
            });
        }
        catch (OperationCanceledException)
        {
            // A newer keystroke superseded this search.
        }
        catch (Exception error)
        {
            if (generation != Volatile.Read(ref _searchGeneration)) return;
            RunOnUi(() => StatusText = $"Search failed: {error.Message}");
        }
    }

    public void ShowNotice(string notice)
    {
        ArgumentNullException.ThrowIfNull(notice);
        var generation = Interlocked.Increment(ref _noticeGeneration);
        RunOnUi(() => NoticeText = notice);
        _ = ClearNoticeLaterAsync(generation);
    }

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0) return;
        _history.Changed -= OnStoreChanged;
        _content.Changed -= OnStoreChanged;
        var cancellation = Interlocked.Exchange(ref _searchCancellation, null);
        if (cancellation is not null)
        {
            try { cancellation.Cancel(); } catch (ObjectDisposedException) { }
            cancellation.Dispose();
        }

        GC.SuppressFinalize(this);
    }

    private async Task ClearNoticeLaterAsync(int generation)
    {
        await Task.Delay(NoticeDurationMs).ConfigureAwait(false);
        if (generation != Volatile.Read(ref _noticeGeneration)) return;
        RunOnUi(() => NoticeText = string.Empty);
    }

    private void OnStoreChanged(object? sender, EventArgs e)
    {
        if (Volatile.Read(ref _disposed) != 0) return;
        RunOnUi(() =>
        {
            if (Volatile.Read(ref _disposed) != 0) return;
            if (_query.Length == 0) RefreshRecent();
            else ReplaceItems(_current);
        });
    }

    private void ReplaceItems(IEnumerable<NativeCore.HistoryItem> items)
    {
        var previousId = SelectedItem?.ItemId;
        var views = new List<ClipboardItemView>();
        foreach (var item in items) views.Add(ClipboardItemView.Create(item, _content));
        _current = views.ConvertAll(view => view.Item).ToArray();
        Items.Clear();
        foreach (var view in views) Items.Add(view);
        SelectedItem = Items.FirstOrDefault(view => view.ItemId == previousId) ?? Items.FirstOrDefault();
    }

    private void RunOnUi(Action action)
    {
        if (_dispatcher is null || _dispatcher.HasThreadAccess) action();
        else _ = _dispatcher.TryEnqueue(() => action());
    }
}
