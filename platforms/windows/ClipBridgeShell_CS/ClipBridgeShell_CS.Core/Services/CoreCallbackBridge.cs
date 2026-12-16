using ClipBridgeShell_CS.Core.Models;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Adapts the UniFFI callback interfaces to the shell. All host callbacks pass
/// through the shell-side silence gate; no managed exception is ever thrown back
/// into native code (key store failures are converted to typed UniFFI errors).
/// </summary>
internal sealed class CoreCallbackBridge :
    NativeCore.KeyStoreProvider,
    NativeCore.CoreEventSink,
    NativeCore.LogSinkCallback
{
    private readonly object _gate = new();
    private readonly IHostKeyStore _keyStore;

    private Action<CoreEventEnvelope>? _onEvent;
    private Action<LogRecord[]>? _onLogBatch;
    private Action<Exception>? _onCallbackError;
    private int _sealed;
    private int _inFlight;

    public CoreCallbackBridge(
        IHostKeyStore keyStore,
        Action<CoreEventEnvelope>? onEvent,
        Action<LogRecord[]>? onLogBatch,
        Action<Exception>? onCallbackError = null)
    {
        _keyStore = keyStore ?? throw new ArgumentNullException(nameof(keyStore));
        _onEvent = onEvent;
        _onLogBatch = onLogBatch;
        _onCallbackError = onCallbackError;
    }

    public bool IsSealed => Volatile.Read(ref _sealed) != 0;

    /// <summary>
    /// Closes the gate and waits for already in-flight callbacks. After this
    /// method returns, no event, log, or key store callback reaches the host.
    /// </summary>
    public void Seal()
    {
        Volatile.Write(ref _sealed, 1);
        lock (_gate)
        {
            while (_inFlight != 0)
            {
                Monitor.Wait(_gate);
            }

            _onEvent = null;
            _onLogBatch = null;
            _onCallbackError = null;
        }
    }

    public byte[]? LoadDeviceKey(string profileId)
    {
        if (!TryBeginCallback())
        {
            throw new NativeCore.CoreException.ShuttingDown();
        }

        try
        {
            return _keyStore.LoadDeviceKey(profileId);
        }
        catch (NativeCore.CoreException)
        {
            throw;
        }
        catch (Exception error)
        {
            throw new NativeCore.CoreException.KeyStoreFailure(Describe(error));
        }
        finally
        {
            EndCallback();
        }
    }

    public void StoreDeviceKey(string profileId, byte[] key)
    {
        if (!TryBeginCallback())
        {
            throw new NativeCore.CoreException.ShuttingDown();
        }

        try
        {
            if (key is null)
            {
                throw new NativeCore.CoreException.KeyStoreFailure("device key payload is null");
            }

            _keyStore.StoreDeviceKey(profileId, key.ToArray());
        }
        catch (NativeCore.CoreException)
        {
            throw;
        }
        catch (Exception error)
        {
            throw new NativeCore.CoreException.KeyStoreFailure(Describe(error));
        }
        finally
        {
            EndCallback();
        }
    }

    public void DeleteDeviceKey(string profileId)
    {
        if (!TryBeginCallback())
        {
            throw new NativeCore.CoreException.ShuttingDown();
        }

        try
        {
            _keyStore.DeleteDeviceKey(profileId);
        }
        catch (NativeCore.CoreException)
        {
            throw;
        }
        catch (Exception error)
        {
            throw new NativeCore.CoreException.KeyStoreFailure(Describe(error));
        }
        finally
        {
            EndCallback();
        }
    }

    public void OnEvent(NativeCore.CoreEventEnvelope envelope)
    {
        if (!TryBeginCallback())
        {
            return;
        }

        try
        {
            var receiver = _onEvent;
            if (receiver is null)
            {
                return;
            }

            receiver(ToPublic(envelope));
        }
        catch (Exception error)
        {
            ReportCallbackError(error);
        }
        finally
        {
            EndCallback();
        }
    }

    public void OnLogBatch(NativeCore.LogRecord[] records)
    {
        if (!TryBeginCallback())
        {
            return;
        }

        try
        {
            var receiver = _onLogBatch;
            if (receiver is null)
            {
                return;
            }

            var converted = new LogRecord[records.Length];
            for (var index = 0; index < records.Length; index++)
            {
                converted[index] = ToPublic(records[index]);
            }

            receiver(converted);
        }
        catch (Exception error)
        {
            ReportCallbackError(error);
        }
        finally
        {
            EndCallback();
        }
    }

    private bool TryBeginCallback()
    {
        if (Volatile.Read(ref _sealed) != 0)
        {
            return false;
        }

        lock (_gate)
        {
            if (Volatile.Read(ref _sealed) != 0)
            {
                return false;
            }

            _inFlight++;
            return true;
        }
    }

    private void EndCallback()
    {
        lock (_gate)
        {
            _inFlight--;
            if (_inFlight == 0)
            {
                Monitor.PulseAll(_gate);
            }
        }
    }

    private void ReportCallbackError(Exception error)
    {
        try
        {
            _onCallbackError?.Invoke(error);
        }
        catch (Exception)
        {
            // A diagnostic sink failure must never escape a native callback.
        }
    }

    private static string Describe(Exception error) => $"{error.GetType().Name}: {error.Message}";

    private static CoreEventEnvelope ToPublic(NativeCore.CoreEventEnvelope envelope) =>
        new(envelope.Seq, envelope.TsMs, ToPublic(envelope.Event));

    private static CoreEvent ToPublic(NativeCore.CoreEvent coreEvent) => coreEvent switch
    {
        NativeCore.CoreEvent.PhaseChanged phaseChanged => new CoreEvent.PhaseChanged(
            ToPublic(phaseChanged.Phase),
            phaseChanged.Reason),
        NativeCore.CoreEvent.StreamGap streamGap => new CoreEvent.StreamGap(streamGap.DroppedCount),
        _ => throw new InvalidOperationException("Unsupported CoreEvent variant."),
    };

    private static CorePhase ToPublic(NativeCore.CorePhase phase) => phase switch
    {
        NativeCore.CorePhase.Starting => CorePhase.Starting,
        NativeCore.CorePhase.Running => CorePhase.Running,
        NativeCore.CorePhase.Degraded => CorePhase.Degraded,
        NativeCore.CorePhase.Stopping => CorePhase.Stopping,
        NativeCore.CorePhase.Stopped => CorePhase.Stopped,
        _ => CorePhase.Degraded,
    };

    private static LogRecord ToPublic(NativeCore.LogRecord record) => new(
        record.TsMs,
        ToPublic(record.Level),
        ToPublic(record.Source),
        record.Module,
        record.TraceId,
        record.ProfileId,
        record.Message,
        record.FieldsJson);

    private static LogLevel ToPublic(NativeCore.LogLevel level) => level switch
    {
        NativeCore.LogLevel.Trace => LogLevel.Trace,
        NativeCore.LogLevel.Debug => LogLevel.Debug,
        NativeCore.LogLevel.Info => LogLevel.Info,
        NativeCore.LogLevel.Warn => LogLevel.Warn,
        NativeCore.LogLevel.Error => LogLevel.Error,
        _ => LogLevel.Info,
    };

    private static LogSource ToPublic(NativeCore.LogSource source) => source switch
    {
        NativeCore.LogSource.Core => LogSource.Core,
        NativeCore.LogSource.HostILogger => LogSource.HostILogger,
        NativeCore.LogSource.OsLog => LogSource.OsLog,
        NativeCore.LogSource.Bootstrap => LogSource.Bootstrap,
        NativeCore.LogSource.LogStore => LogSource.LogStore,
        _ => LogSource.Core,
    };
}
