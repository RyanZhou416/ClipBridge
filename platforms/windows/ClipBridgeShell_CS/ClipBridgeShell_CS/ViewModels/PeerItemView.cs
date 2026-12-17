using System.Globalization;

using ClipBridgeShell_CS.Core.Stores;

using Microsoft.UI.Xaml;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Read-only UI projection of a Core <c>PeerInfo</c>, optional display-only
/// local note, and latest OpLog sync status.
/// </summary>
public sealed class PeerItemView
{
    private PeerItemView(
        NativeCore.PeerInfo peer,
        string? localNote,
        PeerSyncStatus? syncStatus)
    {
        Peer = peer;
        ShortEndpointId = FormatShortEndpointId(peer.EndpointId);
        DeviceName = string.IsNullOrWhiteSpace(peer.DeviceName)
            ? ShortEndpointId
            : peer.DeviceName.Trim();

        var trimmedNote = string.IsNullOrWhiteSpace(localNote) ? null : localNote.Trim();
        LocalNote = trimmedNote;
        DisplayTitle = trimmedNote is not null
            ? $"{trimmedNote} ({DeviceName})"
            : DeviceName;

        TrustStateText = peer.TrustState switch
        {
            NativeCore.TrustState.PendingTrust => "Pending approval",
            NativeCore.TrustState.Trusted => "Trusted",
            NativeCore.TrustState.Revoked => "Revoked",
            _ => peer.TrustState.ToString(),
        };

        OnlineText = peer.Online ? "Online" : "Offline";
        LastSeenText = peer.LastSeenMs is > 0
            ? $"Last seen {DateTimeOffset.FromUnixTimeMilliseconds(peer.LastSeenMs.Value).ToLocalTime().ToString("MMM d HH:mm", CultureInfo.InvariantCulture)}"
            : "Last seen: —";

        RulesSummary = $"Share: {(peer.ShareTo ? "On" : "Off")} · Accept: {(peer.AcceptFrom ? "On" : "Off")}";
        SyncStateText = syncStatus?.State switch
        {
            NativeCore.SyncPeerState.Exchanging => "Syncing",
            NativeCore.SyncPeerState.Error => "Sync error",
            NativeCore.SyncPeerState.Idle => "Idle",
            _ => string.Empty,
        };

        StatusLine = string.IsNullOrEmpty(SyncStateText) || syncStatus?.State == NativeCore.SyncPeerState.Idle
            ? $"{TrustStateText} · {OnlineText} · {LastSeenText}"
            : $"{TrustStateText} · {OnlineText} · {SyncStateText} · {LastSeenText}";
    }

    public NativeCore.PeerInfo Peer
    {
        get;
    }

    public string EndpointId => Peer.EndpointId;

    public string ShortEndpointId
    {
        get;
    }

    public string DisplayTitle
    {
        get;
    }

    public string DeviceName
    {
        get;
    }

    public string? LocalNote
    {
        get;
    }

    public string TrustStateText
    {
        get;
    }

    public string OnlineText
    {
        get;
    }

    public string LastSeenText
    {
        get;
    }

    public string RulesSummary
    {
        get;
    }

    public string SyncStateText
    {
        get;
    }

    public string StatusLine
    {
        get;
    }

    public bool ShareTo => Peer.ShareTo;

    public bool AcceptFrom => Peer.AcceptFrom;

    public bool IsPendingTrust => Peer.TrustState == NativeCore.TrustState.PendingTrust;

    public bool IsTrusted => Peer.TrustState == NativeCore.TrustState.Trusted;

    public bool IsRevoked => Peer.TrustState == NativeCore.TrustState.Revoked;

    public bool HasPendingSas => !string.IsNullOrWhiteSpace(Peer.PendingSas);

    /// <summary>In-memory SAS from Core only; never logged or persisted.</summary>
    public string? PendingSas => Peer.PendingSas;

    public bool CanToggleRules => IsTrusted;

    public bool CanRevoke => !IsRevoked;

    public Visibility PendingBadgeVisibility => IsPendingTrust ? Visibility.Visible : Visibility.Collapsed;

    public Visibility ApproveActionVisibility => IsPendingTrust ? Visibility.Visible : Visibility.Collapsed;

    public Visibility RevokeActionVisibility => !IsRevoked ? Visibility.Visible : Visibility.Collapsed;

    public string ShareButtonText => ShareTo ? "Share: On" : "Share: Off";

    public string AcceptButtonText => AcceptFrom ? "Accept: On" : "Accept: Off";

    public string RevokeButtonText => IsPendingTrust ? "Reject" : "Revoke";

    public string ShareToMenuText => ShareTo ? "Disable Share to this device" : "Enable Share to this device";

    public string AcceptFromMenuText => AcceptFrom ? "Disable Accept from this device" : "Enable Accept from this device";

    public string RevokeMenuText => IsPendingTrust ? "Reject device…" : "Revoke trust…";

    public static PeerItemView Create(
        NativeCore.PeerInfo peer,
        string? localNote = null,
        PeerSyncStatus? syncStatus = null)
    {
        ArgumentNullException.ThrowIfNull(peer);
        return new PeerItemView(peer, localNote, syncStatus);
    }

    public static string FormatShortEndpointId(string? endpointId)
    {
        if (string.IsNullOrWhiteSpace(endpointId))
        {
            return "(none)";
        }

        var trimmed = endpointId.Trim();
        return trimmed.Length <= 17
            ? trimmed
            : $"{trimmed[..8]}…{trimmed[^8..]}";
    }
}
