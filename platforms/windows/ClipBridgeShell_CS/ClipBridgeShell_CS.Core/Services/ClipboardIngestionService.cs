using System.Diagnostics;
using System.Text;

using ClipBridgeShell_CS.Core.Native;
using ClipBridgeShell_CS.Core.Stores;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Services;

public sealed record SnapshotRepresentation(string Mime, string? RelName, byte[]? Bytes, string? FilePath);

public sealed record ClipboardSnapshot(
    NativeCore.ItemKind Kind,
    IReadOnlyList<SnapshotRepresentation> Representations,
    string? PreviewText,
    string? SearchText);

public sealed record PendingSoftLimitIngest(
    NativeCore.ClipboardMeta Meta,
    ulong LimitBytes,
    ulong ActualBytes,
    IReadOnlyList<ulong> LeaseIds);

public sealed record IngestSnapshotResult(
    NativeCore.IngestOutcome? Outcome,
    PendingSoftLimitIngest? PendingSoftLimit,
    NativeCore.CoreErrorCode? DeniedCode,
    string? ErrorMessage);

public sealed record PreparedClipboardPayload(
    NativeCore.ItemKind Kind,
    string? PlainText,
    string? HtmlFragment,
    byte[]? ImageBytes,
    string? ImageMime,
    NativeCore.ExportLease? ExportLease,
    long ElapsedMs);

/// <summary>
/// Data-plane first ingestion plus clipboard prepare. A soft-limit rejection
/// keeps its ingest leases for explicit confirm/cancel; every other denial
/// releases them at once. Read leases are released before returning; only file
/// lists return an <c>ExportLease</c> that the caller owns.
/// </summary>
public sealed class ClipboardIngestionService
{
    private static readonly TimeSpan DefaultFetchTimeout = TimeSpan.FromSeconds(30);
    private readonly CoreLifecycleHost _host;
    private readonly ContentStore _contentStore;
    private readonly CoreFetchAwaiter _fetchAwaiter;

    public ClipboardIngestionService(
        CoreLifecycleHost host,
        ContentStore contentStore,
        CoreFetchAwaiter fetchAwaiter)
    {
        _host = host ?? throw new ArgumentNullException(nameof(host));
        _contentStore = contentStore ?? throw new ArgumentNullException(nameof(contentStore));
        _fetchAwaiter = fetchAwaiter ?? throw new ArgumentNullException(nameof(fetchAwaiter));
    }

    public async Task<IngestSnapshotResult> IngestSnapshotAsync(
        ClipboardSnapshot snapshot,
        bool acknowledgeOverSoft = false,
        CancellationToken ct = default)
    {
        ArgumentNullException.ThrowIfNull(snapshot);
        ct.ThrowIfCancellationRequested();
        var instanceId = RequireInstanceId();
        var receipts = new List<DataBlobReceipt>(snapshot.Representations.Count);
        try
        {
            foreach (var representation in snapshot.Representations)
            {
                ct.ThrowIfCancellationRequested();
                receipts.Add(IngestRepresentation(instanceId, representation));
            }
        }
        catch (CbDataException error)
        {
            ReleaseLeaseIds(instanceId, receipts.Select(receipt => receipt.LeaseId));
            return Denied(MapDataStatus(error.Status), error.Message);
        }
        catch
        {
            ReleaseLeaseIds(instanceId, receipts.Select(receipt => receipt.LeaseId));
            throw;
        }

        NativeCore.ClipboardMeta meta;
        try
        {
            meta = BuildMeta(snapshot, receipts, acknowledgeOverSoft);
        }
        catch
        {
            ReleaseLeaseIds(instanceId, receipts.Select(receipt => receipt.LeaseId));
            throw;
        }

        return await CommitAsync(instanceId, meta, receipts, ct).ConfigureAwait(false);
    }

    public async Task<IngestSnapshotResult> ConfirmSoftLimitAsync(
        PendingSoftLimitIngest pending,
        CancellationToken ct = default)
    {
        ArgumentNullException.ThrowIfNull(pending);
        var instanceId = _host.InstanceId;
        var meta = pending.Meta with { AcknowledgeOverSoft = true };
        try
        {
            ct.ThrowIfCancellationRequested();
            var outcome = await _host.IngestClipboardMetaAsync(meta).ConfigureAwait(false);
            return new IngestSnapshotResult(outcome, null, null, null);
        }
        catch (NativeCore.CoreException.SoftLimitExceeded soft)
        {
            return new IngestSnapshotResult(
                null,
                pending with
                {
                    LimitBytes = soft.limitBytes,
                    ActualBytes = soft.actualBytes
                },
                null,
                null);
        }
        catch (NativeCore.CoreException denied)
        {
            ReleaseLeaseIds(instanceId, pending.LeaseIds);
            return Denied(NativeCore.CbCoreMethods.CoreErrorCode(denied), denied.Message);
        }
        catch
        {
            ReleaseLeaseIds(instanceId, pending.LeaseIds);
            throw;
        }
    }

    public void CancelPendingSoftLimit(PendingSoftLimitIngest pending)
    {
        ArgumentNullException.ThrowIfNull(pending);
        ReleaseLeaseIds(_host.InstanceId, pending.LeaseIds);
    }

    public async Task<PreparedClipboardPayload> PrepareClipboardWriteAsync(
        NativeCore.HistoryItem item,
        TimeSpan? fetchTimeout = null,
        CancellationToken ct = default)
    {
        ArgumentNullException.ThrowIfNull(item);
        ct.ThrowIfCancellationRequested();
        var instanceId = RequireInstanceId();
        var timeout = fetchTimeout ?? DefaultFetchTimeout;
        var started = Stopwatch.GetTimestamp();
        switch (item.Kind)
        {
            case NativeCore.ItemKind.Text:
                {
                    var representation = FindByMime(item, "text/plain") ?? FirstRepresentation(item);
                    if (representation is null)
                    {
                        throw new InvalidOperationException("text item has no representation");
                    }

                    var plain = Encoding.UTF8.GetString(
                        await ReadBytesAsync(item, representation, instanceId, timeout, ct)
                            .ConfigureAwait(false));
                    return new(item.Kind, plain, null, null, null, null, Elapsed(started));
                }
            case NativeCore.ItemKind.RichText:
                {
                    var plainRepresentation = FindByMime(item, "text/plain");
                    var htmlRepresentation = FindByMime(item, "text/html");
                    string? plain = null;
                    string? html = null;
                    if (plainRepresentation is not null)
                    {
                        plain = Encoding.UTF8.GetString(
                            await ReadBytesAsync(item, plainRepresentation, instanceId, timeout, ct)
                                .ConfigureAwait(false));
                    }

                    if (htmlRepresentation is not null)
                    {
                        html = Encoding.UTF8.GetString(
                            await ReadBytesAsync(item, htmlRepresentation, instanceId, timeout, ct)
                                .ConfigureAwait(false));
                    }

                    if (plain is null && html is null)
                    {
                        throw new InvalidOperationException(
                            "rich text item has no text/plain or text/html representation");
                    }

                    return new(item.Kind, plain, html, null, null, null, Elapsed(started));
                }
            case NativeCore.ItemKind.Image:
                {
                    var representation = FindImageRepresentation(item)
                        ?? throw new InvalidOperationException("image item has no image representation");
                    var bytes = await ReadBytesAsync(item, representation, instanceId, timeout, ct)
                        .ConfigureAwait(false);
                    return new(item.Kind, null, null, bytes, representation.Mime, null, Elapsed(started));
                }
            case NativeCore.ItemKind.FileList:
                {
                    ct.ThrowIfCancellationRequested();
                    var export = await _host.MaterializeItemExportAsync(item.ItemId).ConfigureAwait(false);
                    if (ct.IsCancellationRequested)
                    {
                        try
                        {
                            _host.ReleaseExport(export.ExportId);
                        }
                        catch (Exception)
                        {
                            // Best-effort cancellation cleanup.
                        }

                        ct.ThrowIfCancellationRequested();
                    }

                    return new(item.Kind, null, null, null, null, export, Elapsed(started));
                }
            default:
                throw new NotSupportedException(
                    $"item kind {item.Kind} cannot be prepared for clipboard write");
        }
    }

    private async Task<IngestSnapshotResult> CommitAsync(
        ulong instanceId,
        NativeCore.ClipboardMeta meta,
        List<DataBlobReceipt> receipts,
        CancellationToken ct)
    {
        try
        {
            ct.ThrowIfCancellationRequested();
            var outcome = await _host.IngestClipboardMetaAsync(meta).ConfigureAwait(false);
            return new IngestSnapshotResult(outcome, null, null, null);
        }
        catch (NativeCore.CoreException.SoftLimitExceeded soft)
        {
            return new IngestSnapshotResult(
                null,
                new PendingSoftLimitIngest(
                    meta,
                    soft.limitBytes,
                    soft.actualBytes,
                    receipts.Select(receipt => receipt.LeaseId).ToArray()),
                null,
                null);
        }
        catch (NativeCore.CoreException denied)
        {
            ReleaseLeaseIds(instanceId, receipts.Select(receipt => receipt.LeaseId));
            return Denied(NativeCore.CbCoreMethods.CoreErrorCode(denied), denied.Message);
        }
        catch
        {
            ReleaseLeaseIds(instanceId, receipts.Select(receipt => receipt.LeaseId));
            throw;
        }
    }

    private async Task<byte[]> ReadBytesAsync(
        NativeCore.HistoryItem item,
        NativeCore.RepresentationInfo representation,
        ulong instanceId,
        TimeSpan timeout,
        CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        var blake3Hex = await EnsureLocalAsync(item.ItemId, representation, timeout, ct)
            .ConfigureAwait(false);
        var hash = ParseHash(blake3Hex);
        byte[] bytes;
        using (var lease = CoreDataPlane.OpenBlobPath(instanceId, hash))
        {
            bytes = CoreDataPlane.ReadSlice(instanceId, lease.LeaseId, 0, lease.SizeBytes);
        }

        return bytes;
    }

    private async Task<string> EnsureLocalAsync(
        string itemId,
        NativeCore.RepresentationInfo representation,
        TimeSpan timeout,
        CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        var handle = await _host.EnsureRepresentationReadyAsync(
            new NativeCore.FetchRequest(itemId, representation.RepIndex)).ConfigureAwait(false);
        if (handle.AlreadyReady)
        {
            _contentStore.MarkReady(itemId, representation.RepIndex);
            return handle.Blake3Hex;
        }

        var waitTask = _fetchAwaiter.RegisterAndWaitAsync(handle.FetchId, timeout, ct);
        if (!waitTask.IsCompleted)
        {
            _contentStore.MarkFetching(
                itemId,
                representation.RepIndex,
                handle.FetchId,
                handle.SizeBytes);
        }

        FetchTerminalResult result;
        try
        {
            result = await waitTask.ConfigureAwait(false);
        }
        catch (OperationCanceledException)
        {
            _contentStore.MarkCanceled(itemId, representation.RepIndex, handle.FetchId);
            TryCancelFetch(handle.FetchId);
            throw;
        }

        if (!result.Succeeded)
        {
            var timedOut = string.Equals(result.FailureReason, "Timeout", StringComparison.Ordinal);
            if (timedOut)
            {
                TryCancelFetch(handle.FetchId);
            }

            _contentStore.MarkFailed(
                itemId,
                representation.RepIndex,
                handle.FetchId,
                result.FailureReason ?? "FetchFailed");
            if (timedOut)
            {
                throw new TimeoutException(
                    $"Fetch {handle.FetchId} for item {itemId} representation {representation.RepIndex} timed out.");
            }

            throw new InvalidOperationException(
                $"Fetch {handle.FetchId} for item {itemId} representation {representation.RepIndex} failed: {result.FailureReason}.");
        }

        _contentStore.MarkReady(itemId, representation.RepIndex, handle.FetchId);
        return result.Blake3Hex ?? handle.Blake3Hex;
    }

    private void TryCancelFetch(string fetchId)
    {
        try
        {
            _host.CancelFetch(fetchId);
        }
        catch (Exception)
        {
            // Cancellation cleanup is best effort.
        }
    }

    private ulong RequireInstanceId()
    {
        var instanceId = _host.InstanceId;
        return instanceId != 0
            ? instanceId
            : throw new NativeCore.CoreException.NotReady("Core is not initialized.");
    }

    private static DataBlobReceipt IngestRepresentation(
        ulong instanceId,
        SnapshotRepresentation representation)
    {
        if (representation.Bytes is not null)
        {
            return CoreDataPlane.IngestBytes(instanceId, representation.Bytes);
        }

        if (!string.IsNullOrWhiteSpace(representation.FilePath))
        {
            return CoreDataPlane.IngestFile(instanceId, representation.FilePath);
        }

        throw new ArgumentException(
            "a clipboard representation requires either Bytes or FilePath.",
            nameof(representation));
    }

    private static NativeCore.ClipboardMeta BuildMeta(
        ClipboardSnapshot snapshot,
        List<DataBlobReceipt> receipts,
        bool acknowledgeOverSoft)
    {
        var representations = new NativeCore.LocalRepresentation[receipts.Count];
        for (var index = 0; index < receipts.Count; index++)
        {
            var source = snapshot.Representations[index];
            var receipt = receipts[index];
            representations[index] = new NativeCore.LocalRepresentation(
                (uint)index,
                source.Mime,
                source.RelName,
                Convert.ToHexString(receipt.Blake3).ToLowerInvariant(),
                receipt.SizeBytes,
                receipt.LeaseId);
        }

        return new NativeCore.ClipboardMeta(
            snapshot.Kind,
            representations,
            snapshot.PreviewText,
            snapshot.SearchText,
            acknowledgeOverSoft);
    }

    private static void ReleaseLeaseIds(ulong instanceId, IEnumerable<ulong> leaseIds)
    {
        foreach (var leaseId in leaseIds)
        {
            try
            {
                CoreDataPlane.ReleaseLease(instanceId, leaseId);
            }
            catch (CbDataException)
            {
                // The lease may already be consumed, expired, or the Core shut down.
            }
        }
    }

    private static IngestSnapshotResult Denied(NativeCore.CoreErrorCode code, string? message) =>
        new(null, null, code, message);

    private static NativeCore.CoreErrorCode MapDataStatus(CbDataStatus status) => status switch
    {
        CbDataStatus.InvalidArgument => NativeCore.CoreErrorCode.InvalidArgument,
        CbDataStatus.InvalidInstance or CbDataStatus.NotReady => NativeCore.CoreErrorCode.NotReady,
        CbDataStatus.NotFound => NativeCore.CoreErrorCode.NotFound,
        CbDataStatus.Shutdown => NativeCore.CoreErrorCode.ShuttingDown,
        CbDataStatus.Busy => NativeCore.CoreErrorCode.Busy,
        CbDataStatus.TooLarge or CbDataStatus.SliceTooLarge => NativeCore.CoreErrorCode.TooLarge,
        CbDataStatus.InvalidLease => NativeCore.CoreErrorCode.IngestLeaseInvalid,
        CbDataStatus.Io => NativeCore.CoreErrorCode.Io,
        CbDataStatus.Unsupported => NativeCore.CoreErrorCode.Unsupported,
        _ => NativeCore.CoreErrorCode.Internal,
    };

    private static NativeCore.RepresentationInfo? FindByMime(
        NativeCore.HistoryItem item,
        string mime) =>
        Array.Find(item.Representations, value => string.Equals(
            value.Mime,
            mime,
            StringComparison.OrdinalIgnoreCase));

    private static NativeCore.RepresentationInfo? FirstRepresentation(NativeCore.HistoryItem item) =>
        item.Representations.Length > 0 ? item.Representations[0] : null;

    private static NativeCore.RepresentationInfo? FindImageRepresentation(NativeCore.HistoryItem item) =>
        Array.Find(item.Representations, value => string.Equals(
            value.Mime,
            "image/png",
            StringComparison.OrdinalIgnoreCase))
        ?? Array.Find(item.Representations, value => value.Mime.StartsWith(
            "image/",
            StringComparison.OrdinalIgnoreCase));

    private static byte[] ParseHash(string blake3Hex)
    {
        var hash = Convert.FromHexString(blake3Hex);
        return hash.Length == 32
            ? hash
            : throw new InvalidOperationException("BLAKE3 hash must be 32 bytes.");
    }

    private static long Elapsed(long startedTimestamp) =>
        (long)Stopwatch.GetElapsedTime(startedTimestamp).TotalMilliseconds;
}
