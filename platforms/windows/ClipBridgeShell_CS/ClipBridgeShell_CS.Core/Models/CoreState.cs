using NativeCore = global::ClipBridge.Native.Core;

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
/// Read-only, sanitized Core diagnostics. Never carries keys, passwords, recovery
/// keys, SAS codes, clipboard content, or user file content. <see cref="LastErrorCode"/>
/// is the UniFFI <c>CoreErrorCode</c> projected by the top-level <c>core_error_code</c>
/// function; it is never derived from English error text.
/// </summary>
public sealed record CoreDiagnostics(
    CoreState State,
    string CoreVersion,
    string? ProfileId,
    ulong InstanceId,
    string DataRoot,
    string LogDir,
    NativeCore.CoreErrorCode? LastErrorCode,
    string? LastErrorMessage,
    bool LogStoreAvailable,
    string? EndpointId);

/// <summary>
/// Host-owned request to open a Profile. The Core DTOs are consumed directly from
/// <c>ClipBridge.Native.Core</c>; only <c>CoreConfig.InstanceId</c> and
/// <c>CoreConfig.DataRoot</c> are owned by <c>CoreLifecycleHost</c>, so they are
/// not part of the request.
/// </summary>
public sealed record CoreProfileOpenRequest(
    string ProfileId,
    string DeviceName,
    string AccountUid,
    NativeCore.CoreAuthMode Auth);
