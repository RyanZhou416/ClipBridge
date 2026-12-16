using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.ViewModels;

// Identity-gate actions and typed error mapping for AuthGateViewModel.
public sealed partial class AuthGateViewModel
{
    public async Task<bool> CreateProfileAsync(string accountPassword)
    {
        if (_isBusy)
        {
            return false;
        }

        if (!_recoveryKeyAcknowledged || _recoveryKey.Length == 0)
        {
            SetError("Confirm that you wrote down the recovery key.");
            return false;
        }

        if (string.IsNullOrEmpty(accountPassword))
        {
            SetError("Enter an account password.");
            return false;
        }

        SetError(string.Empty);
        SetBusy(true);
        try
        {
            await _orchestrator.CreateProfileAsync(
                "profile-" + Guid.NewGuid().ToString("N"),
                "local-" + Guid.NewGuid().ToString("N"),
                Environment.MachineName,
                accountPassword,
                _recoveryKey,
                _rememberUnlock);
            ClearRecoveryKey();
            return true;
        }
        catch (NativeCore.CoreException error)
        {
            SetError(Describe(error));
            return false;
        }
        catch (Exception)
        {
            SetError("Creating the profile failed. Check the Core diagnostics.");
            return false;
        }
        finally
        {
            SetBusy(false);
        }
    }

    public async Task<bool> UnlockAsync(string accountPassword)
    {
        if (_isBusy)
        {
            return false;
        }

        var profile = _orchestrator.ActiveProfile;
        if (profile is null)
        {
            SetError("No profile is available to unlock.");
            return false;
        }

        if (string.IsNullOrEmpty(accountPassword))
        {
            SetError("Enter the account password.");
            return false;
        }

        SetError(string.Empty);
        SetBusy(true);
        try
        {
            await _orchestrator.UnlockProfileAsync(
                profile,
                Environment.MachineName,
                accountPassword,
                _rememberUnlock);
            return true;
        }
        catch (NativeCore.CoreException error)
        {
            SetError(Describe(error));
            return false;
        }
        catch (Exception)
        {
            SetError("Unlocking failed. Check the Core diagnostics.");
            return false;
        }
        finally
        {
            SetBusy(false);
        }
    }

    public async Task<bool> RecoverAsync(string recoveryKey, string newAccountPassword)
    {
        if (_isBusy)
        {
            return false;
        }

        var profile = _orchestrator.ActiveProfile;
        if (profile is null)
        {
            SetError("No profile is available to recover.");
            return false;
        }

        if (string.IsNullOrWhiteSpace(recoveryKey))
        {
            SetError("Enter the recovery key.");
            return false;
        }

        if (string.IsNullOrEmpty(newAccountPassword))
        {
            SetError("Enter a new account password.");
            return false;
        }

        SetError(string.Empty);
        SetBusy(true);
        try
        {
            await _orchestrator.RecoverProfileAsync(
                profile,
                Environment.MachineName,
                recoveryKey,
                newAccountPassword,
                _rememberUnlock);
            return true;
        }
        catch (NativeCore.CoreException error)
        {
            SetError(Describe(error));
            return false;
        }
        catch (Exception)
        {
            SetError("Recovering the profile failed. Check the Core diagnostics.");
            return false;
        }
        finally
        {
            SetBusy(false);
        }
    }

    private static string Describe(NativeCore.CoreException error)
    {
        var code = NativeCore.CbCoreMethods.CoreErrorCode(error);
        return code switch
        {
            NativeCore.CoreErrorCode.InvalidCredentials => "The account password is incorrect.",
            NativeCore.CoreErrorCode.WeakPassword => error is NativeCore.CoreException.WeakPassword weak
                ? $"The password is not strong enough: {weak.reason}"
                : "The password is not strong enough.",
            NativeCore.CoreErrorCode.RecoveryKeyRequired => "Enter the recovery key.",
            NativeCore.CoreErrorCode.RecoveryKeyInvalid => "The recovery key is not valid.",
            NativeCore.CoreErrorCode.ProfileLocked => "The profile is already open in another instance.",
            NativeCore.CoreErrorCode.DeviceKeyMissing => "The device key is missing from Windows secure storage.",
            NativeCore.CoreErrorCode.DeviceKeyInvalid => "The device key in Windows secure storage is invalid.",
            NativeCore.CoreErrorCode.KeyStoreFailure => "Windows secure storage is unavailable.",
            NativeCore.CoreErrorCode.CorruptData => "The profile data is corrupt and cannot be opened.",
            NativeCore.CoreErrorCode.ProfileNotFound => "The profile was not found.",
            _ => $"Core error: {code}.",
        };
    }
}
