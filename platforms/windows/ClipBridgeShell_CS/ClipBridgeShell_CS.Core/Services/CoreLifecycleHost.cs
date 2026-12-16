using ClipBridgeShell_CS.Core.Models;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Owns the single live Core instance: lifecycle serialization, state machine,
/// diagnostics, and typed error mapping. Only lifecycle operations are
/// serialized; <see cref="GetHealthSnapshot"/> is lock-free.
/// </summary>
public sealed class CoreLifecycleHost : IDisposable
{
    private static long _nextInstanceId;

    private readonly SemaphoreSlim _lifecycleGate = new(1, 1);
    private readonly string _dataRoot;
    private readonly string _logDir;
    private readonly IHostKeyStore _keyStore;
    private readonly Action<CoreEventEnvelope>? _onEvent;
    private readonly Action<LogRecord[]>? _onLogBatch;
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
        IHostKeyStore keyStore,
        Action<CoreEventEnvelope>? onEvent = null,
        Action<LogRecord[]>? onLogBatch = null,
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
                errorCode < 0 ? null : (CoreErrorCode)errorCode,
                Volatile.Read(ref _lastErrorMessage),
                _logStoreAvailable?.Invoke() ?? false);
        }
    }

    /// <summary>
    /// Top-level <c>list_profiles</c>; also refreshes SetupRequired/Locked when no
    /// Core instance is loaded.
    /// </summary>
    public IReadOnlyList<CoreProfileSummary> ListProfiles()
    {
        ThrowIfDisposed();
        try
        {
            var nativeProfiles = NativeCore.CbCoreMethods.ListProfiles(_dataRoot);
            var profiles = new CoreProfileSummary[nativeProfiles.Length];
            for (var index = 0; index < nativeProfiles.Length; index++)
            {
                profiles[index] = CoreMapping.ToPublic(nativeProfiles[index]);
            }

            if (Volatile.Read(ref _client) is null
                && State is (CoreState.NotLoaded or CoreState.SetupRequired or CoreState.Locked))
            {
                SetState(profiles.Length == 0 ? CoreState.SetupRequired : CoreState.Locked);
            }

            return profiles;
        }
        catch (Exception error)
        {
            var mapped = CoreMapping.MapError(error);
            RecordError(mapped);
            if (Volatile.Read(ref _client) is null)
            {
                SetState(CoreState.Degraded);
            }

            throw mapped;
        }
    }

    /// <summary>
    /// Creates the Core instance for the requested Profile. Lifecycle operations are
    /// serialized; health snapshots and data plane calls are not.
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
                throw new CoreBridgeException(CoreErrorCode.ShuttingDown, "Core is shutting down.");
            }

            if (Volatile.Read(ref _client) is not null
                || State is (CoreState.Loading or CoreState.Ready))
            {
                throw new CoreBridgeException(
                    CoreErrorCode.InvalidArgument,
                    "Core is already initialized.");
            }

            SetState(CoreState.Loading);
            var instanceId = NextInstanceId();
            var bridge = new CoreCallbackBridge(_keyStore, _onEvent, _onLogBatch);
            try
            {
                var config = new NativeCore.CoreConfig(
                    instanceId,
                    _dataRoot,
                    request.ProfileId,
                    request.DeviceName,
                    request.AccountUid,
                    CoreMapping.ToNative(request.Auth));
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
                var mapped = CoreMapping.MapError(error);
                RecordError(mapped);
                SetState(CoreState.Degraded);
                throw mapped;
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
    public CoreHealthSnapshot GetHealthSnapshot()
    {
        ThrowIfDisposed();
        var client = Volatile.Read(ref _client);
        if (client is null)
        {
            throw new CoreBridgeException(CoreErrorCode.NotReady, "Core is not initialized.");
        }

        try
        {
            var health = client.HealthSnapshot();
            Volatile.Write(ref _coreVersion.Value, health.CoreVersion);
            return CoreMapping.ToPublic(health);
        }
        catch (Exception error)
        {
            var mapped = CoreMapping.MapError(error);
            RecordError(mapped);
            throw mapped;
        }
    }

    /// <summary>
    /// Shuts down the Core instance. Order is fixed: <c>CoreClient.Shutdown()</c>
    /// (physical callback silence) -> <c>CallbackBridge.Seal()</c> -> release client.
    /// </summary>
    public async Task<CoreShutdownReport?> ShutdownAsync(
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
                SetState(CoreState.NotLoaded);
                return null;
            }

            SetState(CoreState.ShuttingDown);
            CoreShutdownReport? report = null;
            CoreBridgeException? failure = null;
            try
            {
                report = CoreMapping.ToPublic(client.Shutdown());
            }
            catch (Exception error)
            {
                failure = CoreMapping.MapError(error);
            }
            finally
            {
                bridge?.Seal();
                client.Dispose();
                Volatile.Write(ref _instanceId, 0);
                Volatile.Write(ref _profileId, null);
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
    /// Top-level <c>delete_profile</c>. The cached key store adapter is released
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
                throw new CoreBridgeException(
                    CoreErrorCode.Busy,
                    "Stop the running Core before deleting its profile.");
            }

            var bridge = new CoreCallbackBridge(_keyStore, null, null);
            try
            {
                NativeCore.CbCoreMethods.DeleteProfile(_dataRoot, profileId, bridge);
            }
            catch (Exception error)
            {
                var mapped = CoreMapping.MapError(error);
                bridge.Seal();
                RecordError(mapped);
                SetState(CoreState.Degraded);
                throw mapped;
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
                var mapped = CoreMapping.MapError(error);
                RecordError(mapped);
                SetState(CoreState.Degraded);
                throw mapped;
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

    private void RecordError(CoreBridgeException error)
    {
        Volatile.Write(ref _lastErrorCode, (int)error.Code);
        Volatile.Write(ref _lastErrorMessage, error.Message);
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
