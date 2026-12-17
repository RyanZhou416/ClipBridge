using System.Diagnostics;

using ClipBridgeShell_CS.Core.Services;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Services;

// Managed write transactions, echo registration and ExportLease holds.
public sealed partial class ClipboardAdapter
{
    private uint TryWritePreparedTransaction(PreparedClipboardPayload payload)
    {
        var owner = _ownerHwnd;
        if (owner == IntPtr.Zero || !Win32ClipboardInterop.Open(owner)) return 0;
        try
        {
            using (_echoGuard.BeginManagedWrite(contentFingerprint: null, internalOnly: false))
            {
                if (!Win32ClipboardInterop.Empty()) return 0;
                if (!ClipboardPayloadWriter.Write(payload, _reader.PngFormat, _reader.HtmlFormat))
                {
                    _ = Win32ClipboardInterop.Empty();
                    return 0;
                }

                return RecordManagedWrite();
            }
        }
        finally
        {
            Win32ClipboardInterop.Close();
        }
    }

    private uint TryWriteInternalTransaction(string text)
    {
        var owner = _ownerHwnd;
        if (owner == IntPtr.Zero || !Win32ClipboardInterop.Open(owner)) return 0;
        try
        {
            using (_echoGuard.BeginManagedWrite(contentFingerprint: null, internalOnly: true))
            {
                if (!Win32ClipboardInterop.Empty()) return 0;
                if (!Win32ClipboardInterop.WriteUnicodeText(text))
                {
                    _ = Win32ClipboardInterop.Empty();
                    return 0;
                }

                return RecordManagedWrite();
            }
        }
        finally
        {
            Win32ClipboardInterop.Close();
        }
    }

    private uint RecordManagedWrite()
    {
        var sequence = Win32ClipboardInterop.SequenceNumber();
        if (sequence != 0)
        {
            _echoGuard.RecordWriteSequence(sequence, null);
            Volatile.Write(ref _lastManagedWriteSequence, sequence);
        }

        return sequence;
    }

    private static (bool Success, uint Sequence) WriteWithRetry(Func<uint> attempt, CancellationToken ct)
    {
        var deadline = Environment.TickCount64 + WriteRetryBudgetMs;
        var delayMs = 20;
        while (true)
        {
            ct.ThrowIfCancellationRequested();
            var sequence = attempt();
            if (sequence != 0) return (true, sequence);
            if (Environment.TickCount64 >= deadline) return (false, 0);
            Thread.Sleep(delayMs);
            delayMs = Math.Min(delayMs * 2, 200);
        }
    }

    private void OnManagedWriteSucceeded(PreparedClipboardPayload payload, uint sequence)
    {
        ExportHold? previous;
        if (payload.ExportLease is not null)
        {
            var hold = new ExportHold(payload.ExportLease.ExportId, sequence);
            lock (_holdGate)
            {
                previous = _activeExportHold;
                _activeExportHold = hold;
            }
        }
        else
        {
            lock (_holdGate)
            {
                previous = _activeExportHold;
                _activeExportHold = null;
            }
        }

        if (previous is not null) ReleaseExportSafe(previous.ExportId);
    }

    private void OnInternalWriteSucceeded()
    {
        ExportHold? previous;
        lock (_holdGate)
        {
            previous = _activeExportHold;
            _activeExportHold = null;
        }

        if (previous is not null) ReleaseExportSafe(previous.ExportId);
    }

    private void ReleaseHoldForForeignChange(uint sequence)
    {
        if (_activeExportHold is not { } hold) return;
        if (hold.Sequence == sequence || sequence == Volatile.Read(ref _lastManagedWriteSequence)) return;
        if (_echoGuard.ShouldSuppress(sequence, null)) return;
        lock (_holdGate)
        {
            if (!ReferenceEquals(_activeExportHold, hold)) return;
            _activeExportHold = null;
        }

        ReleaseExportSafe(hold.ExportId);
    }

    private void ReleaseExportHold()
    {
        ExportHold? hold;
        lock (_holdGate)
        {
            hold = _activeExportHold;
            _activeExportHold = null;
        }

        if (hold is not null) ReleaseExportSafe(hold.ExportId);
    }

    private void ReleaseExportLease(NativeCore.ExportLease? lease)
    {
        if (lease is not null) ReleaseExportSafe(lease.ExportId);
    }

    private void ReleaseExportSafe(string exportId)
    {
        try
        {
            _host.ReleaseExport(exportId);
        }
        catch (Exception error)
        {
            Debug.WriteLine($"ClipboardAdapter: release export failed ({error.GetType().Name}).");
        }
    }
}
