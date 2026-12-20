using System.Diagnostics;

namespace ClipBridgeShell_CS.Core.Services;

public readonly record struct OperationBudget(
    TimeSpan WaitBudget,
    TimeSpan SlowThreshold,
    TimeSpan StaleAfter)
{
    public static readonly OperationBudget DefaultClipboardRead = new(
        TimeSpan.FromMilliseconds(250),
        TimeSpan.FromMilliseconds(100),
        TimeSpan.FromSeconds(5));

    public static readonly OperationBudget DefaultClipboardWrite = new(
        TimeSpan.FromMilliseconds(500),
        TimeSpan.FromMilliseconds(200),
        TimeSpan.FromSeconds(10));
}

public sealed record BoundedResult<T>(
    bool Succeeded,
    bool TimedOut,
    T? Value,
    TimeSpan Elapsed,
    string? ErrorType = null);

/// <summary>
/// Lock-free Zero-PII numeric snapshot of bounded operation telemetry.
/// </summary>
public sealed record BoundedRunnerSnapshot(
    long TotalCalls,
    long Timeouts,
    long SlowCalls,
    long Failures,
    long StaleDrops,
    long MaxElapsedMs);

/// <summary>
/// Isolates potentially stalling Windows OS/clipboard/codec operations behind
/// explicit time budgets so external lock holders (RDP, Office, screenshot tools)
/// cannot freeze the Shell UI thread.
/// </summary>
public sealed class BoundedOperationRunner
{
    private long _totalCalls;
    private long _timeouts;
    private long _slowCalls;
    private long _failures;
    private long _staleDrops;
    private long _maxElapsedMs;

    public async Task<BoundedResult<T>> ExecuteAsync<T>(
        Func<CancellationToken, Task<T>> operation,
        OperationBudget budget,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(operation);
        Interlocked.Increment(ref _totalCalls);

        var sw = Stopwatch.StartNew();
        using var linked = CancellationTokenSource.CreateLinkedTokenSource(cancellationToken);
        linked.CancelAfter(budget.WaitBudget);

        try
        {
            var value = await operation(linked.Token).WaitAsync(budget.WaitBudget, cancellationToken)
                .ConfigureAwait(false);
            sw.Stop();
            RecordElapsed(sw.Elapsed, budget.SlowThreshold);
            return new BoundedResult<T>(true, false, value, sw.Elapsed);
        }
        catch (TimeoutException)
        {
            sw.Stop();
            RecordElapsed(sw.Elapsed, budget.SlowThreshold);
            Interlocked.Increment(ref _timeouts);
            return new BoundedResult<T>(false, true, default, sw.Elapsed, nameof(TimeoutException));
        }
        catch (OperationCanceledException) when (!cancellationToken.IsCancellationRequested)
        {
            sw.Stop();
            RecordElapsed(sw.Elapsed, budget.SlowThreshold);
            Interlocked.Increment(ref _timeouts);
            return new BoundedResult<T>(false, true, default, sw.Elapsed, nameof(TimeoutException));
        }
        catch (Exception ex) when (ex is not OperationCanceledException)
        {
            sw.Stop();
            RecordElapsed(sw.Elapsed, budget.SlowThreshold);
            Interlocked.Increment(ref _failures);
            return new BoundedResult<T>(false, false, default, sw.Elapsed, ex.GetType().Name);
        }
    }

    public Task<BoundedResult<T>> ExecuteBlockingAsync<T>(
        Func<T> operation,
        OperationBudget budget,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(operation);
        return ExecuteAsync(_ => Task.Run(operation, CancellationToken.None), budget, cancellationToken);
    }

    public bool IsStale(DateTimeOffset capturedAt, DateTimeOffset now, TimeSpan staleAfter)
    {
        var stale = (now - capturedAt) > staleAfter;
        if (stale)
        {
            Interlocked.Increment(ref _staleDrops);
        }

        return stale;
    }

    public BoundedRunnerSnapshot GetSnapshot() => new(
        Interlocked.Read(ref _totalCalls),
        Interlocked.Read(ref _timeouts),
        Interlocked.Read(ref _slowCalls),
        Interlocked.Read(ref _failures),
        Interlocked.Read(ref _staleDrops),
        Interlocked.Read(ref _maxElapsedMs));

    private void RecordElapsed(TimeSpan elapsed, TimeSpan slowThreshold)
    {
        var ms = Math.Max(0L, (long)elapsed.TotalMilliseconds);
        long current;
        while (ms > (current = Interlocked.Read(ref _maxElapsedMs)))
        {
            if (Interlocked.CompareExchange(ref _maxElapsedMs, ms, current) == current)
            {
                break;
            }
        }

        if (elapsed >= slowThreshold)
        {
            Interlocked.Increment(ref _slowCalls);
        }
    }
}
