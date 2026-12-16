namespace ClipBridgeShell_CS.Core.Models;

/// <summary>
/// Host-side OS key store abstraction. The real Windows DPAPI / Credential Manager
/// implementation is introduced in M5.1; tests inject an in-memory implementation.
/// </summary>
public interface IHostKeyStore
{
    byte[]? LoadDeviceKey(string profileId);

    void StoreDeviceKey(string profileId, byte[] key);

    void DeleteDeviceKey(string profileId);
}

/// <summary>
/// Typed error surfaced by the Core bridge. <see cref="Code"/> comes from the UniFFI
/// <c>core_error_code</c> projection, never from parsing an English message.
/// </summary>
public sealed class CoreBridgeException : Exception
{
    public CoreBridgeException(CoreErrorCode code, string message)
        : base(message)
    {
        Code = code;
    }

    public CoreErrorCode Code
    {
        get;
    }
}

/// <summary>
/// Authentication mode for opening a Core instance.
/// </summary>
public abstract record CoreAuthMode
{
    public sealed record CreateProfile(string AccountPassword, string RecoveryKey) : CoreAuthMode;

    public sealed record Unlock(string AccountPassword) : CoreAuthMode;

    public sealed record RecoverWithKey(string RecoveryKey, string NewAccountPassword) : CoreAuthMode;
}

/// <summary>
/// Everything <c>CoreClient::new</c> needs besides callbacks and host services.
/// </summary>
public sealed record CoreProfileOpenRequest(
    string ProfileId,
    string DeviceName,
    string AccountUid,
    CoreAuthMode Auth);

public sealed record CoreProfileSummary(
    string ProfileId,
    string AccountUid,
    string DeviceName,
    long CreatedMs,
    long? LastOpenedMs,
    bool IsActive);

public sealed record CoreHealthSnapshot(
    string CoreVersion,
    CorePhase Phase,
    string ProfileId,
    ulong InstanceId,
    ulong UptimeMs,
    ulong BlobCacheBytes,
    uint ActiveIngestLeases,
    uint ActiveReadLeases,
    uint ConnectedPeers,
    uint ActiveTransferTasks);

public sealed record CoreShutdownReport(
    ulong ElapsedMs,
    CorePhase Phase,
    uint ReleasedLeases,
    bool Clean);

public abstract record CoreEvent
{
    public sealed record PhaseChanged(CorePhase Phase, string? Reason) : CoreEvent;

    public sealed record StreamGap(ulong DroppedCount) : CoreEvent;
}

public sealed record CoreEventEnvelope(ulong Seq, long TsMs, CoreEvent Event);
