using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Adapts the UniFFI callback interfaces to the shell. The host key store is itself
/// the generated <c>KeyStoreProvider</c>; this bridge only adds the
/// silence gate. All host callbacks pass through that gate; no managed exception is
/// ever thrown back into native code (key store failures are converted to typed
/// UniFFI errors). Events and log records are forwarded as the generated public types.
/// </summary>
internal sealed class CoreCallbackBridge :
    NativeCore.KeyStoreProvider,
    NativeCore.CoreEventSink,
    NativeCore.LogSinkCallback
{
    private readonly object _gate = new();
    private readonly NativeCore.KeyStoreProvider _keyStore;

    private Action<NativeCore.CoreEventEnvelope>? _onEvent;
    private Action<NativeCore.LogRecord[]>? _onLogBatch;
    private Action<Exception>? _onCallbackError;
    private int _sealed;
    private int _inFlight;

    public CoreCallbackBridge(
        NativeCore.KeyStoreProvider keyStore,
        Action<NativeCore.CoreEventEnvelope>? onEvent,
        Action<NativeCore.LogRecord[]>? onLogBatch,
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

            receiver(envelope);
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

            receiver(records);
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
}
