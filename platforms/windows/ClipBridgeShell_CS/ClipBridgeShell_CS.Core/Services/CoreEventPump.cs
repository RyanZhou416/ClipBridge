using System.Threading.Channels;

using ClipBridgeShell_CS.Core.Stores;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Serializes Core events into the stores on a single background reader. The
/// bounded channel (4096) never blocks native callbacks: if it overflows, or if
/// Core reports a <c>StreamGap</c>, <see cref="ReconcileRequired"/> is raised so
/// the Shell re-pulls authoritative state instead of silently dropping data.
/// After <see cref="StopAndDrainAsync"/> starts, pending events are drained
/// without being dispatched so a closing shell never delivers stale updates.
/// </summary>
public sealed class CoreEventPump : IDisposable
{
    private const int ChannelCapacity = 4096;

    private readonly HistoryStore _history;
    private readonly PolicyStore _policy;
    private readonly ContentStore _content;
    private readonly CoreFetchAwaiter _awaiter;
    private readonly PeerStore? _peers;
    private readonly TransferStore? _transfers;
    private readonly object _gate = new();
    private Channel<NativeCore.CoreEventEnvelope> _channel;
    private Task? _loop;
    private int _stopped;
    private int _disposed;
    private int _reconcilePending;

    public CoreEventPump(
        HistoryStore historyStore,
        PolicyStore policyStore,
        ContentStore contentStore,
        CoreFetchAwaiter fetchAwaiter,
        PeerStore? peerStore = null,
        TransferStore? transferStore = null)
    {
        _history = historyStore ?? throw new ArgumentNullException(nameof(historyStore));
        _policy = policyStore ?? throw new ArgumentNullException(nameof(policyStore));
        _content = contentStore ?? throw new ArgumentNullException(nameof(contentStore));
        _awaiter = fetchAwaiter ?? throw new ArgumentNullException(nameof(fetchAwaiter));
        _peers = peerStore;
        _transfers = transferStore;
        _channel = CreateChannel();
    }

    public event EventHandler? ReconcileRequired;

    public void Start()
    {
        ObjectDisposedException.ThrowIf(Volatile.Read(ref _disposed) != 0, this);
        lock (_gate)
        {
            if (_loop is { IsCompleted: false })
            {
                return;
            }

            if (Volatile.Read(ref _stopped) != 0)
            {
                _channel = CreateChannel();
                Volatile.Write(ref _stopped, 0);
            }

            Interlocked.Exchange(ref _reconcilePending, 0);
            var channel = _channel;
            _loop = Task.Run(() => DrainAsync(channel));
        }
    }

    /// <summary>
    /// Non-blocking producer entry point for <c>CoreLifecycleHost.CoreEventReceived</c>.
    /// </summary>
    public void Enqueue(NativeCore.CoreEventEnvelope envelope)
    {
        ArgumentNullException.ThrowIfNull(envelope);
        if (Volatile.Read(ref _stopped) != 0 || Volatile.Read(ref _disposed) != 0)
        {
            return;
        }

        var channel = Volatile.Read(ref _channel);
        if (channel.Writer.TryWrite(envelope))
        {
            return;
        }

        if (Volatile.Read(ref _stopped) != 0)
        {
            return;
        }

        if (Interlocked.Exchange(ref _reconcilePending, 1) == 0)
        {
            RaiseReconcileRequired();
        }
    }

    public async Task StopAndDrainAsync()
    {
        Volatile.Write(ref _stopped, 1);
        Task? loop;
        Channel<NativeCore.CoreEventEnvelope> channel;
        lock (_gate)
        {
            channel = _channel;
            channel.Writer.TryComplete();
            loop = _loop;
        }

        if (loop is not null)
        {
            try
            {
                await loop.ConfigureAwait(false);
            }
            catch (Exception)
            {
                // A stopped pump must never throw out of shutdown.
            }
        }
        else
        {
            while (channel.Reader.TryRead(out _))
            {
                // Not started: empty the queue without dispatching.
            }
        }

        _awaiter.CancelAll();
        Interlocked.Exchange(ref _reconcilePending, 0);
    }

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0)
        {
            return;
        }

        try
        {
            StopAndDrainAsync().GetAwaiter().GetResult();
        }
        catch (Exception)
        {
            // Dispose is the last chance to stop the reader.
        }

        GC.SuppressFinalize(this);
    }

    private static Channel<NativeCore.CoreEventEnvelope> CreateChannel() =>
        Channel.CreateBounded<NativeCore.CoreEventEnvelope>(new BoundedChannelOptions(ChannelCapacity)
        {
            SingleReader = true,
            SingleWriter = false,
            FullMode = BoundedChannelFullMode.Wait,
            AllowSynchronousContinuations = false,
        });

    private async Task DrainAsync(Channel<NativeCore.CoreEventEnvelope> channel)
    {
        try
        {
            while (await channel.Reader.WaitToReadAsync().ConfigureAwait(false))
            {
                while (channel.Reader.TryRead(out var envelope))
                {
                    if (Volatile.Read(ref _stopped) != 0)
                    {
                        continue;
                    }

                    try
                    {
                        Apply(envelope);
                    }
                    catch (Exception)
                    {
                        MarkReconcileRequired();
                    }
                }
            }
        }
        catch (ChannelClosedException)
        {
            // Writer completed while the pump is stopping; nothing to dispatch.
        }
        finally
        {
            Interlocked.Exchange(ref _reconcilePending, 0);
        }
    }

    private void Apply(NativeCore.CoreEventEnvelope envelope)
    {
        switch (envelope.Event)
        {
            case NativeCore.CoreEvent.ItemAdded added:
                _history.ApplyAdded(added.Item);
                break;
            case NativeCore.CoreEvent.ItemUpdated updated:
                _history.ApplyUpdated(updated.Item);
                break;
            case NativeCore.CoreEvent.ItemDeleted deleted:
                _history.ApplyDeleted(deleted.ItemId);
                break;
            case NativeCore.CoreEvent.PolicyUpdated policy:
                _policy.Apply(policy.Policy);
                break;
            case NativeCore.CoreEvent.RepresentationReady ready:
                _content.MarkReady(ready.ItemId, ready.RepIndex, ready.FetchId);
                _awaiter.CompleteReady(ready.FetchId, ready.ItemId, ready.RepIndex, ready.Blake3Hex);
                break;
            case NativeCore.CoreEvent.FetchFailed failed:
                _content.MarkFailed(
                    failed.ItemId,
                    failed.RepIndex,
                    failed.FetchId,
                    failed.Message ?? failed.Reason.ToString());
                _awaiter.CompleteFailed(
                    failed.FetchId,
                    failed.ItemId,
                    failed.RepIndex,
                    failed.Reason.ToString());
                break;
            case NativeCore.CoreEvent.PeerUpdated peerUpdated:
                _peers?.ApplyPeerUpdated(
                    peerUpdated.Peer,
                    _policy.Current?.Trust.Policy == NativeCore.TrustPolicyMode.AutoTrustSameAccount);
                break;
            case NativeCore.CoreEvent.PeerPresenceChanged presence:
                _peers?.ApplyPresenceChanged(
                    presence.EndpointId,
                    presence.Online,
                    presence.SessionEpoch);
                break;
            case NativeCore.CoreEvent.PendingPeerApproval pending:
                _peers?.ApplyPendingApproval(
                    pending.EndpointId,
                    pending.DeviceName,
                    pending.Sas,
                    pending.ExpiresMs);
                break;
            case NativeCore.CoreEvent.SpacesUpdated spaces:
                _peers?.ApplySpacesUpdated(spaces.Spaces);
                break;
            case NativeCore.CoreEvent.SyncUpdated sync:
                _peers?.ApplySyncUpdated(
                    sync.SpaceId,
                    sync.PeerEndpointId,
                    sync.State,
                    sync.LastSyncMs);
                break;
            case NativeCore.CoreEvent.AccountPasswordRotated rotated:
                _peers?.NotifyAccountPasswordRotated(rotated.EndpointId);
                break;
            case NativeCore.CoreEvent.TaskUpdated taskUpdated:
                _transfers?.ApplyTaskUpdated(taskUpdated);
                break;
            case NativeCore.CoreEvent.TransferProgress progress:
                _transfers?.ApplyTransferProgress(progress);
                break;
            case NativeCore.CoreEvent.FetchProgress:
                // Fetch progress is informational only; RepresentationReady and
                // FetchFailed remain the authority for ContentStore and the awaiter.
                break;
            case NativeCore.CoreEvent.StreamGap:
                Interlocked.Exchange(ref _reconcilePending, 0);
                RaiseReconcileRequired();
                break;
            default:
                break;
        }
    }

    private void MarkReconcileRequired()
    {
        if (Interlocked.Exchange(ref _reconcilePending, 1) == 0)
        {
            RaiseReconcileRequired();
        }
    }

    private void RaiseReconcileRequired()
    {
        var handlers = ReconcileRequired;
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
                // A reconcile subscriber failure must not stop the pump.
            }
        }
    }
}
