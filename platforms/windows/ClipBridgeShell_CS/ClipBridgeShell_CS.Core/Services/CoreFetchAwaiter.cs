namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Terminal outcome of one lazy fetch, correlated by <c>fetch_id</c>.
/// </summary>
public sealed record FetchTerminalResult(
    bool Succeeded,
    string FetchId,
    string ItemId,
    uint RepIndex,
    string? Blake3Hex,
    string? FailureReason);

/// <summary>
/// Correlates <c>RepresentationReady</c>/<c>FetchFailed</c> events with the
/// <c>EnsureRepresentationReady</c> handle that requested them. Events that
/// arrive before the caller registers are cached (bounded) and returned
/// immediately, so the wait never misses a fast terminal event.
/// </summary>
public sealed class CoreFetchAwaiter
{
    private const int EarlyCapacity = 64;

    private readonly object _gate = new();
    private readonly Dictionary<string, TaskCompletionSource<FetchTerminalResult>> _waiters =
        new(StringComparer.Ordinal);
    private readonly Dictionary<string, FetchTerminalResult> _early =
        new(StringComparer.Ordinal);
    private readonly Queue<string> _earlyOrder = new();

    /// <summary>
    /// Waits for the terminal event of <paramref name="fetchId"/>. A timeout
    /// returns a failed result with reason <c>Timeout</c>; cancelling
    /// <paramref name="cancellationToken"/> throws <see cref="OperationCanceledException"/>.
    /// </summary>
    public async Task<FetchTerminalResult> RegisterAndWaitAsync(
        string fetchId,
        TimeSpan timeout,
        CancellationToken cancellationToken)
    {
        ArgumentException.ThrowIfNullOrEmpty(fetchId);
        TaskCompletionSource<FetchTerminalResult>? waiter = null;
        FetchTerminalResult? completed = null;
        lock (_gate)
        {
            if (_early.Remove(fetchId, out var cached))
            {
                completed = cached;
                if (_waiters.Remove(fetchId, out var pending))
                {
                    pending.TrySetResult(cached);
                }
            }
            else
            {
                if (_waiters.Remove(fetchId, out var replaced))
                {
                    replaced.TrySetResult(Failure(fetchId, "Superseded"));
                }

                waiter = new TaskCompletionSource<FetchTerminalResult>(
                    TaskCreationOptions.RunContinuationsAsynchronously);
                _waiters[fetchId] = waiter;
            }
        }

        if (completed is not null)
        {
            return completed;
        }

        var active = waiter!;
        try
        {
            return await active.Task.WaitAsync(timeout, cancellationToken).ConfigureAwait(false);
        }
        catch (TimeoutException)
        {
            return Failure(fetchId, "Timeout");
        }
        finally
        {
            lock (_gate)
            {
                if (_waiters.TryGetValue(fetchId, out var current)
                    && ReferenceEquals(current, active))
                {
                    _waiters.Remove(fetchId);
                }
            }
        }
    }

    public void CompleteReady(string fetchId, string itemId, uint repIndex, string blake3Hex)
    {
        if (string.IsNullOrEmpty(fetchId))
        {
            return;
        }

        Complete(
            fetchId,
            new FetchTerminalResult(true, fetchId, itemId, repIndex, blake3Hex, null));
    }

    public void CompleteFailed(string fetchId, string itemId, uint repIndex, string reason)
    {
        if (string.IsNullOrEmpty(fetchId))
        {
            return;
        }

        var failureReason = string.IsNullOrEmpty(reason) ? "Failed" : reason;
        Complete(fetchId, new FetchTerminalResult(false, fetchId, itemId, repIndex, null, failureReason));
    }

    /// <summary>
    /// Fails every pending waiter with reason <c>Canceled</c> and clears the early
    /// cache; used when the event pump stops.
    /// </summary>
    public void CancelAll()
    {
        KeyValuePair<string, TaskCompletionSource<FetchTerminalResult>>[] pending;
        lock (_gate)
        {
            pending = _waiters.ToArray();
            _waiters.Clear();
            _early.Clear();
            _earlyOrder.Clear();
        }

        foreach (var pair in pending)
        {
            pair.Value.TrySetResult(Failure(pair.Key, "Canceled"));
        }
    }

    private void Complete(string fetchId, FetchTerminalResult result)
    {
        TaskCompletionSource<FetchTerminalResult>? waiter;
        lock (_gate)
        {
            if (!_waiters.Remove(fetchId, out waiter))
            {
                CacheEarlyLocked(fetchId, result);
                return;
            }
        }

        waiter!.TrySetResult(result);
    }

    private void CacheEarlyLocked(string fetchId, FetchTerminalResult result)
    {
        if (_early.ContainsKey(fetchId))
        {
            _early[fetchId] = result;
            return;
        }

        while (_earlyOrder.Count >= EarlyCapacity)
        {
            var oldest = _earlyOrder.Dequeue();
            _early.Remove(oldest);
        }

        _early[fetchId] = result;
        _earlyOrder.Enqueue(fetchId);
    }

    private static FetchTerminalResult Failure(string fetchId, string reason) =>
        new(false, fetchId, string.Empty, 0, null, reason);
}
