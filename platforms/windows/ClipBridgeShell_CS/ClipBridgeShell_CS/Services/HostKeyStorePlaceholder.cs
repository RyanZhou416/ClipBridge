using ClipBridgeShell_CS.Core.Models;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// M5.0 placeholder. The DPAPI / Credential Manager implementation is delivered
/// with the Core lifecycle work in M5.1; no plaintext fallback is ever created.
/// </summary>
internal sealed class HostKeyStorePlaceholder : IHostKeyStore
{
    private const string UnavailableMessage =
        "Windows DPAPI / Credential Manager key storage is introduced in M5.1.";

    public byte[]? LoadDeviceKey(string profileId) => throw new NotSupportedException(UnavailableMessage);

    public void StoreDeviceKey(string profileId, byte[] key) =>
        throw new NotSupportedException(UnavailableMessage);

    public void DeleteDeviceKey(string profileId) =>
        throw new NotSupportedException(UnavailableMessage);
}
