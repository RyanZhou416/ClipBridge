using System.Collections.ObjectModel;

using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;
using ClipBridgeShell_CS.Services;

using CommunityToolkit.Mvvm.ComponentModel;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Home recent-items console. Selection only previews an item; the system
/// clipboard is written exclusively by the explicit Copy command via
/// <see cref="ClipboardAdapter"/> (shared with History and QuickPaste).
/// </summary>
public sealed class HomeViewModel : CoreAwareViewModel
{
    private const int RecentLimit = 10;

    private readonly HistoryStore _history;
    private readonly ContentStore _content;
    private readonly PeerStore _peers;
    private readonly PolicyStore _policy;
    private readonly ClipboardAdapter _adapter;
    private readonly QuickPasteCoordinator _coordinator;

    private ClipboardItemView? _selectedItem;
    private string _statusText = string.Empty;
    private string _noticeText;
    private int _disposed;

    public HomeViewModel(
        CoreLifecycleHost core,
        HistoryStore history,
        ContentStore content,
        PeerStore peers,
        PolicyStore policy,
        ClipboardAdapter adapter,
        QuickPasteCoordinator coordinator)
        : base(core)
    {
        _history = history ?? throw new ArgumentNullException(nameof(history));
        _content = content ?? throw new ArgumentNullException(nameof(content));
        _peers = peers ?? throw new ArgumentNullException(nameof(peers));
        _policy = policy ?? throw new ArgumentNullException(nameof(policy));
        _adapter = adapter ?? throw new ArgumentNullException(nameof(adapter));
        _coordinator = coordinator ?? throw new ArgumentNullException(nameof(coordinator));
        _noticeText = coordinator.LastNotice ?? string.Empty;
        _history.Changed += OnStoreChanged;
        _content.Changed += OnStoreChanged;
        _peers.Changed += OnSharingChanged;
        _policy.Changed += OnSharingChanged;
        _coordinator.Notice += OnNotice;
        RefreshItems();
    }

    public string Title => "Home";

    public string SharingSummaryLine => BuildSharingSummary();

    public ObservableCollection<ClipboardItemView> Items { get; } = new();

    public ClipboardItemView? SelectedItem
    {
        get => _selectedItem;
        set
        {
            if (!SetProperty(ref _selectedItem, value)) return;
            OnPropertyChanged(nameof(HasSelection));
            OnPropertyChanged(nameof(SelectedPreview));
            OnPropertyChanged(nameof(SelectedMeta));
            OnPropertyChanged(nameof(SelectedState));
        }
    }

    public bool HasSelection => _selectedItem is not null;

    public string SelectedPreview => _selectedItem?.Preview ?? "Select an item to preview it.";

    public string SelectedMeta => _selectedItem?.MetaLine ?? string.Empty;

    public string SelectedState => _selectedItem?.StateText ?? string.Empty;

    public string StatusText
    {
        get => _statusText;
        private set => SetProperty(ref _statusText, value);
    }

    public string NoticeText
    {
        get => _noticeText;
        private set
        {
            if (SetProperty(ref _noticeText, value)) OnPropertyChanged(nameof(HasNotice));
        }
    }

    public bool HasNotice => _noticeText.Length > 0;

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
        }
        catch (Exception error)
        {
            StatusText = $"Delete failed: {error.Message}";
        }
    }

    public void OpenQuickPaste() => _coordinator.Toggle();

    protected override void DisposeCore()
    {
        Interlocked.Exchange(ref _disposed, 1);
        _history.Changed -= OnStoreChanged;
        _content.Changed -= OnStoreChanged;
        _peers.Changed -= OnSharingChanged;
        _policy.Changed -= OnSharingChanged;
        _coordinator.Notice -= OnNotice;
        base.DisposeCore();
    }

    private void OnStoreChanged(object? sender, EventArgs e)
    {
        if (Volatile.Read(ref _disposed) != 0) return;
        RunOnUi(RefreshItems);
    }

    private void OnSharingChanged(object? sender, EventArgs e)
    {
        if (Volatile.Read(ref _disposed) != 0) return;
        RunOnUi(() => OnPropertyChanged(nameof(SharingSummaryLine)));
    }

    private string BuildSharingSummary()
    {
        var spaces = _peers.GetSpacesSnapshot();
        var defaultSpace = spaces.FirstOrDefault(space =>
            string.Equals(space.SpaceId, "default", StringComparison.OrdinalIgnoreCase)) ?? spaces.FirstOrDefault();
        var spaceName = defaultSpace is not null && !string.IsNullOrWhiteSpace(defaultSpace.Name)
            ? defaultSpace.Name
            : defaultSpace?.SpaceId ?? "default";

        var peers = _peers.GetSnapshot();
        var onlineTrusted = 0;
        var sharingTo = 0;
        foreach (var peer in peers)
        {
            if (peer.TrustState != NativeCore.TrustState.Trusted) continue;
            if (peer.Online) onlineTrusted++;
            if (peer.ShareTo) sharingTo++;
        }

        var trustText = _policy.Current?.Trust.Policy == NativeCore.TrustPolicyMode.AutoTrustSameAccount
            ? "Auto-trust same account"
            : "Manual approve";
        return $"Space: {spaceName} · Online trusted: {onlineTrusted} · Sharing to: {sharingTo} · Trust: {trustText}";
    }

    private void OnNotice(object? sender, string notice)
    {
        if (Volatile.Read(ref _disposed) != 0) return;
        RunOnUi(() => NoticeText = notice);
    }

    private void RefreshItems()
    {
        var previousId = _selectedItem?.ItemId;
        var snapshot = _history.GetSnapshot();
        var views = new List<ClipboardItemView>(Math.Min(RecentLimit, snapshot.Count));
        for (var index = 0; index < snapshot.Count && index < RecentLimit; index++)
        {
            views.Add(ClipboardItemView.Create(snapshot[index], _content));
        }

        Items.Clear();
        foreach (var view in views) Items.Add(view);
        SelectedItem = Items.FirstOrDefault(view => view.ItemId == previousId) ?? Items.FirstOrDefault();
    }
}
