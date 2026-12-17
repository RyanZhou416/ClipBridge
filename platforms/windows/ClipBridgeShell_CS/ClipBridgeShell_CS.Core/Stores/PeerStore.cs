using ClipBridgeShell_CS.Core.Services;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Stores;

public sealed record PendingPeerApprovalNotice(
    string EndpointId,
    string DeviceName,
    string Sas,
    long ExpiresMs);

public sealed record PeerSyncStatus(
    string SpaceId,
    string PeerEndpointId,
    NativeCore.SyncPeerState State,
    long LastSyncMs);

/// <summary>
/// Thread-safe projection of known peers, spaces, sync states, and in-memory
/// pending SAS notices. Pending SAS values are held strictly in memory, never
/// logged or persisted, and cleared on trust, revocation, disconnect, or expiry.
/// </summary>
public sealed class PeerStore
{
    private const uint ReconcilePageSize = 100;

    private readonly object _gate = new();
    private readonly Dictionary<string, NativeCore.PeerInfo> _peers =
        new(StringComparer.Ordinal);
    private readonly Dictionary<string, PendingPeerApprovalNotice> _pendingApprovals =
        new(StringComparer.Ordinal);
    private readonly Dictionary<SyncKey, PeerSyncStatus> _syncStatuses = new();

    private NativeCore.PeerInfo[] _ordered = [];
    private NativeCore.SpaceInfo[] _spaces = [];

    public event EventHandler? Changed;

    public event EventHandler<PendingPeerApprovalNotice>? PendingApprovalReceived;

    public event EventHandler<NativeCore.PeerInfo>? PeerAutoTrusted;

    public event EventHandler<string>? AccountPasswordRotatedReceived;

    public IReadOnlyList<NativeCore.PeerInfo> GetSnapshot()
    {
        lock (_gate)
        {
            return _ordered;
        }
    }

    public IReadOnlyList<NativeCore.SpaceInfo> GetSpacesSnapshot()
    {
        lock (_gate)
        {
            return _spaces;
        }
    }

    public NativeCore.PeerInfo? FindById(string endpointId)
    {
        ArgumentException.ThrowIfNullOrEmpty(endpointId);
        lock (_gate)
        {
            return _peers.TryGetValue(endpointId, out var peer) ? peer : null;
        }
    }

    public PeerSyncStatus? GetSyncStatus(string endpointId, string spaceId = "default")
    {
        ArgumentException.ThrowIfNullOrEmpty(endpointId);
        ArgumentException.ThrowIfNullOrEmpty(spaceId);
        lock (_gate)
        {
            return _syncStatuses.TryGetValue(new SyncKey(spaceId, endpointId), out var status)
                ? status
                : null;
        }
    }

    public PendingPeerApprovalNotice? GetActivePendingApproval(string endpointId)
    {
        ArgumentException.ThrowIfNullOrEmpty(endpointId);
        var nowMs = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        lock (_gate)
        {
            if (!_pendingApprovals.TryGetValue(endpointId, out var notice))
            {
                return null;
            }

            if (notice.ExpiresMs <= nowMs)
            {
                _pendingApprovals.Remove(endpointId);
                return null;
            }

            return notice;
        }
    }

    public async Task ReconcileAsync(CoreLifecycleHost host, bool includeRevoked = true)
    {
        ArgumentNullException.ThrowIfNull(host);
        var fetched = new Dictionary<string, NativeCore.PeerInfo>(StringComparer.Ordinal);
        string? cursor = null;
        while (true)
        {
            var page = await host.ListPeersAsync(
                new NativeCore.PeerQuery(includeRevoked, cursor, ReconcilePageSize))
                .ConfigureAwait(false);
            foreach (var peer in page.Peers)
            {
                fetched[peer.EndpointId] = peer;
            }

            if (string.IsNullOrEmpty(page.NextCursor)
                || string.Equals(page.NextCursor, cursor, StringComparison.Ordinal)
                || page.Peers.Length == 0)
            {
                break;
            }

            cursor = page.NextCursor;
        }

        var nowMs = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        lock (_gate)
        {
            _peers.Clear();
            foreach (var pair in fetched)
            {
                _peers[pair.Key] = pair.Value;
            }

            PrunePendingApprovalsLocked(nowMs);
            RebuildPeersLocked();
        }

        RaiseChanged();
    }

    public void ApplyPeerUpdated(NativeCore.PeerInfo peer, bool autoTrustPolicyEnabled)
    {
        ArgumentNullException.ThrowIfNull(peer);
        bool raiseAutoTrusted;
        lock (_gate)
        {
            _peers.TryGetValue(peer.EndpointId, out var previous);
            var wasTrusted = previous?.TrustState == NativeCore.TrustState.Trusted;
            var hadPendingApproval = false;
            if (peer.TrustState == NativeCore.TrustState.Trusted
                || string.IsNullOrEmpty(peer.PendingSas))
            {
                hadPendingApproval = _pendingApprovals.Remove(peer.EndpointId);
            }

            _peers[peer.EndpointId] = peer;
            RebuildPeersLocked();

            raiseAutoTrusted = !wasTrusted
                && peer.TrustState == NativeCore.TrustState.Trusted
                && autoTrustPolicyEnabled
                && !hadPendingApproval
                && string.IsNullOrEmpty(previous?.PendingSas);
        }

        RaiseChanged();
        if (raiseAutoTrusted)
        {
            RaiseEvent(PeerAutoTrusted, peer);
        }
    }

    public void ApplyPresenceChanged(string endpointId, bool online, ulong sessionEpoch)
    {
        ArgumentException.ThrowIfNullOrEmpty(endpointId);
        var changed = false;
        lock (_gate)
        {
            if (!online && _pendingApprovals.Remove(endpointId))
            {
                changed = true;
            }

            if (_peers.TryGetValue(endpointId, out var existing))
            {
                _peers[endpointId] = existing with
                {
                    Online = online,
                    SessionEpoch = sessionEpoch,
                    PendingSas = online ? existing.PendingSas : null,
                };
                RebuildPeersLocked();
                changed = true;
            }
        }

        if (changed)
        {
            RaiseChanged();
        }
    }

    public void ApplyPendingApproval(string endpointId, string deviceName, string sas, long expiresMs)
    {
        ArgumentException.ThrowIfNullOrEmpty(endpointId);
        ArgumentNullException.ThrowIfNull(deviceName);
        ArgumentException.ThrowIfNullOrEmpty(sas);

        var notice = new PendingPeerApprovalNotice(endpointId, deviceName, sas, expiresMs);
        lock (_gate)
        {
            _pendingApprovals[endpointId] = notice;
            if (_peers.TryGetValue(endpointId, out var existing)
                && existing.TrustState == NativeCore.TrustState.PendingTrust)
            {
                _peers[endpointId] = existing with
                {
                    DeviceName = string.IsNullOrEmpty(deviceName) ? existing.DeviceName : deviceName,
                    PendingSas = sas,
                };
                RebuildPeersLocked();
            }
        }

        RaiseChanged();
        RaiseEvent(PendingApprovalReceived, notice);
    }

    public void ApplySpacesUpdated(IReadOnlyList<NativeCore.SpaceInfo> spaces)
    {
        ArgumentNullException.ThrowIfNull(spaces);
        lock (_gate)
        {
            _spaces = spaces.ToArray();
        }

        RaiseChanged();
    }

    public void ApplySyncUpdated(
        string spaceId,
        string peerEndpointId,
        NativeCore.SyncPeerState state,
        long lastSyncMs)
    {
        ArgumentException.ThrowIfNullOrEmpty(spaceId);
        ArgumentException.ThrowIfNullOrEmpty(peerEndpointId);
        lock (_gate)
        {
            _syncStatuses[new SyncKey(spaceId, peerEndpointId)] =
                new PeerSyncStatus(spaceId, peerEndpointId, state, lastSyncMs);
        }

        RaiseChanged();
    }

    public void NotifyAccountPasswordRotated(string endpointId)
    {
        ArgumentException.ThrowIfNullOrEmpty(endpointId);
        RaiseEvent(AccountPasswordRotatedReceived, endpointId);
    }

    public void Clear()
    {
        bool changed;
        lock (_gate)
        {
            changed = _peers.Count > 0
                || _pendingApprovals.Count > 0
                || _spaces.Length > 0
                || _syncStatuses.Count > 0;
            if (changed)
            {
                _peers.Clear();
                _pendingApprovals.Clear();
                _syncStatuses.Clear();
                _ordered = [];
                _spaces = [];
            }
        }

        if (changed)
        {
            RaiseChanged();
        }
    }

    private void PrunePendingApprovalsLocked(long nowMs)
    {
        if (_pendingApprovals.Count == 0)
        {
            return;
        }

        var staleKeys = new List<string>();
        foreach (var pair in _pendingApprovals)
        {
            var expired = pair.Value.ExpiresMs <= nowMs;
            var noLongerPending = _peers.TryGetValue(pair.Key, out var peer)
                && (peer.TrustState == NativeCore.TrustState.Trusted
                    || string.IsNullOrEmpty(peer.PendingSas));
            if (expired || noLongerPending)
            {
                staleKeys.Add(pair.Key);
            }
        }

        foreach (var key in staleKeys)
        {
            _pendingApprovals.Remove(key);
        }
    }

    private void RebuildPeersLocked()
    {
        var ordered = _peers.Values.ToArray();
        Array.Sort(ordered, ComparePeers);
        _ordered = ordered;
    }

    private static int ComparePeers(NativeCore.PeerInfo left, NativeCore.PeerInfo right)
    {
        var byRank = TrustGroupRank(left).CompareTo(TrustGroupRank(right));
        if (byRank != 0)
        {
            return byRank;
        }

        var byLastSeen = CompareLastSeenDescending(left.LastSeenMs, right.LastSeenMs);
        if (byLastSeen != 0)
        {
            return byLastSeen;
        }

        var byName = string.Compare(left.DeviceName, right.DeviceName, StringComparison.OrdinalIgnoreCase);
        if (byName != 0)
        {
            return byName;
        }

        var byNameOrdinal = string.CompareOrdinal(left.DeviceName, right.DeviceName);
        return byNameOrdinal != 0
            ? byNameOrdinal
            : string.CompareOrdinal(left.EndpointId, right.EndpointId);
    }

    private static int TrustGroupRank(NativeCore.PeerInfo peer) => peer.TrustState switch
    {
        NativeCore.TrustState.PendingTrust => 0,
        NativeCore.TrustState.Trusted => peer.Online ? 1 : 2,
        NativeCore.TrustState.Revoked => 3,
        _ => 4,
    };

    private static int CompareLastSeenDescending(long? left, long? right)
    {
        if (left.HasValue && right.HasValue)
        {
            return right.Value.CompareTo(left.Value);
        }

        if (left.HasValue != right.HasValue)
        {
            return left.HasValue ? -1 : 1;
        }

        return 0;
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

    private void RaiseEvent<T>(EventHandler<T>? handlers, T payload)
    {
        if (handlers is null)
        {
            return;
        }

        foreach (var handler in handlers.GetInvocationList())
        {
            try
            {
                ((EventHandler<T>)handler)(this, payload);
            }
            catch (Exception)
            {
                // A subscriber failure must not corrupt the projection.
            }
        }
    }

    private readonly struct SyncKey(string spaceId, string peerEndpointId) : IEquatable<SyncKey>
    {
        private readonly string _spaceId = spaceId;
        private readonly string _peerEndpointId = peerEndpointId;

        public bool Equals(SyncKey other) =>
            string.Equals(_spaceId, other._spaceId, StringComparison.Ordinal)
            && string.Equals(_peerEndpointId, other._peerEndpointId, StringComparison.Ordinal);

        public override bool Equals(object? obj) => obj is SyncKey other && Equals(other);

        public override int GetHashCode() =>
            HashCode.Combine(
                StringComparer.Ordinal.GetHashCode(_spaceId),
                StringComparer.Ordinal.GetHashCode(_peerEndpointId));
    }
}
