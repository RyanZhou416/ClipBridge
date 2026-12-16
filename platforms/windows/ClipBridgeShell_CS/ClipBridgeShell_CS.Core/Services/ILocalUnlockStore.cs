namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Shell-side optional local unlock credential storage. The Windows implementation
/// uses DPAPI (CurrentUser), is namespaced separately from the DeviceKey store, and
/// must never keep plaintext on disk. A read failure is treated as "no credential".
/// </summary>
public interface ILocalUnlockStore
{
    string? LoadAccountPassword(string profileId);

    void SaveAccountPassword(string profileId, string accountPassword);

    void DeleteAccountPassword(string profileId);
}
