using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Services;

// M5.5 peer trust, pairing ticket and policy command forwarding. Commands are
// forwarded lock-free to the live client without taking the lifecycle gate;
// secrets (SAS, pair ticket URI) are never formatted into logs or exceptions.
public sealed partial class CoreLifecycleHost
{
    public Task<NativeCore.PeerPage> ListPeersAsync(NativeCore.PeerQuery query)
    {
        ArgumentNullException.ThrowIfNull(query);
        return ForwardAsync(client => client.ListPeers(query));
    }

    public Task<NativeCore.PeerInfo> ApprovePeerAsync(string endpointId, string sas)
    {
        ArgumentNullException.ThrowIfNull(endpointId);
        ArgumentNullException.ThrowIfNull(sas);
        return ForwardAsync(client => client.ApprovePeer(endpointId, sas));
    }

    public Task<NativeCore.PeerInfo> RevokePeerAsync(string endpointId)
    {
        ArgumentNullException.ThrowIfNull(endpointId);
        return ForwardAsync(client => client.RevokePeer(endpointId));
    }

    public Task<NativeCore.PeerInfo> SetPeerPolicyAsync(
        string endpointId,
        NativeCore.PeerPolicyPatch patch)
    {
        ArgumentNullException.ThrowIfNull(endpointId);
        ArgumentNullException.ThrowIfNull(patch);
        return ForwardAsync(client => client.SetPeerPolicy(endpointId, patch));
    }

    public Task<NativeCore.PairTicket> ExportPairTicketAsync(uint? ttlSeconds = null) =>
        ForwardAsync(client => client.ExportPairTicket(ttlSeconds));

    public Task<NativeCore.PairImportOutcome> ImportPairTicketAsync(string uri)
    {
        ArgumentNullException.ThrowIfNull(uri);
        return ForwardAsync(client => client.ImportPairTicket(uri));
    }
}
