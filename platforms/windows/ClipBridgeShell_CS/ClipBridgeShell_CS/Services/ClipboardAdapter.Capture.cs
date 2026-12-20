using System.Diagnostics;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;

namespace ClipBridgeShell_CS.Services;

// Listener, debounce, capture and soft-limit dispatch for ClipboardAdapter.
public sealed partial class ClipboardAdapter
{
    private IntPtr OnWindowMessage(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam)
    {
        if (message == Win32ClipboardInterop.WmClipboardUpdate)
        {
            HandleClipboardUpdate();
            return IntPtr.Zero;
        }

        return Win32ClipboardInterop.CallPrevious(_previousWndProc, hwnd, message, wParam, lParam);
    }

    private void HandleClipboardUpdate()
    {
        if (Volatile.Read(ref _started) == 0) return;
        var sequence = Win32ClipboardInterop.SequenceNumber();
        if (sequence == 0) return;
        ReleaseHoldForForeignChange(sequence);
        if (sequence == _lastSeenSequence) return;
        _lastSeenSequence = sequence;
        if (_host.State != CoreState.Ready || !_policyStore.CaptureEnabled) return;
        if (_echoGuard.ShouldSuppress(sequence, null))
        {
            Interlocked.Increment(ref _echoSuppressed);
            return;
        }
        ScheduleCapture();
    }

    private void ScheduleCapture()
    {
        if (Interlocked.Exchange(ref _captureScheduled, 1) != 0) return;
        _ = Task.Run(async () =>
        {
            try
            {
                await Task.Delay(CaptureDebounceMs).ConfigureAwait(false);
                Interlocked.Exchange(ref _captureScheduled, 0);
                if (Volatile.Read(ref _started) != 0) await CaptureLatestAsync().ConfigureAwait(false);
            }
            catch (Exception)
            {
                Interlocked.Exchange(ref _captureScheduled, 0);
            }
        });
    }

    private async Task CaptureLatestAsync()
    {
        await _captureGate.WaitAsync().ConfigureAwait(false);
        try
        {
            if (Volatile.Read(ref _started) == 0
                || _host.State != CoreState.Ready
                || !_policyStore.CaptureEnabled)
            {
                return;
            }

            var sequence = Win32ClipboardInterop.SequenceNumber();
            if (sequence == 0 || sequence == _lastProcessedSequence) return;
            if (_echoGuard.ShouldSuppress(sequence, null))
            {
                Interlocked.Increment(ref _echoSuppressed);
                return;
            }
            _lastProcessedSequence = sequence;
            var readResult = await _boundedRunner.ExecuteBlockingAsync(
                () => _reader.Read(_ownerHwnd),
                OperationBudget.DefaultClipboardRead).ConfigureAwait(false);
            if (!readResult.Succeeded || readResult.Value is not { Opened: true } outcome) return;
            if (outcome.PrivacyMarker)
            {
                var dropped = Interlocked.Increment(ref _privacyDropped);
                Debug.WriteLine($"ClipboardAdapter: privacy marker hit; dropped change #{dropped}.");
                return;
            }

            if (outcome.Snapshot is not { } snapshot) return;
            var result = await _ingestion.IngestSnapshotAsync(snapshot, acknowledgeOverSoft: false)
                .ConfigureAwait(false);
            Interlocked.Increment(ref _capturesSucceeded);
            HandleIngestResult(result);
        }
        catch (OperationCanceledException)
        {
            // Cancellation is a normal shutdown path.
        }
        catch (Exception error)
        {
            Debug.WriteLine($"ClipboardAdapter: capture skipped ({error.GetType().Name}).");
        }
        finally
        {
            _captureGate.Release();
        }
    }

    private void HandleIngestResult(IngestSnapshotResult result)
    {
        if (result.PendingSoftLimit is { } pending)
        {
            lock (_pendingSoftLimits) _pendingSoftLimits.Add(pending);
            try
            {
                SoftLimitPending?.Invoke(this, pending);
            }
            catch (Exception)
            {
                // UI subscribers must not break clipboard capture.
            }

            return;
        }

        if (result.Outcome is null && result.DeniedCode is { } code)
        {
            Debug.WriteLine($"ClipboardAdapter: ingest denied ({code}).");
        }
    }

    private void CancelPendingSoftLimits()
    {
        PendingSoftLimitIngest[] pending;
        lock (_pendingSoftLimits)
        {
            pending = _pendingSoftLimits.ToArray();
            _pendingSoftLimits.Clear();
        }

        foreach (var item in pending)
        {
            try
            {
                _ingestion.CancelPendingSoftLimit(item);
            }
            catch (Exception)
            {
                // Shutdown must remain best effort.
            }
        }
    }
}
