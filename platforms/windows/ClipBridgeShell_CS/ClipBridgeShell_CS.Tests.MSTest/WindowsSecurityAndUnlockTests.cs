using System.Security.Cryptography;
using System.Text;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Services;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class WindowsSecurityAndUnlockTests
{
    [TestMethod]
    public void DpapiRoundTrip_ProtectsAndDetectsTampering()
    {
        var plaintext = Encoding.UTF8.GetBytes("clipbridge-dpapi-roundtrip-probe");
        const string entropyTag = "clipbridge/test/dpapi";
        var first = WindowsDpapi.Protect(plaintext, entropyTag);
        var second = WindowsDpapi.Protect(plaintext, entropyTag);

        Assert.IsTrue(first.Length > plaintext.Length, "DPAPI output must carry header and integrity data");
        Assert.IsFalse(first.AsSpan().SequenceEqual(second), "DPAPI must use a fresh salt per protect call");

        var roundTrip = WindowsDpapi.Unprotect(first, entropyTag);
        Assert.IsTrue(plaintext.AsSpan().SequenceEqual(roundTrip), "protect/unprotect must round-trip");

        var tampered = first.ToArray();
        tampered[tampered.Length / 2] ^= 0x5A;
        Assert.Throws<CryptographicException>(() => WindowsDpapi.Unprotect(tampered, entropyTag));
        Assert.Throws<CryptographicException>(() => WindowsDpapi.Unprotect(first, entropyTag + "-other"));
    }

    [TestMethod]
    public void WindowsKeyStore_CredentialManager_RoundTripAndCleanup()
    {
        var prefix = "clipbridge/test/" + Guid.NewGuid().ToString("N");
        var keyStore = new WindowsKeyStore(new WindowsCredentialManagerBackend(), prefix);
        var profileId = "profile-" + Guid.NewGuid().ToString("N");
        var key = Enumerable.Range(0, 32).Select(index => (byte)(index + 1)).ToArray();
        try
        {
            Assert.IsNull(keyStore.LoadDeviceKey(profileId), "an isolated namespace must start empty");
            keyStore.StoreDeviceKey(profileId, key);
            var loaded = keyStore.LoadDeviceKey(profileId);
            Assert.IsNotNull(loaded, "the stored device key must be readable");
            Assert.IsTrue(
                key.AsSpan().SequenceEqual(loaded!),
                "the device key must round-trip through Credential Manager");
            keyStore.DeleteDeviceKey(profileId);
            Assert.IsNull(keyStore.LoadDeviceKey(profileId), "the deleted device key must disappear");
        }
        finally
        {
            try
            {
                keyStore.DeleteDeviceKey(profileId);
            }
            catch (Exception)
            {
                // Cleanup must not hide a primary test failure.
            }
        }
    }

    [TestMethod]
    public async Task ProfileUnlockOrchestrator_SetupAutoUnlockStaleCredAndRecovery_Flow()
    {
        using var temp = new TempDirectory();
        var secretDir = Path.Combine(temp.Root, "app_data", "secrets");
        var backend = new DpapiFileSecretBackend(secretDir);
        var prefix = "clipbridge/test/" + Guid.NewGuid().ToString("N");
        var keyStore = new WindowsKeyStore(backend, prefix);
        var unlockStore = new LocalUnlockStore(backend, prefix);
        var dataRoot = Path.Combine(temp.Root, "data");
        var logDir = Path.Combine(temp.Root, "app_data", "logs");
        using var host = new CoreLifecycleHost(dataRoot, logDir, keyStore);
        var orchestrator = new ProfileUnlockOrchestrator(host, unlockStore);

        var profileId = ProbeHost.NewProfileId();
        var accountUid = "mstest-account";
        var password = TestData.AccountPassword;
        var recoveryKey = CoreLifecycleHost.GenerateRecoveryKey();

        var initial = await orchestrator.TryAutoStartAsync(TestData.DeviceName);
        Assert.AreEqual(CoreState.SetupRequired, initial.State, "an empty data root must enter SetupRequired");
        Assert.AreEqual(CoreState.SetupRequired, host.State, "the host must not degrade on an empty data root");
        Assert.IsNull(initial.ActiveProfile, "no profile exists yet");

        await orchestrator.CreateProfileAsync(
            profileId,
            accountUid,
            TestData.DeviceName,
            password,
            recoveryKey,
            rememberUnlock: true);
        Assert.AreEqual(CoreState.Ready, host.State, "creating the profile must enter Ready");
        var endpointId = host.EndpointId;
        Assert.IsNotNull(endpointId, "the new profile must expose an EndpointId");
        Assert.AreEqual(64, endpointId!.Length, "EndpointId must be 64 hex characters");
        Assert.AreEqual(password, unlockStore.LoadAccountPassword(profileId), "remembered password must round-trip");

        var secretFiles = Directory.GetFiles(secretDir, "*.dpapi", SearchOption.AllDirectories);
        Assert.IsTrue(secretFiles.Length >= 2, "device key and unlock credential must both be DPAPI files");
        var passwordBytes = Encoding.UTF8.GetBytes(password);
        foreach (var file in secretFiles)
        {
            Assert.IsFalse(
                ContainsSequence(File.ReadAllBytes(file), passwordBytes),
                "a DPAPI file must never contain the account password plaintext");
        }

        await host.ShutdownAsync();
        var restart = await orchestrator.TryAutoStartAsync(TestData.DeviceName);
        Assert.AreEqual(CoreState.Ready, restart.State, "a saved credential must auto-unlock");
        Assert.IsNotNull(restart.ActiveProfile, "auto-start must select the active profile");
        Assert.AreEqual(profileId, restart.ActiveProfile!.ProfileId, "auto-start must select the created profile");
        Assert.AreEqual(endpointId, host.EndpointId, "auto-unlock must keep the same EndpointId");

        const string rotatedPassword = "rotated-horse-battery-staple";
        var outcome = await orchestrator.RotatePasswordAsync(password, rotatedPassword, rememberUnlock: true);
        Assert.AreEqual(1UL, outcome.AccountKeyEpoch, "password rotation must advance the key epoch");
        Assert.AreEqual(
            rotatedPassword,
            unlockStore.LoadAccountPassword(profileId),
            "rotation must refresh the saved credential");
        await host.ShutdownAsync();
        var afterRotate = await orchestrator.TryAutoStartAsync(TestData.DeviceName);
        Assert.AreEqual(CoreState.Ready, afterRotate.State, "the rotated credential must auto-unlock");
        Assert.AreEqual(endpointId, host.EndpointId, "auto-unlock after rotation must keep the EndpointId");

        unlockStore.SaveAccountPassword(profileId, password);
        await host.ShutdownAsync();
        var stale = await orchestrator.TryAutoStartAsync(TestData.DeviceName);
        Assert.AreEqual(CoreState.Locked, stale.State, "a stale saved credential must fall back to Locked");
        Assert.AreEqual(CoreState.Locked, host.State, "the host must stay in the normal Locked gate");
        Assert.IsNotNull(stale.Notice, "the stale credential must produce a notice");
        Assert.IsNull(
            unlockStore.LoadAccountPassword(profileId),
            "the stale saved credential must be erased");

        await orchestrator.UnlockProfileAsync(
            stale.ActiveProfile!,
            TestData.DeviceName,
            rotatedPassword,
            rememberUnlock: false);
        Assert.AreEqual(CoreState.Ready, host.State, "manual unlock with the current password must succeed");

        await orchestrator.LockAsync(clearSavedCredential: true);
        Assert.AreEqual(CoreState.Locked, host.State, "locking must enter the normal Locked gate");
        Assert.IsNull(
            unlockStore.LoadAccountPassword(profileId),
            "locking with clearSavedCredential must erase the saved credential");

        const string recoveredPassword = "recovered-horse-battery-staple";
        var active = orchestrator.ActiveProfile;
        Assert.IsNotNull(active, "the active profile must remain selected while Locked");
        await orchestrator.RecoverProfileAsync(
            active!,
            TestData.DeviceName,
            recoveryKey,
            recoveredPassword,
            rememberUnlock: false);
        Assert.AreEqual(CoreState.Ready, host.State, "recovery with the recovery key must succeed");
        await host.ShutdownAsync();
        await orchestrator.UnlockProfileAsync(
            active!,
            TestData.DeviceName,
            recoveredPassword,
            rememberUnlock: true);
        Assert.AreEqual(CoreState.Ready, host.State, "the recovered password must unlock the profile");
        Assert.AreEqual(
            recoveredPassword,
            unlockStore.LoadAccountPassword(profileId),
            "the recovered password must be remembered when requested");
        await host.ShutdownAsync();
    }

    [TestMethod]
    public async Task DevAutoSetup_CreatesProfileAndAutoUnlocksOnNextStart()
    {
        using var temp = new TempDirectory();
        var secretDir = Path.Combine(temp.Root, "app_data", "secrets");
        var backend = new DpapiFileSecretBackend(secretDir);
        var prefix = "clipbridge/test/dev-auto-" + Guid.NewGuid().ToString("N");
        var keyStore = new WindowsKeyStore(backend, prefix);
        var unlockStore = new LocalUnlockStore(backend, prefix);
        var dataRoot = Path.Combine(temp.Root, "data");
        var logDir = Path.Combine(temp.Root, "app_data", "logs");
        using var host = new CoreLifecycleHost(dataRoot, logDir, keyStore);
        var orchestrator = new ProfileUnlockOrchestrator(host, unlockStore);

        var first = await orchestrator.TryAutoStartAsync(
            TestData.DeviceName,
            new ProfileUnlockOrchestrator.DevAutoSetupOptions(Enabled: true));
        Assert.AreEqual(CoreState.Ready, first.State, "dev auto-setup must bypass SetupRequired and reach Ready");
        Assert.AreEqual(CoreState.Ready, host.State);
        Assert.IsNotNull(first.ActiveProfile, "dev auto-setup must create an active profile");
        Assert.IsFalse(
            string.IsNullOrEmpty(unlockStore.LoadAccountPassword(first.ActiveProfile!.ProfileId)),
            "dev auto-setup must persist its DPAPI unlock credential");

        var createdEndpointId = host.EndpointId;
        await host.ShutdownAsync();

        // Subsequent launch without dev auto-setup must silently auto-unlock via DPAPI.
        var second = await orchestrator.TryAutoStartAsync(TestData.DeviceName);
        Assert.AreEqual(CoreState.Ready, second.State, "subsequent launch must auto-unlock via DPAPI");
        Assert.AreEqual(createdEndpointId, host.EndpointId, "auto-unlock must preserve the same DeviceKey");
        await host.ShutdownAsync();
    }

    private static bool ContainsSequence(byte[] haystack, byte[] needle) =>
        haystack.AsSpan().IndexOf(needle) >= 0;
}
