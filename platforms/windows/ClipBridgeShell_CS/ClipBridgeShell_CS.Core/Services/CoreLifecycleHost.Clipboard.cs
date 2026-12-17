using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Services;

// M5.2 clipboard command forwarding plus the native event ingress that feeds
// CoreEventPump. Commands are forwarded lock-free to the live client; the
// lifecycle semaphore is never taken here. Mutable pipeline stores live in
// ClipBridgeShell_CS.Core.Stores.
public sealed partial class CoreLifecycleHost
{
    /// <summary>
    /// Every native Core event, forwarded after the diagnostic <c>onEvent</c>
    /// callback supplied to the constructor. Subscribers run on the Core callback
    /// thread and must not block.
    /// </summary>
    public event Action<NativeCore.CoreEventEnvelope>? CoreEventReceived;

    public Task<NativeCore.IngestOutcome> IngestClipboardMetaAsync(NativeCore.ClipboardMeta meta)
    {
        ArgumentNullException.ThrowIfNull(meta);
        return ForwardAsync(client => client.IngestClipboardMeta(meta));
    }

    public Task<NativeCore.HistoryPage> ListHistoryAsync(NativeCore.HistoryQuery query) =>
        ForwardAsync(client => client.ListHistory(query));

    public Task<NativeCore.SearchPage> SearchHistoryAsync(NativeCore.SearchQuery query) =>
        ForwardAsync(client => client.SearchHistory(query));

    public Task<NativeCore.FetchHandle> EnsureRepresentationReadyAsync(NativeCore.FetchRequest request) =>
        ForwardAsync(client => client.EnsureRepresentationReady(request));

    public bool CancelFetch(string fetchId) =>
        Forward(client => client.CancelFetch(fetchId));

    public Task<NativeCore.ItemPinOutcome> SetItemPinnedAsync(string itemId, bool pinned) =>
        ForwardAsync(client => client.SetItemPinned(itemId, pinned));

    public Task<NativeCore.DeleteOutcome> DeleteItemAsync(string itemId) =>
        ForwardAsync(client => client.DeleteItem(itemId));

    public Task<NativeCore.EvictOutcome> EvictItemLocalCacheAsync(string itemId) =>
        ForwardAsync(client => client.EvictItemLocalCache(itemId));

    public Task<NativeCore.ExportLease> MaterializeItemExportAsync(string itemId) =>
        ForwardAsync(client => client.MaterializeItemExport(itemId));

    public void ReleaseExport(string exportId)
    {
        try
        {
            RequireClient().ReleaseExport(exportId);
        }
        catch (Exception error)
        {
            RecordError(error);
            throw;
        }
    }

    /// <summary>
    /// Invoked from the generated <c>CoreEventSink</c> callback. The diagnostic
    /// sink and the pump subscribers are isolated from each other so a failing
    /// subscriber can never prevent the other from seeing the event.
    /// </summary>
    private void DispatchCoreEvent(NativeCore.CoreEventEnvelope envelope)
    {
        try
        {
            _onEvent?.Invoke(envelope);
        }
        catch (Exception)
        {
            // Diagnostic sinks are optional; the original bridge swallowed this.
        }

        var handlers = CoreEventReceived;
        if (handlers is null)
        {
            return;
        }

        foreach (var handler in handlers.GetInvocationList())
        {
            try
            {
                ((Action<NativeCore.CoreEventEnvelope>)handler)(envelope);
            }
            catch (Exception)
            {
                // Subscriber failures must not escape into native callback code.
            }
        }
    }
}
