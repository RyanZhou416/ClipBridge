namespace ClipBridgeShell_CS.Core.Models;

/// <summary>
/// Shell-level Core lifecycle state (not the Core-internal network/service health).
/// </summary>
public enum CoreState
{
    NotLoaded,
    SetupRequired,
    Locked,
    Loading,
    Ready,
    Degraded,
    ShuttingDown,
}

/// <summary>
/// Projection of the UniFFI <c>CorePhase</c> enum.
/// </summary>
public enum CorePhase
{
    Starting,
    Running,
    Degraded,
    Stopping,
    Stopped,
}

/// <summary>
/// Stable cross-language error code, mapped 1:1 through the UniFFI top-level
/// <c>core_error_code</c> function. Never derived from English error text.
/// </summary>
public enum CoreErrorCode
{
    InvalidArgument,
    ProfileNotFound,
    ProfileAlreadyExists,
    ProfileLocked,
    InvalidCredentials,
    RecoveryKeyRequired,
    KeyStoreFailure,
    DeviceKeyInvalid,
    NotFound,
    NotReady,
    Busy,
    TooLarge,
    PolicyDenied,
    SoftLimitExceeded,
    ShuttingDown,
    CorruptData,
    Io,
    Internal,
    Unsupported,
    InvalidPairTicket,
    VersionIncompatible,
}

/// <summary>
/// Read-only, sanitized Core diagnostics. Never carries keys, passwords, recovery
/// keys, SAS codes, clipboard content, or user file content.
/// </summary>
public sealed record CoreDiagnostics(
    CoreState State,
    string CoreVersion,
    string? ProfileId,
    ulong InstanceId,
    string DataRoot,
    string LogDir,
    CoreErrorCode? LastErrorCode,
    string? LastErrorMessage,
    bool LogStoreAvailable);
