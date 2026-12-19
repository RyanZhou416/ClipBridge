using System.Collections.ObjectModel;

using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;
using ClipBridgeShell_CS.Services;

using CommunityToolkit.Mvvm.ComponentModel;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Full history browser: Core <c>list_history</c>/<c>search_history</c> cursor
/// paging, kind/pinned filters, and the same explicit copy/pin/delete commands as
/// Home and QuickPaste. Selection itself never writes the clipboard.
/// </summary>
public sealed partial class HistoryViewModel : CoreAwareViewModel
{
    private const uint PageSize = 50;
    private const int SearchDebounceMs = 250;

    private readonly HistoryStore _history;
    private readonly ContentStore _content;
    private readonly ClipboardAdapter _adapter;
    private readonly ClipboardIngestionService _ingestion;

    private ClipboardItemView? _selectedItem;
    private NativeCore.HistoryCursor? _nextCursor;
    private NativeCore.ItemKind? _kind;
    private bool _pinnedOnly;
    private string _query = string.Empty;
    private string _statusText = string.Empty;
    private CancellationTokenSource? _queryCancellation;
    private int _generation;

    public HistoryViewModel(
        CoreLifecycleHost core,
        HistoryStore history,
        ContentStore content,
        ClipboardAdapter adapter,
        ClipboardIngestionService ingestion)
        : base(core)
    {
        _history = history ?? throw new ArgumentNullException(nameof(history));
        _content = content ?? throw new ArgumentNullException(nameof(content));
        _adapter = adapter ?? throw new ArgumentNullException(nameof(adapter));
        _ingestion = ingestion ?? throw new ArgumentNullException(nameof(ingestion));
        SeedFromStore();
    }

    public string Title => "History";

    public ObservableCollection<ClipboardItemView> Items { get; } = new();

    public ClipboardItemView? SelectedItem
    {
        get => _selectedItem;
        set
        {
            if (!SetProperty(ref _selectedItem, value)) return;
            OnPropertyChanged(nameof(HasSelection));
            OnPropertyChanged(nameof(IsSelectedImage));
            OnPropertyChanged(nameof(SelectedPreview));
            OnPropertyChanged(nameof(SelectedMeta));
            OnPropertyChanged(nameof(SelectedState));
        }
    }

    public bool HasSelection => _selectedItem is not null;

    public bool IsSelectedImage => _selectedItem?.Item.Kind == NativeCore.ItemKind.Image;

    public async Task<(byte[] Bytes, string Mime)?> LoadSelectedImageBytesAsync(CancellationToken ct = default)
    {
        var selected = _selectedItem;
        if (selected is null || selected.Item.Kind != NativeCore.ItemKind.Image)
        {
            return null;
        }

        var payload = await _ingestion
            .PrepareClipboardWriteAsync(selected.Item, TimeSpan.FromSeconds(15), ct)
            .ConfigureAwait(false);
        if (payload.ImageBytes is { Length: > 0 } bytes)
        {
            return (bytes, payload.ImageMime ?? "image/png");
        }

        return null;
    }

    public void ReportStatus(string message) => StatusText = message ?? string.Empty;
    public string SelectedPreview => _selectedItem?.Preview ?? "Select an item to preview it.";

    public string SelectedMeta => _selectedItem?.MetaLine ?? string.Empty;

    public string SelectedState => _selectedItem?.StateText ?? string.Empty;

    public string StatusText
    {
        get => _statusText;
        private set => SetProperty(ref _statusText, value);
    }

    public bool CanLoadMore => _nextCursor is not null;

    public async Task SetQueryAsync(string text)
    {
        var query = text ?? string.Empty;
        var generation = Interlocked.Increment(ref _generation);
        CancelPendingQuery();
        if (!string.IsNullOrWhiteSpace(query))
        {
            var cancellation = new CancellationTokenSource();
            Interlocked.Exchange(ref _queryCancellation, cancellation);
            try
            {
                await Task.Delay(SearchDebounceMs, cancellation.Token);
            }
            catch (OperationCanceledException)
            {
                return;
            }
        }

        if (generation != Volatile.Read(ref _generation)) return;
        _query = query;
        await LoadFirstPageAsync(generation);
    }

    public Task SetKindFilterAsync(int selectedIndex)
    {
        var kind = selectedIndex switch
        {
            1 => NativeCore.ItemKind.Text,
            2 => NativeCore.ItemKind.RichText,
            3 => NativeCore.ItemKind.Image,
            4 => NativeCore.ItemKind.FileList,
            _ => (NativeCore.ItemKind?)null,
        };
        if (kind == _kind) return Task.CompletedTask;
        _kind = kind;
        return ReloadAsync();
    }

    public Task SetPinnedOnlyAsync(bool pinnedOnly)
    {
        if (_pinnedOnly == pinnedOnly) return Task.CompletedTask;
        _pinnedOnly = pinnedOnly;
        return ReloadAsync();
    }

    public async Task CopySelectedAsync()
    {
        if (_selectedItem is not { } selected) return;
        try
        {
            var result = await _adapter.ApplyItemToClipboardAsync(selected.Item);
            StatusText = result.Succeeded ? "Copied to clipboard." : result.ErrorMessage ?? "Copy failed.";
        }
        catch (Exception error)
        {
            StatusText = $"Copy failed: {error.Message}";
        }
    }

    public async Task TogglePinSelectedAsync()
    {
        if (_selectedItem is not { } selected) return;
        try
        {
            var outcome = await Core.SetItemPinnedAsync(selected.ItemId, !selected.Item.Pinned);
            StatusText = outcome.Pinned ? "Pinned." : "Unpinned.";
            await ReloadAsync();
        }
        catch (Exception error)
        {
            StatusText = $"Pin failed: {error.Message}";
        }
    }

    public async Task DeleteSelectedAsync()
    {
        if (_selectedItem is not { } selected) return;
        try
        {
            await Core.DeleteItemAsync(selected.ItemId);
            StatusText = "Deleted on all devices.";
            await ReloadAsync();
        }
        catch (Exception error)
        {
            StatusText = $"Delete failed: {error.Message}";
        }
    }

    protected override void DisposeCore()
    {
        CancelPendingQuery();
        base.DisposeCore();
    }
}
