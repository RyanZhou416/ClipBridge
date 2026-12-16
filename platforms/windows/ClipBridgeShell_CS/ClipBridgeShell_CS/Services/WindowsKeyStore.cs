using System.Security.Cryptography;
using System.Text;

using ClipBridgeShell_CS.Core.Services;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Per-Profile DeviceKey storage (namespace
/// <c>clipbridge/profile/&lt;id&gt;/device_key</c>), consumed directly as the generated
/// <c>KeyStoreProvider</c> so no shell-side mirror interface exists.
/// </summary>
public sealed class WindowsKeyStore : NativeCore.KeyStoreProvider
{
    private readonly ISecretBackend _backend;
    private readonly string _namespacePrefix;

    public WindowsKeyStore(ISecretBackend backend, string namespacePrefix = "clipbridge/profile")
    {
        _backend = backend ?? throw new ArgumentNullException(nameof(backend));
        _namespacePrefix = SecretTarget.NormalizePrefix(namespacePrefix);
    }

    public byte[]? LoadDeviceKey(string profileId) =>
        _backend.Read(SecretTarget.Build(_namespacePrefix, profileId, "device_key"));

    public void StoreDeviceKey(string profileId, byte[] key)
    {
        ArgumentNullException.ThrowIfNull(key);
        _backend.Write(SecretTarget.Build(_namespacePrefix, profileId, "device_key"), key);
    }

    public void DeleteDeviceKey(string profileId) =>
        _backend.Delete(SecretTarget.Build(_namespacePrefix, profileId, "device_key"));
}

/// <summary>
/// Optional local unlock credential storage (namespace
/// <c>clipbridge/profile/&lt;id&gt;/account_credential</c>), kept strictly separate
/// from the DeviceKey namespace.
/// </summary>
public sealed class LocalUnlockStore : ILocalUnlockStore
{
    private readonly ISecretBackend _backend;
    private readonly string _namespacePrefix;

    public LocalUnlockStore(ISecretBackend backend, string namespacePrefix = "clipbridge/profile")
    {
        _backend = backend ?? throw new ArgumentNullException(nameof(backend));
        _namespacePrefix = SecretTarget.NormalizePrefix(namespacePrefix);
    }

    public string? LoadAccountPassword(string profileId)
    {
        var target = SecretTarget.Build(_namespacePrefix, profileId, "account_credential");
        var plaintext = _backend.Read(target);
        if (plaintext is null)
        {
            return null;
        }

        var password = Encoding.UTF8.GetString(plaintext);
        CryptographicOperations.ZeroMemory(plaintext);
        return password;
    }

    public void SaveAccountPassword(string profileId, string accountPassword)
    {
        ArgumentException.ThrowIfNullOrEmpty(accountPassword);
        var plaintext = Encoding.UTF8.GetBytes(accountPassword);
        try
        {
            _backend.Write(
                SecretTarget.Build(_namespacePrefix, profileId, "account_credential"),
                plaintext);
        }
        finally
        {
            CryptographicOperations.ZeroMemory(plaintext);
        }
    }

    public void DeleteAccountPassword(string profileId) =>
        _backend.Delete(SecretTarget.Build(_namespacePrefix, profileId, "account_credential"));
}

internal static class SecretTarget
{
    public static string NormalizePrefix(string namespacePrefix)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(namespacePrefix);
        return namespacePrefix.Trim().TrimEnd('/');
    }

    public static string Build(string namespacePrefix, string profileId, string leaf)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(profileId);
        return $"{namespacePrefix}/{profileId}/{leaf}";
    }
}
