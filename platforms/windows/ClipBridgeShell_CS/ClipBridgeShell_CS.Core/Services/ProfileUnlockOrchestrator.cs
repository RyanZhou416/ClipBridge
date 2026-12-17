using System.Security.Cryptography;
using ClipBridgeShell_CS.Core.Models;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Services;

/// <summary>
/// Drives the M5.1 identity gate: first-run setup, optional DPAPI auto-unlock,
/// manual unlock, recovery-key recovery and password rotation. SetupRequired and
/// Locked are normal gate states; only security/storage faults may degrade.
/// </summary>
public sealed class ProfileUnlockOrchestrator
{
    private readonly CoreLifecycleHost _host;
    private readonly ILocalUnlockStore _unlockStore;

    public ProfileUnlockOrchestrator(CoreLifecycleHost host, ILocalUnlockStore unlockStore)
    {
        _host = host ?? throw new ArgumentNullException(nameof(host));
        _unlockStore = unlockStore ?? throw new ArgumentNullException(nameof(unlockStore));
    }

    public sealed record StartupCheckResult(
        CoreState State,
        NativeCore.ProfileSummary? ActiveProfile,
        string? Notice);

    public sealed record DevAutoSetupOptions(
        bool Enabled,
        string? AccountUid = null,
        string? Password = null);

    /// <summary>Result of the most recent startup/unlock operation, for the auth UI.</summary>
    public StartupCheckResult? LastStartup
    {
        get; private set;
    }

    /// <summary>Profile currently selected for the identity gate.</summary>
    public NativeCore.ProfileSummary? ActiveProfile
    {
        get; private set;
    }

    /// <summary>
    /// Lists Profiles and, when a saved DPAPI credential exists, unlocks the active
    /// Profile automatically. Stale credentials are erased and fall back to Locked.
    /// </summary>
    public async Task<StartupCheckResult> TryAutoStartAsync(
        string deviceName,
        DevAutoSetupOptions? devAutoSetup = null)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(deviceName);
        NativeCore.ProfileSummary[] profiles;
        try
        {
            profiles = await Task.Run(_host.ListProfiles).ConfigureAwait(false);
        }
        catch (Exception)
        {
            ActiveProfile = null;
            var failed = new StartupCheckResult(_host.State, null, _host.Diagnostics.LastErrorMessage);
            LastStartup = failed;
            return failed;
        }

        if (profiles.Length == 0)
        {
            if (devAutoSetup?.Enabled == true)
            {
                return await TryDevAutoSetupAsync(deviceName, devAutoSetup).ConfigureAwait(false);
            }

            ActiveProfile = null;
            var setup = new StartupCheckResult(CoreState.SetupRequired, null, null);
            LastStartup = setup;
            _host.TransitionToAuthGate(CoreState.SetupRequired);
            return setup;
        }

        var active = profiles.FirstOrDefault(profile => profile.IsActive) ?? profiles[0];
        ActiveProfile = active;

        string? savedPassword = null;
        string? notice = null;
        try
        {
            savedPassword = _unlockStore.LoadAccountPassword(active.ProfileId);
        }
        catch (Exception)
        {
            // A corrupt or unavailable DPAPI blob must fall back to manual unlock.
            notice = "Saved unlock credential could not be read.";
        }

        if (string.IsNullOrEmpty(savedPassword))
        {
            var locked = new StartupCheckResult(CoreState.Locked, active, notice);
            LastStartup = locked;
            _host.TransitionToAuthGate(CoreState.Locked, notice);
            return locked;
        }

        try
        {
            await _host.InitializeAsync(new CoreProfileOpenRequest(
                active.ProfileId,
                deviceName,
                active.AccountUid,
                new NativeCore.CoreAuthMode.Unlock(savedPassword))).ConfigureAwait(false);
            var ready = new StartupCheckResult(CoreState.Ready, active, null);
            LastStartup = ready;
            return ready;
        }
        catch (NativeCore.CoreException.InvalidCredentials)
        {
            DeleteSavedPasswordQuietly(active.ProfileId);
            const string staleNotice = "Saved unlock credential is no longer valid.";
            var stale = new StartupCheckResult(CoreState.Locked, active, staleNotice);
            LastStartup = stale;
            _host.TransitionToAuthGate(CoreState.Locked, staleNotice);
            return stale;
        }
        catch (Exception)
        {
            var degraded = new StartupCheckResult(_host.State, active, _host.Diagnostics.LastErrorMessage);
            LastStartup = degraded;
            return degraded;
        }
    }

    public async Task CreateProfileAsync(
        string profileId,
        string accountUid,
        string deviceName,
        string accountPassword,
        string recoveryKey,
        bool rememberUnlock)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(profileId);
        ArgumentException.ThrowIfNullOrWhiteSpace(accountUid);
        ArgumentException.ThrowIfNullOrWhiteSpace(deviceName);
        await _host.InitializeAsync(new CoreProfileOpenRequest(
            profileId,
            deviceName,
            accountUid,
            new NativeCore.CoreAuthMode.CreateProfile(accountPassword, recoveryKey)))
            .ConfigureAwait(false);
        ActiveProfile = FindProfile(profileId);
        LastStartup = new StartupCheckResult(CoreState.Ready, ActiveProfile, null);
        ApplyRememberUnlock(profileId, accountPassword, rememberUnlock);
    }

    public async Task UnlockProfileAsync(
        NativeCore.ProfileSummary profile,
        string deviceName,
        string accountPassword,
        bool rememberUnlock)
    {
        ArgumentNullException.ThrowIfNull(profile);
        ArgumentException.ThrowIfNullOrWhiteSpace(deviceName);
        await _host.InitializeAsync(new CoreProfileOpenRequest(
            profile.ProfileId,
            deviceName,
            profile.AccountUid,
            new NativeCore.CoreAuthMode.Unlock(accountPassword))).ConfigureAwait(false);
        ActiveProfile = profile;
        LastStartup = new StartupCheckResult(CoreState.Ready, profile, null);
        ApplyRememberUnlock(profile.ProfileId, accountPassword, rememberUnlock);
    }

    public async Task RecoverProfileAsync(
        NativeCore.ProfileSummary profile,
        string deviceName,
        string recoveryKey,
        string newAccountPassword,
        bool rememberUnlock)
    {
        ArgumentNullException.ThrowIfNull(profile);
        ArgumentException.ThrowIfNullOrWhiteSpace(deviceName);
        await _host.InitializeAsync(new CoreProfileOpenRequest(
            profile.ProfileId,
            deviceName,
            profile.AccountUid,
            new NativeCore.CoreAuthMode.RecoverWithKey(recoveryKey, newAccountPassword)))
            .ConfigureAwait(false);
        ActiveProfile = profile;
        LastStartup = new StartupCheckResult(CoreState.Ready, profile, null);
        ApplyRememberUnlock(profile.ProfileId, newAccountPassword, rememberUnlock);
    }

    public async Task<NativeCore.RotatePasswordOutcome> RotatePasswordAsync(
        string oldPassword,
        string newPassword,
        bool rememberUnlock)
    {
        var profileId = _host.ProfileId
            ?? throw new InvalidOperationException(
                "No active profile is available for account password rotation.");
        var outcome = await _host.RotateAccountPasswordAsync(
            new NativeCore.RotatePasswordRequest(oldPassword, newPassword)).ConfigureAwait(false);
        ApplyRememberUnlock(profileId, newPassword, rememberUnlock);
        return outcome;
    }

    public async Task LockAsync(bool clearSavedCredential)
    {
        var profileId = _host.ProfileId;
        await _host.ShutdownAsync().ConfigureAwait(false);
        try
        {
            if (clearSavedCredential && profileId is not null)
            {
                _unlockStore.DeleteAccountPassword(profileId);
            }
        }
        finally
        {
            if (profileId is not null && ActiveProfile?.ProfileId != profileId)
            {
                ActiveProfile = FindProfile(profileId);
            }

            LastStartup = new StartupCheckResult(CoreState.Locked, ActiveProfile, null);
            _host.TransitionToAuthGate(CoreState.Locked);
        }
    }

    private void ApplyRememberUnlock(string profileId, string accountPassword, bool rememberUnlock)
    {
        if (rememberUnlock)
        {
            // DPAPI/key-store write failures propagate; there is no plaintext fallback.
            _unlockStore.SaveAccountPassword(profileId, accountPassword);
        }
        else
        {
            _unlockStore.DeleteAccountPassword(profileId);
        }
    }

    private void DeleteSavedPasswordQuietly(string profileId)
    {
        try
        {
            _unlockStore.DeleteAccountPassword(profileId);
        }
        catch (Exception)
        {
            // Clearing a stale credential is best effort; manual unlock still works.
        }
    }

    private NativeCore.ProfileSummary? FindProfile(string profileId)
    {
        try
        {
            var profiles = NativeCore.CbCoreMethods.ListProfiles(_host.Diagnostics.DataRoot);
            return profiles.FirstOrDefault(profile => profile.ProfileId == profileId)
                ?? profiles.FirstOrDefault(profile => profile.IsActive)
                ?? profiles.FirstOrDefault();
        }
        catch (Exception)
        {
            return null;
        }
    }

    private async Task<StartupCheckResult> TryDevAutoSetupAsync(
        string deviceName,
        DevAutoSetupOptions options)
    {
        var profileId = "profile-" + Guid.NewGuid().ToString("N");
        var accountUid = string.IsNullOrWhiteSpace(options.AccountUid)
            ? "dev-" + Guid.NewGuid().ToString("N") + "@local.clipbridge"
            : options.AccountUid.Trim();
        var password = string.IsNullOrWhiteSpace(options.Password)
            ? GenerateDevPassword()
            : options.Password;
        try
        {
            var recoveryKey = CoreLifecycleHost.GenerateRecoveryKey();
            await CreateProfileAsync(
                profileId,
                accountUid,
                deviceName,
                password,
                recoveryKey,
                rememberUnlock: true).ConfigureAwait(false);
            var ready = new StartupCheckResult(
                CoreState.Ready,
                ActiveProfile,
                "Dev auto-setup initialized a local profile with DPAPI auto-unlock.");
            LastStartup = ready;
            return ready;
        }
        catch (Exception error)
        {
            ActiveProfile = null;
            var notice = $"Dev auto-setup failed ({error.GetType().Name}); create a profile manually.";
            var fallback = new StartupCheckResult(CoreState.SetupRequired, null, notice);
            LastStartup = fallback;
            _host.TransitionToAuthGate(CoreState.SetupRequired, notice);
            return fallback;
        }
    }

    private static string GenerateDevPassword()
    {
        Span<byte> random = stackalloc byte[18];
        RandomNumberGenerator.Fill(random);
        var token = Convert.ToBase64String(random)
            .Replace('+', 'A')
            .Replace('/', 'z')
            .Replace("=", string.Empty, StringComparison.Ordinal);
        return "Cb!" + token + "9#";
    }
}
