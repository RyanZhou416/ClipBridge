using ClipBridgeShell_CS.Core.Models;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Owns the single live Core instance: lifecycle serialization, state machine, and
/// diagnostics. All Core DTOs, enums, events and errors are the generated public
/// UniFFI types; the only projection is the top-level <c>core_error_code</c> call
/// (variant 1:1, no string parsing) used to fill <see cref="CoreDiagnostics"/>.
/// Only lifecycle operations are serialized; <see cref="GetHealthSnapshot"/> and
/// <see cref="TriggerGcAsync"/> never take the lifecycle lock.
/// </summary>
public sealed partial class CoreLifecycleHost : IDisposable
{
    private static long _nextInstanceId;

    private readonly SemaphoreSlim _lifecycleGate = new(1, 1);
    private readonly string _dataRoot;
    private readonly string _logDir;
    private readonly NativeCore.KeyStoreProvider _keyStore;
    private readonly Action<NativeCore.CoreEventEnvelope>? _onEvent;
    private readonly Action<NativeCore.LogRecord[]>? _onLogBatch;
    private readonly Func<bool>? _logStoreAvailable;

    private NativeCore.CoreClient? _client;
    private CoreCallbackBridge? _callbackBridge;
    private int _state = (int)CoreState.NotLoaded;
    private ulong _instanceId;
    private string? _profileId;
    private readonly CoreVersionHolder _coreVersion = new();
    private int _lastErrorCode = -1;
    private string? _lastErrorMessage;
    private int _disposed;

    public CoreLifecycleHost(
        string dataRoot,
        string logDir,
        NativeCore.KeyStoreProvider keyStore,
        Action<NativeCore.CoreEventEnvelope>? onEvent = null,
        Action<NativeCore.LogRecord[]>? onLogBatch = null,
        Func<bool>? logStoreAvailable = null)
    {
        _dataRoot = NormalizeDirectory(dataRoot, nameof(dataRoot));
        _logDir = NormalizeDirectory(logDir, nameof(logDir));
        _keyStore = keyStore ?? throw new ArgumentNullException(nameof(keyStore));
        _onEvent = onEvent;
        _onLogBatch = onLogBatch;
        _logStoreAvailable = logStoreAvailable;
    }

    public event Action<CoreState>? StateChanged;

    public event Action<CoreDiagnostics>? DiagnosticsChanged;

    public CoreState State => (CoreState)Volatile.Read(ref _state);

    public ulong InstanceId => Volatile.Read(ref _instanceId);

    public string? ProfileId => Volatile.Read(ref _profileId);

    public CoreDiagnostics Diagnostics
    {
        get
        {
            var errorCode = Volatile.Read(ref _lastErrorCode);
            return new CoreDiagnostics(
                State,
                Volatile.Read(ref _coreVersion.Value) ?? string.Empty,
                Volatile.Read(ref _profileId),
                Volatile.Read(ref _instanceId),
                _dataRoot,
                _logDir,
                errorCode < 0 ? null : (NativeCore.CoreErrorCode)errorCode,
                Volatile.Read(ref _lastErrorMessage),
                _logStoreAvailable?.Invoke() ?? false,
                Volatile.Read(ref _endpointId));
        }
    }

    /// <summary>
    /// Top-level <c>list_profiles</c>; also refreshes SetupRequired/Locked when no
    /// Core instance is loaded. Returns the generated <c>ProfileSummary</c> records.
    /// </summary>
    public NativeCore.ProfileSummary[] ListProfiles()
    {
        ThrowIfDisposed();
        try
        {
            var profiles = NativeCore.CbCoreMethods.ListProfiles(_dataRoot);
            if (Volatile.Read(ref _client) is null
                && State is (CoreState.NotLoaded or CoreState.SetupRequired or CoreState.Locked))
            {
                SetState(profiles.Length == 0 ? CoreState.SetupRequired : CoreState.Locked);
            }

            return profiles;
        }
        catch (Exception error)
        {
            RecordError(error);
            if (Volatile.Read(ref _client) is null)
            {
                SetState(CoreState.Degraded);
            }

            throw;
        }
    }

    /// <summary>
    /// Creates the Core instance for the requested Profile. Lifecycle operations are
    /// serialized; health snapshots, GC and data plane calls are not. The instance id
    /// and data root of <c>CoreConfig</c> are owned by this host.
    /// </summary>
    public async Task InitializeAsync(
        CoreProfileOpenRequest request,
        CancellationToken cancellationToken = default)
    {
        ArgumentNullException.ThrowIfNull(request);
        ThrowIfDisposed();
        await _lifecycleGate.WaitAsync(cancellationToken).ConfigureAwait(false);
        try
        {
            ThrowIfDisposed();
            if (State == CoreState.ShuttingDown)
            {
                throw new NativeCore.CoreException.ShuttingDown();
            }

            if (Volatile.Read(ref _client) is not null
                || State is (CoreState.Loading or CoreState.Ready))
            {
                throw new NativeCore.CoreException.Busy("Core is already initialized.");
            }

            SetState(CoreState.Loading);
            var instanceId = NextInstanceId();
            var bridge = new CoreCallbackBridge(_keyStore, DispatchCoreEvent, _onLogBatch);
            try
            {
                var config = new NativeCore.CoreConfig(
                    instanceId,
                    _dataRoot,
                    request.ProfileId,
                    request.DeviceName,
                    request.AccountUid,
                    request.Auth);
                NativeCore.CoreClient client;
                try
                {
                    client = new NativeCore.CoreClient(config, bridge, bridge, bridge);
                }
                catch
                {
                    bridge.Seal();
                    throw;
                }

                try
                {
                    var health = client.HealthSnapshot();
                    Volatile.Write(ref _instanceId, instanceId);
                    Volatile.Write(ref _profileId, request.ProfileId);
                    Volatile.Write(ref _coreVersion.Value, health.CoreVersion);
                    Volatile.Write(ref _endpointId, client.EndpointId());
                    ClearError();
                    Interlocked.Exchange(ref _callbackBridge, bridge);
                    Interlocked.Exchange(ref _client, client);
                    SetState(CoreState.Ready);
                }
                catch
                {
                    ReleaseClient(client, bridge);
                    throw;
                }
            }
            catch (Exception error)
            {
                bridge.Seal();
                RecordError(error);
                SetState(GateStateFor(error, request.Auth) ?? CoreState.Degraded);
                throw;
            }
        }
        finally
        {
            _lifecycleGate.Release();
        }
    }

    /// <summary>
    /// Lock-free <c>health_snapshot</c> read. Never takes the lifecycle lock.
    /// </summary>
    public NativeCore.HealthSnapshot GetHealthSnapshot()
    {
        ThrowIfDisposed();
        var client = Volatile.Read(ref _client);
        if (client is null)
        {
            throw new NativeCore.CoreException.NotReady("Core is not initialized.");
        }

        try
        {
            var health = client.HealthSnapshot();
            Volatile.Write(ref _coreVersion.Value, health.CoreVersion);
            return health;
        }
        catch (Exception error)
        {
            RecordError(error);
            throw;
        }
    }

    /// <summary>
    /// Runs the UniFFI <c>async fn trigger_gc</c> against the live client. This never
    /// takes the lifecycle lock, so concurrent maintenance calls are allowed; a real
    /// shutdown race is reported by Core through the async bridge as
    /// <c>CoreException.ShuttingDown</c>. When no client is live
    /// (never initialized or after <see cref="ShutdownAsync"/>) the call fails with the
    /// same typed UniFFI error, so callers only handle one error shape.
    /// </summary>
    public async Task<NativeCore.GcReport> TriggerGcAsync(NativeCore.GcScope scope)
    {
        ThrowIfDisposed();
        try
        {
            var client = Volatile.Read(ref _client);
            if (client is null)
            {
                throw new NativeCore.CoreException.ShuttingDown();
            }

            return await client.TriggerGc(scope).ConfigureAwait(false);
        }
        catch (Exception error)
        {
            RecordError(error);
            throw;
        }
    }

    /// <summary>
    /// Shuts down the Core instance. Order is fixed: <c>CoreClient.Shutdown()</c>
    /// (physical callback silence) -> <c>CallbackBridge.Seal()</c> -> release client.
    /// </summary>
    public async Task<NativeCore.ShutdownReport?> ShutdownAsync(
        CancellationToken cancellationToken = default)
    {
        ThrowIfDisposed();
        await _lifecycleGate.WaitAsync(cancellationToken).ConfigureAwait(false);
        try
        {
            var client = Interlocked.Exchange(ref _client, null);
            var bridge = Interlocked.Exchange(ref _callbackBridge, null);
            if (client is null)
            {
                bridge?.Seal();
                Volatile.Write(ref _endpointId, null);
                SetState(CoreState.NotLoaded);
                return null;
            }

            SetState(CoreState.ShuttingDown);
            NativeCore.ShutdownReport? report = null;
            Exception? failure = null;
            try
            {
                report = client.Shutdown();
            }
            catch (Exception error)
            {
                failure = error;
            }
            finally
            {
                bridge?.Seal();
                client.Dispose();
                Volatile.Write(ref _instanceId, 0);
                Volatile.Write(ref _profileId, null);
                Volatile.Write(ref _endpointId, null);
            }

            if (failure is not null)
            {
                RecordError(failure);
                SetState(CoreState.Degraded);
                throw failure;
            }

            ClearError();
            SetState(CoreState.NotLoaded);
            return report;
        }
        finally
        {
            _lifecycleGate.Release();
        }
    }

    /// <summary>
    /// Top-level <c>delete_profile</c>. The one-shot key store adapter is released
    /// immediately after the call.
    /// </summary>
    public async Task DeleteProfileAsync(
        string profileId,
        CancellationToken cancellationToken = default)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(profileId);
        ThrowIfDisposed();
        await _lifecycleGate.WaitAsync(cancellationToken).ConfigureAwait(false);
        try
        {
            ThrowIfDisposed();
            if (Volatile.Read(ref _client) is not null)
            {
                throw new NativeCore.CoreException.Busy(
                    "Stop the running Core before deleting its profile.");
            }

            var bridge = new CoreCallbackBridge(_keyStore, null, null);
            try
            {
                NativeCore.CbCoreMethods.DeleteProfile(_dataRoot, profileId, bridge);
            }
            catch (Exception error)
            {
                bridge.Seal();
                RecordError(error);
                SetState(CoreState.Degraded);
                throw;
            }

            bridge.Seal();
            ClearError();
            try
            {
                var remaining = NativeCore.CbCoreMethods.ListProfiles(_dataRoot).Length;
                SetState(remaining == 0 ? CoreState.SetupRequired : CoreState.Locked);
            }
            catch (Exception error)
            {
                RecordError(error);
                SetState(CoreState.Degraded);
                throw;
            }
        }
        finally
        {
            _lifecycleGate.Release();
        }
    }

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0)
        {
            return;
        }

        _lifecycleGate.Wait();
        try
        {
            var client = Interlocked.Exchange(ref _client, null);
            var bridge = Interlocked.Exchange(ref _callbackBridge, null);
            if (client is not null)
            {
                try
                {
                    client.Shutdown();
                }
                catch (Exception)
                {
                    // Dispose is the last chance to release native resources.
                }

                bridge?.Seal();
                client.Dispose();
                Volatile.Write(ref _instanceId, 0);
                Volatile.Write(ref _profileId, null);
                Volatile.Write(ref _endpointId, null);
                SetState(CoreState.NotLoaded);
            }
            else
            {
                bridge?.Seal();
            }
        }
        finally
        {
            _lifecycleGate.Release();
            _lifecycleGate.Dispose();
            GC.SuppressFinalize(this);
        }
    }

    private static ulong NextInstanceId() => (ulong)Interlocked.Increment(ref _nextInstanceId);

    private static string NormalizeDirectory(string path, string parameterName)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(path, parameterName);
        if (!Path.IsPathFullyQualified(path))
        {
            throw new ArgumentException("Path must be absolute.", parameterName);
        }

        return Path.TrimEndingDirectorySeparator(Path.GetFullPath(path));
    }

    private static void ReleaseClient(NativeCore.CoreClient client, CoreCallbackBridge bridge)
    {
        try
        {
            client.Shutdown();
        }
        catch (Exception)
        {
            // The original failure is reported by the caller.
        }

        bridge.Seal();
        client.Dispose();
    }

    private void ThrowIfDisposed() =>
        ObjectDisposedException.ThrowIf(Volatile.Read(ref _disposed) != 0, this);

    /// <summary>
    /// Records the UniFFI error projection of the failure. The thrown exception is
    /// always the original UniFFI exception; this method only fills diagnostics.
    /// </summary>
    private void RecordError(Exception error)
    {
        var code = error is NativeCore.CoreException coreError
            ? ProjectErrorCode(coreError)
            : NativeCore.CoreErrorCode.Internal;
        Volatile.Write(ref _lastErrorCode, (int)code);
        Volatile.Write(ref _lastErrorMessage, error.Message);
    }

    private static NativeCore.CoreErrorCode ProjectErrorCode(NativeCore.CoreException error)
    {
        try
        {
            return NativeCore.CbCoreMethods.CoreErrorCode(error);
        }
        catch (Exception)
        {
            return NativeCore.CoreErrorCode.Internal;
        }
    }

    private void ClearError()
    {
        Volatile.Write(ref _lastErrorCode, -1);
        Volatile.Write(ref _lastErrorMessage, null);
    }

    private void SetState(CoreState state)
    {
        var previous = (CoreState)Interlocked.Exchange(ref _state, (int)state);
        if (previous != state)
        {
            try
            {
                StateChanged?.Invoke(state);
            }
            catch (Exception)
            {
                // Subscriber failures must not break lifecycle transitions.
            }
        }

        try
        {
            DiagnosticsChanged?.Invoke(Diagnostics);
        }
        catch (Exception)
        {
            // Subscriber failures must not break lifecycle transitions.
        }
    }

    private sealed class CoreVersionHolder
    {
        public string Value = string.Empty;
    }
}
