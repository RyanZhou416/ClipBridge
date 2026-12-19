using System.Collections.ObjectModel;
using System.Diagnostics;
using System.Globalization;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;
using ClipBridgeShell_CS.Core.ViewLogic;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Services;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Home dashboard state: hero recent-card strip (latest 12 items), sharing/resource/
/// control overview, peers and copy toast. Core data is read only from the stores;
/// policy is written only through <c>update_policy</c>.
/// </summary>
public sealed class HomeViewModel : CoreAwareViewModel
{
    private const int RecentLimit = 12;
    private readonly HistoryStore _history;
    private readonly ContentStore _content;
    private readonly PolicyStore _policy;
    private readonly PeerStore _peers;
    private readonly TransferStore _transfers;
    private readonly ClipboardAdapter _adapter;
    private readonly LocalSettingsService _settings;
    private readonly NavigationService _navigation;
    private string _copyStatusMessage = string.Empty;
    private string _accountSummaryText = string.Empty;
    private string _currentCacheBytesFormatted = "0 B";
    private int _outboundPeerCount;
    private int _inboundPeerCount;
    private int _onlinePeerCount;
    private int _activeTransfersCount;
    private DashboardChartsSnapshot _chartsSnapshot;

    public HomeViewModel(
        CoreLifecycleHost core,
        HistoryStore history,
        ContentStore content,
        PolicyStore policy,
        PeerStore peers,
        TransferStore transfers,
        ClipboardAdapter adapter,
        LocalSettingsService settings,
        NavigationService navigation)
        : base(core)
    {
        _history = history ?? throw new ArgumentNullException(nameof(history));
        _content = content ?? throw new ArgumentNullException(nameof(content));
        _policy = policy ?? throw new ArgumentNullException(nameof(policy));
        _peers = peers ?? throw new ArgumentNullException(nameof(peers));
        _transfers = transfers ?? throw new ArgumentNullException(nameof(transfers));
        _adapter = adapter ?? throw new ArgumentNullException(nameof(adapter));
        _settings = settings ?? throw new ArgumentNullException(nameof(settings));
        _navigation = navigation ?? throw new ArgumentNullException(nameof(navigation));
        _history.Changed += OnHistoryChanged;
        _peers.Changed += OnPeersChanged;
        _policy.Changed += OnPolicyChanged;
        _transfers.Changed += OnTransfersChanged;
        _settings.Changed += OnSettingsChanged;
        Core.StateChanged += OnCoreStateChanged;
        RefreshRecent();
        RefreshPeers();
        RefreshTransfers();
        RefreshCache();
        RefreshPreferences();
        RefreshAccountSummary();
        _chartsSnapshot = BuildCharts();
    }

    public string Title => "Home";
    public ObservableCollection<ClipboardItemView> RecentItems { get; } = new();
    public ObservableCollection<PeerItemView> Peers { get; } = new();
    public event EventHandler<bool>? CopyToastRequested;
    public event EventHandler? ChartsUpdated;
    public DashboardChartsSnapshot ChartsSnapshot => _chartsSnapshot;
    public string CacheChartPeakText => _chartsSnapshot.CacheBytesSeries.PeakLabel;
    public string ActivityChartPeakText => _chartsSnapshot.ActivitySeries.PeakLabel;
    public string TransferChartPeakText => _chartsSnapshot.TransferSeries.PeakLabel;
    public int OutboundPeerCount
    {
        get => _outboundPeerCount; private set => SetProperty(ref _outboundPeerCount, value);
    }
    public int InboundPeerCount
    {
        get => _inboundPeerCount; private set => SetProperty(ref _inboundPeerCount, value);
    }
    public int OnlinePeerCount
    {
        get => _onlinePeerCount; private set => SetProperty(ref _onlinePeerCount, value);
    }
    public int ActiveTransfersCount
    {
        get => _activeTransfersCount; private set => SetProperty(ref _activeTransfersCount, value);
    }
    public string CurrentCacheBytesFormatted
    {
        get => _currentCacheBytesFormatted; private set => SetProperty(ref _currentCacheBytesFormatted, value);
    }
    public string CopyStatusMessage
    {
        get => _copyStatusMessage; private set => SetProperty(ref _copyStatusMessage, value);
    }
    public string AccountSummaryText
    {
        get => _accountSummaryText; private set => SetProperty(ref _accountSummaryText, value);
    }

    public bool ClipboardCaptureEnabled
    {
        get => _policy.CaptureEnabled;
        set
        {
            if (value == ClipboardCaptureEnabled) return;
            _ = ApplyCaptureAsync(value);
        }
    }

    public bool ClipboardSharingEnabled
    {
        get => _policy.Current?.Sync.Enabled ?? true;
        set
        {
            if (value == ClipboardSharingEnabled) return;
            _ = ApplySharingAsync(value);
        }
    }

    public bool DisableAcrylicOnStatsCards => _settings.Current.DisableAcrylicOnStatsCards;
    public string BackgroundImagePath => _settings.Current.BackgroundImagePath;

    public async Task CopyItemAsync(ClipboardItemView? item)
    {
        if (item is null) return;
        try
        {
            var result = await _adapter.ApplyItemToClipboardAsync(item.Item);
            CopyStatusMessage = result.Succeeded
                ? "Copied to clipboard"
                : result.ErrorMessage ?? "Failed to copy content";
            CopyToastRequested?.Invoke(this, result.Succeeded);
        }
        catch (Exception error)
        {
            CopyStatusMessage = $"Copy failed: {error.Message}";
            CopyToastRequested?.Invoke(this, false);
        }
    }

    public async Task ClearCacheAsync()
    {
        if (Core.State != CoreState.Ready)
        {
            CopyStatusMessage = "Core is not ready.";
            CopyToastRequested?.Invoke(this, false);
            return;
        }
        try
        {
            var report = await Core.TriggerGcAsync(NativeCore.GcScope.Cache).ConfigureAwait(true);
            RefreshCache();
            CopyStatusMessage = $"Cache cleared, {FormatBytes(report.TotalBytesFreed)} freed";
            CopyToastRequested?.Invoke(this, true);
        }
        catch (Exception error)
        {
            CopyStatusMessage = $"Clear cache failed: {error.Message}";
            CopyToastRequested?.Invoke(this, false);
        }
    }

    /// <summary>Re-reads the Core snapshot and every store projection.</summary>
    public Task RefreshAsync()
    {
        if (_policy.Current is null && Core.State == CoreState.Ready) RefreshPolicy();
        RefreshRecent();
        RefreshPeers();
        RefreshTransfers();
        RefreshCache();
        RefreshAccountSummary();
        RefreshPreferences();
        RefreshCharts();
        return Task.CompletedTask;
    }

    public void NavigateToHistory() => _navigation.NavigateTo(ShellPageKeys.History);
    public void NavigateToDevices() => _navigation.NavigateTo(ShellPageKeys.Devices);
    public void NavigateToTransfers() => _navigation.NavigateTo(ShellPageKeys.Transfers);
    public void NavigateToSettings() => _navigation.NavigateTo(ShellPageKeys.Settings);

    protected override void DisposeCore()
    {
        _history.Changed -= OnHistoryChanged;
        _peers.Changed -= OnPeersChanged;
        _policy.Changed -= OnPolicyChanged;
        _transfers.Changed -= OnTransfersChanged;
        _settings.Changed -= OnSettingsChanged;
        Core.StateChanged -= OnCoreStateChanged;
        base.DisposeCore();
    }

    private async Task ApplyCaptureAsync(bool enabled)
    {
        var policy = EnsurePolicy();
        if (policy is null)
        {
            NotifyPolicy();
            return;
        }
        try
        {
            var capture = new NativeCore.CapturePolicy(enabled, policy.Capture.MaxFilesPerList);
            _policy.Apply(await Core.UpdatePolicyAsync(new NativeCore.PolicyPatch(
                capture, null, null, null, null, null, null, null, null, null, null))
                .ConfigureAwait(true));
        }
        catch (Exception error)
        {
            Debug.WriteLine($"Home clipboard capture update failed: {error.Message}");
            NotifyPolicy();
        }
    }

    private async Task ApplySharingAsync(bool enabled)
    {
        var policy = EnsurePolicy();
        if (policy is null)
        {
            NotifyPolicy();
            return;
        }
        try
        {
            var sync = policy.Sync with { Enabled = enabled };
            _policy.Apply(await Core.UpdatePolicyAsync(new NativeCore.PolicyPatch(
                null, null, null, null, null, null, null, sync, null, null, null))
                .ConfigureAwait(true));
        }
        catch (Exception error)
        {
            Debug.WriteLine($"Home clipboard sharing update failed: {error.Message}");
            NotifyPolicy();
        }
    }

    private NativeCore.ProfilePolicy? EnsurePolicy()
    {
        if (_policy.Current is { } current) return current;
        if (Core.State != CoreState.Ready) return null;
        try
        {
            var loaded = Core.GetPolicy();
            _policy.Apply(loaded);
            return loaded;
        }
        catch (Exception error)
        {
            Debug.WriteLine($"Home policy load failed: {error.Message}");
            return null;
        }
    }

    private void RefreshPolicy()
    {
        try
        {
            _policy.RefreshFromHost(Core);
        }
        catch (Exception error)
        {
            Debug.WriteLine($"Home policy refresh failed: {error.Message}");
        }
    }

    private void RefreshRecent()
    {
        var snapshot = _history.GetSnapshot();
        RecentItems.Clear();
        for (var index = 0; index < snapshot.Count && index < RecentLimit; index++)
        {
            RecentItems.Add(ClipboardItemView.Create(snapshot[index], _content));
        }

        RefreshCharts();
    }

    private void RefreshPeers()
    {
        var snapshot = _peers.GetSnapshot();
        Peers.Clear();
        foreach (var peer in snapshot)
        {
            var sync = string.IsNullOrEmpty(peer.EndpointId) ? null : _peers.GetSyncStatus(peer.EndpointId);
            Peers.Add(PeerItemView.Create(peer, null, sync));
        }

        var summary = DisplayFormatters.SummarizePeers(snapshot.Select(peer => (
            peer.TrustState == NativeCore.TrustState.Trusted,
            peer.ShareTo,
            peer.AcceptFrom,
            peer.Online)));
        OutboundPeerCount = summary.OutboundAllowedCount;
        InboundPeerCount = summary.InboundAllowedCount;
        OnlinePeerCount = summary.OnlineCount;
    }

    private void RefreshTransfers()
    {
        var active = 0;
        foreach (var task in _transfers.GetSnapshot())
        {
            if (task.State is NativeCore.TransferTaskState.Queued
                or NativeCore.TransferTaskState.Running
                or NativeCore.TransferTaskState.Paused) active++;
        }
        ActiveTransfersCount = active;
        RefreshCharts();
    }

    private void RefreshCache()
    {
        if (Core.State != CoreState.Ready)
        {
            CurrentCacheBytesFormatted = "0 B";
            return;
        }
        try
        {
            CurrentCacheBytesFormatted = FormatBytes(Core.GetHealthSnapshot().BlobCacheBytes);
        }
        catch (Exception error)
        {
            Debug.WriteLine($"Home health snapshot failed: {error.Message}");
        }
    }

    private void RefreshAccountSummary()
    {
        var profile = Core.ProfileId;
        var profileText = profile is null ? "No profile" : $"Profile {profile}";
        AccountSummaryText = $"{Environment.MachineName} · {profileText}";
    }

    private void RefreshPreferences()
    {
        OnPropertyChanged(nameof(DisableAcrylicOnStatsCards));
        OnPropertyChanged(nameof(BackgroundImagePath));
    }

    private void NotifyPolicy()
    {
        OnPropertyChanged(nameof(ClipboardCaptureEnabled));
        OnPropertyChanged(nameof(ClipboardSharingEnabled));
    }

    private void OnHistoryChanged(object? sender, EventArgs e) => RunOnUi(RefreshRecent);
    private void OnPeersChanged(object? sender, EventArgs e) => RunOnUi(RefreshPeers);
    private void OnPolicyChanged(object? sender, EventArgs e) => RunOnUi(NotifyPolicy);
    private void OnTransfersChanged(object? sender, EventArgs e) => RunOnUi(RefreshTransfers);
    private void OnSettingsChanged(object? sender, HostPreferences preferences) => RunOnUi(RefreshPreferences);

    private void OnCoreStateChanged(CoreState state) => RunOnUi(() =>
    {
        if (state == CoreState.Ready && _policy.Current is null) RefreshPolicy();
        NotifyPolicy();
        RefreshCache();
        RefreshAccountSummary();
    });

    private DashboardChartsSnapshot BuildCharts() =>
        DashboardChartSeries.Build(
            _history.GetSnapshot(),
            _transfers.GetSnapshot(),
            DateTimeOffset.UtcNow.ToUnixTimeMilliseconds());

    private void RefreshCharts()
    {
        _chartsSnapshot = BuildCharts();
        OnPropertyChanged(nameof(ChartsSnapshot));
        OnPropertyChanged(nameof(CacheChartPeakText));
        OnPropertyChanged(nameof(ActivityChartPeakText));
        OnPropertyChanged(nameof(TransferChartPeakText));
        ChartsUpdated?.Invoke(this, EventArgs.Empty);
    }

    private static string FormatBytes(ulong bytes) => DisplayFormatters.FormatBytes(bytes);
}
