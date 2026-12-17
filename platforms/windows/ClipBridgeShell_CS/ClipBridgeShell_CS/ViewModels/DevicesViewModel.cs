using System.Collections.ObjectModel;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;
using ClipBridgeShell_CS.Models;
using ClipBridgeShell_CS.Services;

using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Devices page ViewModel: local identity summary, Core-backed trust policy,
/// cross-network <c>cb-pair://</c> tickets, and peer trust/sharing rules.
/// All business truth stays in Core/Stores; local notes are display-only.
/// </summary>
public sealed partial class DevicesViewModel : CoreAwareViewModel
{
    private readonly PeerStore _peers;
    private readonly PolicyStore _policy;
    private readonly ProfileUnlockOrchestrator _orchestrator;
    private readonly LocalSettingsService _settings;
    private readonly ClipboardAdapter _adapter;

    private PeerItemView? _selectedPeer;
    private bool _includeRevoked = true;
    private bool _isEndpointExpanded;
    private bool _isUpdatingTrustPolicy;
    private bool _isRefreshing;
    private bool _isBannerOpen;
    private string _bannerTitle = string.Empty;
    private string _bannerMessage = string.Empty;
    private InfoBarSeverity _bannerSeverity = InfoBarSeverity.Informational;
    private int _disposed;

    public DevicesViewModel(
        CoreLifecycleHost core,
        PeerStore peers,
        PolicyStore policy,
        ProfileUnlockOrchestrator orchestrator,
        LocalSettingsService settings,
        ClipboardAdapter adapter)
        : base(core)
    {
        _peers = peers ?? throw new ArgumentNullException(nameof(peers));
        _policy = policy ?? throw new ArgumentNullException(nameof(policy));
        _orchestrator = orchestrator ?? throw new ArgumentNullException(nameof(orchestrator));
        _settings = settings ?? throw new ArgumentNullException(nameof(settings));
        _adapter = adapter ?? throw new ArgumentNullException(nameof(adapter));

        Core.StateChanged += OnCoreStateChanged;
        _peers.Changed += OnPeersChanged;
        _peers.PendingApprovalReceived += OnPendingApprovalReceived;
        _peers.PeerAutoTrusted += OnPeerAutoTrusted;
        _peers.AccountPasswordRotatedReceived += OnAccountPasswordRotatedReceived;
        _policy.Changed += OnPolicyChanged;
        _settings.Changed += OnSettingsChanged;
        RefreshPeers();
    }

    public event EventHandler<PendingPeerApprovalNotice>? PendingApprovalPromptRequested;

    public string Title => "Devices";
    public ObservableCollection<PeerItemView> Peers { get; } = new();
    public bool IsCoreReady => Core.State == CoreState.Ready;
    public string FullEndpointId => Core.EndpointId ?? Diagnostics.EndpointId ?? "(unavailable)";
    public string ShortEndpointId => PeerItemView.FormatShortEndpointId(Core.EndpointId ?? Diagnostics.EndpointId);
    public bool HasEndpointId => !string.IsNullOrWhiteSpace(Core.EndpointId ?? Diagnostics.EndpointId);
    public string EndpointExpandButtonText => _isEndpointExpanded ? "Hide full ID" : "Show full ID";
    public Visibility FullEndpointVisibility => _isEndpointExpanded ? Visibility.Visible : Visibility.Collapsed;
    public string SpaceName => ResolveSpaceName();
    public string SpaceLine => $"Space: {SpaceName}";
    public bool CanToggleTrustPolicy => IsCoreReady && !_isUpdatingTrustPolicy;
    public Visibility EmptyPeersVisibility => Peers.Count == 0 ? Visibility.Visible : Visibility.Collapsed;

    public string LocalDeviceName => !string.IsNullOrWhiteSpace(_orchestrator.ActiveProfile?.DeviceName)
        ? _orchestrator.ActiveProfile.DeviceName
        : Environment.MachineName;

    /// <summary>Projected directly from Core's <see cref="PolicyStore"/>; never mirrored locally.</summary>
    public bool IsAutoTrustSameAccount =>
        _policy.Current?.Trust.Policy == NativeCore.TrustPolicyMode.AutoTrustSameAccount;

    public string TrustPolicyDescription => IsAutoTrustSameAccount
        ? "Auto-trust same account: same-account devices join automatically and can be revoked anytime."
        : "Manual approve: confirm the 6-digit security code (SAS) on first connection.";

    public PeerItemView? SelectedPeer
    {
        get => _selectedPeer; set => SetProperty(ref _selectedPeer, value);
    }
    public bool IncludeRevoked
    {
        get => _includeRevoked; set
        {
            if (SetProperty(ref _includeRevoked, value)) RefreshPeers();
        }
    }
    public bool IsRefreshing
    {
        get => _isRefreshing; private set => SetProperty(ref _isRefreshing, value);
    }
    public bool IsBannerOpen
    {
        get => _isBannerOpen; private set => SetProperty(ref _isBannerOpen, value);
    }
    public string BannerTitle
    {
        get => _bannerTitle; private set => SetProperty(ref _bannerTitle, value);
    }
    public string BannerMessage
    {
        get => _bannerMessage; private set => SetProperty(ref _bannerMessage, value);
    }
    public InfoBarSeverity BannerSeverity
    {
        get => _bannerSeverity; private set => SetProperty(ref _bannerSeverity, value);
    }

    public bool IsEndpointExpanded
    {
        get => _isEndpointExpanded;
        private set
        {
            if (!SetProperty(ref _isEndpointExpanded, value)) return;
            OnPropertyChanged(nameof(EndpointExpandButtonText));
            OnPropertyChanged(nameof(FullEndpointVisibility));
        }
    }

    public string PeerCountText
    {
        get
        {
            if (Peers.Count == 0) return "No devices discovered or paired yet.";
            var pending = Peers.Count(peer => peer.IsPendingTrust);
            return pending > 0 ? $"{Peers.Count} device(s) · {pending} waiting for approval" : $"{Peers.Count} device(s)";
        }
    }

    public async Task InitializeAsync()
    {
        RefreshCoreBoundProperties();
        if (IsCoreReady) await ReconcileAsync();
        else RefreshPeers();
    }

    public async Task ReconcileAsync()
    {
        if (!IsCoreReady || _isRefreshing) return;
        IsRefreshing = true;
        try { await _peers.ReconcileAsync(Core, includeRevoked: true); }
        catch (Exception error) { SetBanner("Refresh failed", DescribeCoreError(error), InfoBarSeverity.Warning); }
        finally { IsRefreshing = false; }
    }

    public void ToggleEndpointExpanded() => IsEndpointExpanded = !IsEndpointExpanded;
    public void DismissBanner() => IsBannerOpen = false;

    public async Task CopyLocalEndpointIdAsync()
    {
        var endpointId = Core.EndpointId ?? Diagnostics.EndpointId;
        if (string.IsNullOrWhiteSpace(endpointId)) return;
        var result = await _adapter.WriteInternalTextAsync(endpointId);
        SetCopyBanner(result, "Endpoint ID copied", "Copied local Endpoint ID via internal write (excluded from clipboard history).");
    }

    public async Task SetAutoTrustSameAccountAsync(bool enabled)
    {
        if (!IsCoreReady || _isUpdatingTrustPolicy || IsAutoTrustSameAccount == enabled) return;
        _isUpdatingTrustPolicy = true;
        OnPropertyChanged(nameof(CanToggleTrustPolicy));
        try
        {
            var mode = enabled ? NativeCore.TrustPolicyMode.AutoTrustSameAccount : NativeCore.TrustPolicyMode.ManualApprove;
            var patch = new NativeCore.PolicyPatch(
                null, null, null, null, null, null, new NativeCore.TrustPolicy(mode), null, null, null, null);
            var updated = await Core.UpdatePolicyAsync(patch);
            _policy.Apply(updated);
            SetBanner(
                "Trust policy updated",
                enabled ? "Auto-trust same account is now enabled in Core." : "Manual SAS approval is now required for new devices.",
                InfoBarSeverity.Informational);
        }
        catch (Exception error)
        {
            SetBanner("Trust policy update failed", DescribeCoreError(error), InfoBarSeverity.Error);
            OnPropertyChanged(nameof(IsAutoTrustSameAccount));
        }
        finally
        {
            _isUpdatingTrustPolicy = false;
            OnPropertyChanged(nameof(CanToggleTrustPolicy));
            OnPropertyChanged(nameof(TrustPolicyDescription));
        }
    }

    public PendingPeerApprovalNotice? BuildPendingApprovalNotice(PeerItemView peer)
    {
        ArgumentNullException.ThrowIfNull(peer);
        if (_peers.GetActivePendingApproval(peer.EndpointId) is { } active) return active;
        if (!string.IsNullOrWhiteSpace(peer.PendingSas))
        {
            return new PendingPeerApprovalNotice(peer.EndpointId, peer.DeviceName, peer.PendingSas, 0);
        }

        SetBanner(
            "No active SAS available",
            $"Wait for {peer.DisplayTitle} to complete handshake before verifying the 6-digit security code.",
            InfoBarSeverity.Informational);
        return null;
    }

    public async Task ApprovePeerAsync(string endpointId, string sas)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(endpointId);
        ArgumentException.ThrowIfNullOrWhiteSpace(sas);
        try
        {
            var approved = await Core.ApprovePeerAsync(endpointId, sas);
            SetBanner("Device trusted", $"{ResolvePeerDisplayName(approved)} is now trusted.", InfoBarSeverity.Success);
        }
        catch (Exception error) { SetBanner("Approval failed", DescribeCoreError(error), InfoBarSeverity.Error); }
    }

    public async Task RevokePeerAsync(string endpointId)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(endpointId);
        try
        {
            var revoked = await Core.RevokePeerAsync(endpointId);
            SetBanner(
                "Trust revoked",
                $"Revoked {ResolvePeerDisplayName(revoked)}. Metadata and transfer exchange stopped immediately.",
                InfoBarSeverity.Informational);
        }
        catch (Exception error) { SetBanner("Revoke failed", DescribeCoreError(error), InfoBarSeverity.Error); }
    }

    public async Task ToggleShareToAsync(PeerItemView peer)
    {
        ArgumentNullException.ThrowIfNull(peer);
        try { await Core.SetPeerPolicyAsync(peer.EndpointId, new NativeCore.PeerPolicyPatch(!peer.ShareTo, null)); }
        catch (Exception error) { SetBanner("Sharing rule update failed", DescribeCoreError(error), InfoBarSeverity.Error); }
    }

    public async Task ToggleAcceptFromAsync(PeerItemView peer)
    {
        ArgumentNullException.ThrowIfNull(peer);
        try { await Core.SetPeerPolicyAsync(peer.EndpointId, new NativeCore.PeerPolicyPatch(null, !peer.AcceptFrom)); }
        catch (Exception error) { SetBanner("Accept rule update failed", DescribeCoreError(error), InfoBarSeverity.Error); }
    }

    public async Task CopyPeerInfoAsync(PeerItemView peer)
    {
        ArgumentNullException.ThrowIfNull(peer);
        // Never include PendingSas or any credential material in copied info.
        var lines = new List<string>
        {
            $"Device: {peer.DeviceName}",
            $"Endpoint ID: {peer.EndpointId}",
            $"Trust: {peer.TrustStateText}",
            $"Status: {peer.OnlineText}",
            peer.LastSeenText,
            $"Rules: {peer.RulesSummary}",
        };
        if (!string.IsNullOrWhiteSpace(peer.LocalNote)) lines.Insert(1, $"Local note: {peer.LocalNote}");

        var result = await _adapter.WriteInternalTextAsync(string.Join(Environment.NewLine, lines));
        SetCopyBanner(result, "Device info copied", $"Copied non-sensitive summary for {peer.DisplayTitle} (excluded from clipboard history).");
    }

    public async Task SaveLocalNoteAsync(string endpointId, string? note)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(endpointId);
        try
        {
            var current = _settings.Current;
            var updatedNotes = BuildNotesLookup(current.PeerNotes);
            var trimmed = (note ?? string.Empty).Trim();
            if (trimmed.Length == 0) updatedNotes.Remove(endpointId);
            else updatedNotes[endpointId] = trimmed;

            await _settings.SaveAsync(current with { PeerNotes = updatedNotes });
            SetBanner(
                "Local note saved",
                trimmed.Length == 0 ? "Cleared local display note." : "Updated local display note (this device only; not synced).",
                InfoBarSeverity.Informational);
        }
        catch (Exception error) { SetBanner("Note save failed", $"Could not save local note ({error.GetType().Name}).", InfoBarSeverity.Warning); }
    }

    protected override void DisposeCore()
    {
        Interlocked.Exchange(ref _disposed, 1);
        Core.StateChanged -= OnCoreStateChanged;
        _peers.Changed -= OnPeersChanged;
        _peers.PendingApprovalReceived -= OnPendingApprovalReceived;
        _peers.PeerAutoTrusted -= OnPeerAutoTrusted;
        _peers.AccountPasswordRotatedReceived -= OnAccountPasswordRotatedReceived;
        _policy.Changed -= OnPolicyChanged;
        _settings.Changed -= OnSettingsChanged;
        ClearActiveTicketState();
        base.DisposeCore();
    }

    private void OnCoreStateChanged(CoreState state) => DispatchIfAlive(RefreshCoreBoundProperties);
    private void OnPeersChanged(object? sender, EventArgs e) => DispatchIfAlive(RefreshPeers);
    private void OnPolicyChanged(object? sender, EventArgs e) => DispatchIfAlive(RefreshPolicyProperties);
    private void OnSettingsChanged(object? sender, HostPreferences p) => DispatchIfAlive(RefreshPeers);

    private void OnPendingApprovalReceived(object? sender, PendingPeerApprovalNotice notice) =>
        DispatchIfAlive(() => { RefreshPeers(); PendingApprovalPromptRequested?.Invoke(this, notice); });

    private void OnPeerAutoTrusted(object? sender, NativeCore.PeerInfo peer) =>
        DispatchIfAlive(() =>
        {
            RefreshPeers();
            SetBanner(
                "New device auto-trusted",
                $"{ResolvePeerDisplayName(peer)} joined via same-account auto-trust. You can revoke it anytime from the device list.",
                InfoBarSeverity.Warning);
        });

    private void OnAccountPasswordRotatedReceived(object? sender, string endpointId) =>
        DispatchIfAlive(() => SetBanner(
            "Account password updated on another device",
            $"Device {PeerItemView.FormatShortEndpointId(endpointId)} rotated the account password. Verify or update the password on this device in Settings.",
            InfoBarSeverity.Warning));

    private void DispatchIfAlive(Action action)
    {
        if (Volatile.Read(ref _disposed) == 0) RunOnUi(action);
    }

    private void RefreshCoreBoundProperties()
    {
        OnPropertyChanged(nameof(IsCoreReady));
        OnPropertyChanged(nameof(LocalDeviceName));
        OnPropertyChanged(nameof(FullEndpointId));
        OnPropertyChanged(nameof(ShortEndpointId));
        OnPropertyChanged(nameof(HasEndpointId));
        OnPropertyChanged(nameof(CanExportTicket));
        OnPropertyChanged(nameof(CanImportTicket));
        RefreshPolicyProperties();
    }

    private void RefreshPolicyProperties()
    {
        OnPropertyChanged(nameof(IsAutoTrustSameAccount));
        OnPropertyChanged(nameof(TrustPolicyDescription));
        OnPropertyChanged(nameof(CanToggleTrustPolicy));
    }

    private void RefreshPeers()
    {
        var previousId = _selectedPeer?.EndpointId;
        var notes = BuildNotesLookup(_settings.Current.PeerNotes);
        Peers.Clear();
        foreach (var peer in _peers.GetSnapshot())
        {
            if (!_includeRevoked && peer.TrustState == NativeCore.TrustState.Revoked) continue;
            notes.TryGetValue(peer.EndpointId, out var note);
            Peers.Add(PeerItemView.Create(peer, note, _peers.GetSyncStatus(peer.EndpointId)));
        }

        SelectedPeer = previousId is not null
            ? Peers.FirstOrDefault(item => string.Equals(item.EndpointId, previousId, StringComparison.OrdinalIgnoreCase))
            : null;
        OnPropertyChanged(nameof(PeerCountText));
        OnPropertyChanged(nameof(EmptyPeersVisibility));
        OnPropertyChanged(nameof(SpaceName));
        OnPropertyChanged(nameof(SpaceLine));
    }

    private void SetBanner(string title, string message, InfoBarSeverity severity)
    {
        BannerTitle = title;
        BannerMessage = message;
        BannerSeverity = severity;
        IsBannerOpen = true;
    }
}
