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
    long MaxElapsedMs,
    double LastElapsedMs = 0,
    double P50ElapsedMs = 0,
    double P95ElapsedMs = 0);

/// <summary>
/// Isolates potentially stalling Windows OS/clipboard/codec operations behind
/// explicit time budgets so external lock holders (RDP, Office, screenshot tools)
/// cannot freeze the Shell UI thread.
/// </summary>
public sealed class BoundedOperationRunner
{
    private const int LatencyWindowSize = 64;
    private readonly object _latencyGate = new();
    private readonly double[] _recentLatenciesMs = new double[LatencyWindowSize];
    private int _latencyWriteIndex;
    private int _latencyCount;
    private double _lastElapsedMs;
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

    public BoundedRunnerSnapshot GetSnapshot()
    {
        double last;
        double p50 = 0;
        double p95 = 0;
        lock (_latencyGate)
        {
            last = _lastElapsedMs;
            if (_latencyCount > 0)
            {
                var copy = new double[_latencyCount];
                Array.Copy(_recentLatenciesMs, 0, copy, 0, _latencyCount);
                Array.Sort(copy);
                p50 = PercentileSorted(copy, 0.50);
                p95 = PercentileSorted(copy, 0.95);
            }
        }

        return new BoundedRunnerSnapshot(
            Interlocked.Read(ref _totalCalls),
            Interlocked.Read(ref _timeouts),
            Interlocked.Read(ref _slowCalls),
            Interlocked.Read(ref _failures),
            Interlocked.Read(ref _staleDrops),
            Interlocked.Read(ref _maxElapsedMs),
            Math.Round(last, 2),
            Math.Round(p50, 2),
            Math.Round(p95, 2));
    }

    private void RecordElapsed(TimeSpan elapsed, TimeSpan slowThreshold)
    {
        var exactMs = Math.Max(0.0, elapsed.TotalMilliseconds);
        var ms = Math.Max(0L, (long)Math.Round(exactMs));
        lock (_latencyGate)
        {
            _lastElapsedMs = exactMs;
            _recentLatenciesMs[_latencyWriteIndex] = exactMs;
            _latencyWriteIndex = (_latencyWriteIndex + 1) % LatencyWindowSize;
            if (_latencyCount < LatencyWindowSize)
            {
                _latencyCount++;
            }
        }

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

    private static double PercentileSorted(double[] sorted, double p)
    {
        if (sorted.Length == 0)
        {
            return 0;
        }

        if (sorted.Length == 1)
        {
            return sorted[0];
        }

        var pos = Math.Clamp(p, 0.0, 1.0) * (sorted.Length - 1);
        var lo = (int)Math.Floor(pos);
        var hi = Math.Min(sorted.Length - 1, lo + 1);
        var frac = pos - lo;
        return sorted[lo] + ((sorted[hi] - sorted[lo]) * frac);
    }
}
