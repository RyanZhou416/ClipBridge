using ClipBridgeShell_CS.Core.Models;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Projection between generated UniFFI records/enums and the shell's public,
/// reflection-free models. Error codes always come from the top-level
/// <c>core_error_code</c> function.
/// </summary>
internal static class CoreMapping
{
    public static CoreBridgeException MapError(Exception error)
    {
        if (error is CoreBridgeException bridgeError)
        {
            return bridgeError;
        }

        if (error is NativeCore.CoreException coreError)
        {
            CoreErrorCode code;
            try
            {
                code = ToPublic(NativeCore.CbCoreMethods.CoreErrorCode(coreError));
            }
            catch (Exception)
            {
                code = CoreErrorCode.Internal;
            }

            return new CoreBridgeException(code, coreError.Message);
        }

        return new CoreBridgeException(CoreErrorCode.Internal, error.Message);
    }

    public static NativeCore.CoreAuthMode ToNative(CoreAuthMode auth) => auth switch
    {
        CoreAuthMode.CreateProfile createProfile => new NativeCore.CoreAuthMode.CreateProfile(
            createProfile.AccountPassword,
            createProfile.RecoveryKey),
        CoreAuthMode.Unlock unlock => new NativeCore.CoreAuthMode.Unlock(unlock.AccountPassword),
        CoreAuthMode.RecoverWithKey recover => new NativeCore.CoreAuthMode.RecoverWithKey(
            recover.RecoveryKey,
            recover.NewAccountPassword),
        _ => throw new CoreBridgeException(
            CoreErrorCode.InvalidArgument,
            "Unsupported Core authentication mode."),
    };

    public static CoreProfileSummary ToPublic(NativeCore.ProfileSummary profile) => new(
        profile.ProfileId,
        profile.AccountUid,
        profile.DeviceName,
        profile.CreatedMs,
        profile.LastOpenedMs,
        profile.IsActive);

    public static CoreHealthSnapshot ToPublic(NativeCore.HealthSnapshot health) => new(
        health.CoreVersion,
        ToPublic(health.Phase),
        health.ProfileId,
        health.InstanceId,
        health.UptimeMs,
        health.BlobCacheBytes,
        health.ActiveIngestLeases,
        health.ActiveReadLeases,
        health.ConnectedPeers,
        health.ActiveTransferTasks);

    public static CoreShutdownReport ToPublic(NativeCore.ShutdownReport report) => new(
        report.ElapsedMs,
        ToPublic(report.Phase),
        report.ReleasedLeases,
        report.Clean);

    public static CorePhase ToPublic(NativeCore.CorePhase phase) => phase switch
    {
        NativeCore.CorePhase.Starting => CorePhase.Starting,
        NativeCore.CorePhase.Running => CorePhase.Running,
        NativeCore.CorePhase.Degraded => CorePhase.Degraded,
        NativeCore.CorePhase.Stopping => CorePhase.Stopping,
        NativeCore.CorePhase.Stopped => CorePhase.Stopped,
        _ => CorePhase.Degraded,
    };

    public static CoreErrorCode ToPublic(NativeCore.CoreErrorCode code) => code switch
    {
        NativeCore.CoreErrorCode.InvalidArgument => CoreErrorCode.InvalidArgument,
        NativeCore.CoreErrorCode.ProfileNotFound => CoreErrorCode.ProfileNotFound,
        NativeCore.CoreErrorCode.ProfileAlreadyExists => CoreErrorCode.ProfileAlreadyExists,
        NativeCore.CoreErrorCode.ProfileLocked => CoreErrorCode.ProfileLocked,
        NativeCore.CoreErrorCode.InvalidCredentials => CoreErrorCode.InvalidCredentials,
        NativeCore.CoreErrorCode.RecoveryKeyRequired => CoreErrorCode.RecoveryKeyRequired,
        NativeCore.CoreErrorCode.KeyStoreFailure => CoreErrorCode.KeyStoreFailure,
        NativeCore.CoreErrorCode.DeviceKeyInvalid => CoreErrorCode.DeviceKeyInvalid,
        NativeCore.CoreErrorCode.NotFound => CoreErrorCode.NotFound,
        NativeCore.CoreErrorCode.NotReady => CoreErrorCode.NotReady,
        NativeCore.CoreErrorCode.Busy => CoreErrorCode.Busy,
        NativeCore.CoreErrorCode.TooLarge => CoreErrorCode.TooLarge,
        NativeCore.CoreErrorCode.PolicyDenied => CoreErrorCode.PolicyDenied,
        NativeCore.CoreErrorCode.SoftLimitExceeded => CoreErrorCode.SoftLimitExceeded,
        NativeCore.CoreErrorCode.ShuttingDown => CoreErrorCode.ShuttingDown,
        NativeCore.CoreErrorCode.CorruptData => CoreErrorCode.CorruptData,
        NativeCore.CoreErrorCode.Io => CoreErrorCode.Io,
        NativeCore.CoreErrorCode.Internal => CoreErrorCode.Internal,
        NativeCore.CoreErrorCode.Unsupported => CoreErrorCode.Unsupported,
        NativeCore.CoreErrorCode.InvalidPairTicket => CoreErrorCode.InvalidPairTicket,
        NativeCore.CoreErrorCode.VersionIncompatible => CoreErrorCode.VersionIncompatible,
        _ => CoreErrorCode.Internal,
    };
}
