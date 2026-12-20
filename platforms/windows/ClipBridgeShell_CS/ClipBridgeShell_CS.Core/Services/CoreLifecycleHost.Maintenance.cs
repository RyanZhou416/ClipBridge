using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Services;

// M5.8 online data backup/restore, encrypted CBID identity migration and the
// non-blocking host lifecycle signals. Backup/restore/import run on the live
// client; Core stops itself after a successful profile swap and the Shell then
// rebuilds the client. Passphrases are passed straight through and never logged.
public sealed partial class CoreLifecycleHost
{
    /// <summary>Exports an online consistent data backup snapshot.</summary>
    public Task<NativeCore.BackupReceipt> ExportDataBackupAsync(NativeCore.ExportBackupRequest request)
    {
        ArgumentNullException.ThrowIfNull(request);
        return ForwardAsync(client => client.ExportDataBackup(request));
    }

    /// <summary>
    /// Validates and swaps a data backup into the live Profile. On success Core
    /// stops itself; the returned receipt reports <c>RestartRequired</c>.
    /// </summary>
    public Task<NativeCore.MaintenanceReceipt> RestoreDataBackupAsync(
        NativeCore.RestoreBackupRequest request)
    {
        ArgumentNullException.ThrowIfNull(request);
        return ForwardAsync(client => client.RestoreDataBackup(request));
    }

    /// <summary>Exports an encrypted <c>.cbid</c> identity migration bundle.</summary>
    public Task<NativeCore.IdentityBundleReceipt> ExportIdentityBundleAsync(
        NativeCore.ExportIdentityRequest request)
    {
        ArgumentNullException.ThrowIfNull(request);
        return ForwardAsync(client => client.ExportIdentityBundle(request));
    }

    /// <summary>
    /// Replaces the Profile data and OS key store DeviceKey from an identity
    /// bundle. On success Core stops itself; the receipt reports
    /// <c>RestartRequired</c>.
    /// </summary>
    public Task<NativeCore.MaintenanceReceipt> ImportIdentityBundleAsync(
        NativeCore.ImportIdentityRequest request)
    {
        ArgumentNullException.ThrowIfNull(request);
        return ForwardAsync(client => client.ImportIdentityBundle(request));
    }

    /// <summary>
    /// Delivers a non-blocking host lifecycle/network signal to Core. Never
    /// takes the lifecycle gate; failures surface as the typed UniFFI error.
    /// </summary>
    public void OnHostSignal(NativeCore.HostSignal signal)
    {
        try
        {
            RequireClient().OnHostSignal(signal);
        }
        catch (Exception error)
        {
            RecordError(error);
            throw;
        }
    }

    /// <summary>
    /// Lock-free Zero-PII <c>diagnostics_snapshot</c> read. Never takes the lifecycle lock.
    /// </summary>
    public NativeCore.CoreDiagnosticsSnapshot GetDiagnosticsSnapshot()
    {
        try
        {
            return RequireClient().DiagnosticsSnapshot();
        }
        catch (Exception error)
        {
            RecordError(error);
            throw;
        }
    }
}
