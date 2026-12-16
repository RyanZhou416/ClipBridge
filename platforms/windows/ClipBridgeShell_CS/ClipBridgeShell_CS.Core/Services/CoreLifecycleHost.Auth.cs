using ClipBridgeShell_CS.Core.Models;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Services;

// M5.1 identity gate, policy and password surface. Kept in a separate partial
// file so CoreLifecycleHost.cs stays within the single-file line budget.
public sealed partial class CoreLifecycleHost
{
    private string? _endpointId;

    /// <summary>
    /// 64-character lowercase hex EndpointId of the live Profile; null when no Core
    /// is running. This is public identity, never the DeviceKey.
    /// </summary>
    public string? EndpointId => Volatile.Read(ref _endpointId);

    /// <summary>
    /// 160-bit recovery key in its one-time display form. Callers must show it once
    /// and must never persist or log it.
    /// </summary>
    public static string GenerateRecoveryKey() => NativeCore.CbCoreMethods.GenerateRecoveryKey();

    /// <summary>Lock-free <c>get_policy</c> against the live Core.</summary>
    public NativeCore.ProfilePolicy GetPolicy() => Forward(client => client.GetPolicy());

    /// <summary>Lock-free <c>update_policy</c>; Core validates and persists the patch.</summary>
    public Task<NativeCore.ProfilePolicy> UpdatePolicyAsync(NativeCore.PolicyPatch patch) =>
        ForwardAsync(client => client.UpdatePolicy(patch));

    /// <summary>Lock-free <c>rotate_account_password</c> against the live Core.</summary>
    public Task<NativeCore.RotatePasswordOutcome> RotateAccountPasswordAsync(
        NativeCore.RotatePasswordRequest request) =>
        ForwardAsync(client => client.RotateAccountPassword(request));

    /// <summary>
    /// Enters a normal identity gate state (SetupRequired/Locked) while no Core is
    /// running. Gate states are never reported as <see cref="CoreState.Degraded"/>.
    /// </summary>
    public void TransitionToAuthGate(CoreState state, string? message = null)
    {
        ThrowIfDisposed();
        if (state is not (CoreState.SetupRequired or CoreState.Locked))
        {
            throw new ArgumentOutOfRangeException(
                nameof(state),
                "Only SetupRequired or Locked are auth gate states.");
        }

        if (Volatile.Read(ref _client) is not null
            || State is CoreState.Loading or CoreState.ShuttingDown)
        {
            throw new InvalidOperationException("An active Core cannot enter an auth gate state.");
        }

        if (message is not null)
        {
            Volatile.Write(ref _lastErrorMessage, message);
        }

        SetState(state);
    }

    private NativeCore.CoreClient RequireClient()
    {
        ThrowIfDisposed();
        return Volatile.Read(ref _client)
            ?? throw new NativeCore.CoreException.NotReady("Core is not initialized.");
    }

    private T Forward<T>(Func<NativeCore.CoreClient, T> call)
    {
        try
        {
            return call(RequireClient());
        }
        catch (Exception error)
        {
            RecordError(error);
            throw;
        }
    }

    private async Task<T> ForwardAsync<T>(Func<NativeCore.CoreClient, Task<T>> call)
    {
        try
        {
            return await call(RequireClient()).ConfigureAwait(false);
        }
        catch (Exception error)
        {
            RecordError(error);
            throw;
        }
    }

    /// <summary>
    /// Maps correctable user-input failures back to the matching normal gate so a
    /// weak password or a typo never masquerades as an unrecoverable Degraded state.
    /// </summary>
    private static CoreState? GateStateFor(Exception error, NativeCore.CoreAuthMode auth)
    {
        if (error is not NativeCore.CoreException coreError)
        {
            return null;
        }

        return ProjectErrorCode(coreError) switch
        {
            NativeCore.CoreErrorCode.InvalidCredentials
                or NativeCore.CoreErrorCode.WeakPassword
                or NativeCore.CoreErrorCode.RecoveryKeyRequired
                or NativeCore.CoreErrorCode.RecoveryKeyInvalid
                or NativeCore.CoreErrorCode.ProfileAlreadyExists
                or NativeCore.CoreErrorCode.ProfileNotFound
                => auth is NativeCore.CoreAuthMode.CreateProfile
                    ? CoreState.SetupRequired
                    : CoreState.Locked,
            _ => null,
        };
    }
}
