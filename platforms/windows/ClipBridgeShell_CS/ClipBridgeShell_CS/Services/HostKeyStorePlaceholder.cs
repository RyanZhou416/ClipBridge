using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// M5.0 placeholder. The DPAPI / Credential Manager implementation is delivered
/// with the Core lifecycle work in M5.1; no plaintext fallback is ever created.
/// Implements the generated <c>KeyStoreProvider</c> directly so no
/// shell-side mirror interface exists.
/// </summary>
internal sealed class HostKeyStorePlaceholder : NativeCore.KeyStoreProvider
{
    private const string UnavailableMessage =
        "Windows DPAPI / Credential Manager key storage is introduced in M5.1.";

    public byte[]? LoadDeviceKey(string profileId) => throw new NotSupportedException(UnavailableMessage);

    public void StoreDeviceKey(string profileId, byte[] key) =>
        throw new NotSupportedException(UnavailableMessage);

    public void DeleteDeviceKey(string profileId) =>
        throw new NotSupportedException(UnavailableMessage);
}
