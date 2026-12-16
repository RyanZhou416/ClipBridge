using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class CoreBindingProbeTests
{
    [TestMethod]
    public async Task CreateUnlockAndListProfiles_RoundTrip()
    {
        using var temp = new TempDirectory();
        using var host = ProbeHost.Create(temp, new InMemoryHostKeyStore());
        const string profileId = "profile-roundtrip";

        var initialProfiles = host.ListProfiles();
        Assert.AreEqual(0, initialProfiles.Length, "fresh data root must list no profiles");
        Assert.AreEqual(
            CoreState.SetupRequired,
            host.State,
            "an empty data root must enter SetupRequired");

        await host.InitializeAsync(ProbeHost.CreateProfile(profileId));
        Assert.AreEqual(CoreState.Ready, host.State, "create profile must enter Ready");
        Assert.AreEqual(profileId, host.ProfileId, "the host must track the active profile");

        var health = host.GetHealthSnapshot();
        Assert.AreEqual(NativeCore.CorePhase.Running, health.Phase, "a new Core must report Running");
        Assert.AreEqual(profileId, health.ProfileId, "health must report the active profile");
        Assert.AreEqual(host.InstanceId, health.InstanceId, "health must echo the unique instance id");
        Assert.AreEqual(
            health.InstanceId,
            host.Diagnostics.InstanceId,
            "diagnostics must expose the same instance id");

        var report = await host.ShutdownAsync();
        Assert.IsNotNull(report, "shutdown must return a report");
        Assert.AreEqual(NativeCore.CorePhase.Stopped, report!.Phase, "shutdown must stop the Core");
        Assert.IsTrue(report.Clean, "shutdown must release the profile lock");
        Assert.AreEqual(CoreState.NotLoaded, host.State, "shutdown must return to NotLoaded");

        var afterShutdown = host.ListProfiles();
        Assert.AreEqual(1, afterShutdown.Length, "the created profile must persist");
        Assert.AreEqual(profileId, afterShutdown[0].ProfileId, "persisted profile id");
        Assert.IsTrue(afterShutdown[0].IsActive, "the created profile must be the active one");
        Assert.AreEqual(
            CoreState.Locked,
            host.State,
            "an existing profile without an open Core is Locked");

        await host.InitializeAsync(ProbeHost.Unlock(profileId));
        Assert.AreEqual(CoreState.Ready, host.State, "unlock must enter Ready");
        Assert.IsNotNull(host.GetHealthSnapshot(), "health must be readable after unlock");
        await host.ShutdownAsync();

        await host.DeleteProfileAsync(profileId);
        Assert.AreEqual(0, host.ListProfiles().Length, "the deleted profile must disappear");
        Assert.AreEqual(
            CoreState.SetupRequired,
            host.State,
            "no remaining profiles must return to SetupRequired");
    }

    [TestMethod]
    public async Task DuplicateProfileLock_FailsClosedWithProfileLocked()
    {
        using var temp = new TempDirectory();
        var profileId = ProbeHost.NewProfileId();
        var keyStore = new InMemoryHostKeyStore();
        using var first = ProbeHost.Create(temp, keyStore);
        await first.InitializeAsync(ProbeHost.CreateProfile(profileId));
        using var second = ProbeHost.Create(temp, keyStore);

        var locked = await Assert.ThrowsAsync<NativeCore.CoreException>(
            () => second.InitializeAsync(ProbeHost.Unlock(profileId)));
        Assert.AreEqual(
            NativeCore.CoreErrorCode.ProfileLocked,
            NativeCore.CbCoreMethods.CoreErrorCode(locked),
            "the second open must fail closed with ProfileLocked");
        Assert.AreEqual(
            CoreState.Degraded,
            second.State,
            "a failed open must leave the host in Degraded");
        Assert.AreEqual<NativeCore.CoreErrorCode?>(
            NativeCore.CoreErrorCode.ProfileLocked,
            second.Diagnostics.LastErrorCode,
            "diagnostics must expose the typed error code");

        var notReady = Assert.Throws<NativeCore.CoreException>(() =>
        {
            _ = second.GetHealthSnapshot();
        });
        Assert.AreEqual(
            NativeCore.CoreErrorCode.NotReady,
            NativeCore.CbCoreMethods.CoreErrorCode(notReady),
            "a failed open must not leave a live Core client");

        await first.ShutdownAsync();
        await second.InitializeAsync(ProbeHost.Unlock(profileId));
        Assert.AreEqual(
            CoreState.Ready,
            second.State,
            "retry after the first Core releases the lock must succeed");
        await second.ShutdownAsync();
    }

    [TestMethod]
    public async Task InvalidCredentialsAndMissingProfile_MapTypedErrorCode()
    {
        using var temp = new TempDirectory();
        var profileId = ProbeHost.NewProfileId();
        using var host = ProbeHost.Create(temp, new InMemoryHostKeyStore());
        await host.InitializeAsync(ProbeHost.CreateProfile(profileId));
        await host.ShutdownAsync();

        var invalid = await Assert.ThrowsAsync<NativeCore.CoreException>(
            () => host.InitializeAsync(ProbeHost.Unlock(profileId, string.Empty)));
        Assert.AreEqual(
            NativeCore.CoreErrorCode.InvalidCredentials,
            NativeCore.CbCoreMethods.CoreErrorCode(invalid),
            "an empty unlock password must map to InvalidCredentials");
        Assert.AreEqual(
            CoreState.Locked,
            host.State,
            "a wrong unlock password must stay in the normal Locked gate, not Degraded");
        Assert.AreEqual<NativeCore.CoreErrorCode?>(
            NativeCore.CoreErrorCode.InvalidCredentials,
            host.Diagnostics.LastErrorCode,
            "diagnostics must expose InvalidCredentials");

        var missing = await Assert.ThrowsAsync<NativeCore.CoreException>(
            () => host.InitializeAsync(ProbeHost.Unlock(ProbeHost.NewProfileId())));
        Assert.AreEqual(
            NativeCore.CoreErrorCode.ProfileNotFound,
            NativeCore.CbCoreMethods.CoreErrorCode(missing),
            "an unknown profile must map to ProfileNotFound");
        Assert.AreEqual<NativeCore.CoreErrorCode?>(
            NativeCore.CoreErrorCode.ProfileNotFound,
            host.Diagnostics.LastErrorCode,
            "diagnostics must expose ProfileNotFound");
    }

    [TestMethod]
    public async Task DataIsolation_UsesOnlyProvidedDataRoot()
    {
        using var temp = new TempDirectory();
        var dataRoot = Path.Combine(temp.Root, "isolated-data");
        var logDir = Path.Combine(temp.Root, "isolated-app-data");
        var profileId = ProbeHost.NewProfileId();

        using var host = new CoreLifecycleHost(dataRoot, logDir, new InMemoryHostKeyStore());
        var foreignProfileDir = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
            "ClipBridge",
            "profiles",
            profileId);
        Assert.IsFalse(
            Directory.Exists(foreignProfileDir),
            "precondition: the unique probe profile must not exist under %LOCALAPPDATA%");

        await host.InitializeAsync(ProbeHost.CreateProfile(profileId));

        Assert.AreEqual(dataRoot, host.Diagnostics.DataRoot, "diagnostics must expose the provided data root");
        Assert.AreEqual(logDir, host.Diagnostics.LogDir, "diagnostics must expose the provided log dir");
        Assert.AreEqual(NativeCore.CorePhase.Running, host.GetHealthSnapshot().Phase, "Core must be running");
        Assert.IsTrue(
            File.Exists(Path.Combine(dataRoot, "profiles.json")),
            "profiles.json must live under the provided data root");
        Assert.IsTrue(
            File.Exists(Path.Combine(dataRoot, "profiles", profileId, ".profile-ready")),
            ".profile-ready must live under the provided data root");
        Assert.IsTrue(
            File.Exists(Path.Combine(dataRoot, "profiles", profileId, ".profile.lock")),
            ".profile.lock must live under the provided data root");
        Assert.IsFalse(
            Directory.Exists(foreignProfileDir),
            "the real %LOCALAPPDATA% profile tree must stay untouched");

        await host.ShutdownAsync();
    }

    [TestMethod]
    public async Task TriggerGcAsync_ConcurrentAndAfterShutdown_WorksAcrossUniFfiAsyncBridge()
    {
        using var temp = new TempDirectory();
        using var host = ProbeHost.Create(temp, new InMemoryHostKeyStore());
        var profileId = ProbeHost.NewProfileId();
        await host.InitializeAsync(ProbeHost.CreateProfile(profileId));

        // Four concurrent calls exercise the real UniFFI async fn -> Task<T> bridge.
        var all = host.TriggerGcAsync(NativeCore.GcScope.All);
        var cache = host.TriggerGcAsync(NativeCore.GcScope.Cache);
        var staging = host.TriggerGcAsync(NativeCore.GcScope.Staging);
        var history = host.TriggerGcAsync(NativeCore.GcScope.History);
        var reports = await Task.WhenAll(all, cache, staging, history);

        Assert.AreEqual(4, reports.Length, "four concurrent TriggerGcAsync calls must all complete");
        foreach (var report in reports)
        {
            Assert.IsNotNull(report, "TriggerGcAsync must return a GcReport");
        }

        var allReport = reports[0];
        Assert.AreEqual(4, allReport.Scopes.Length, "GcScope.All must expand to four scopes");
        CollectionAssert.AreEqual(
            new[]
            {
                NativeCore.GcScope.Cache,
                NativeCore.GcScope.History,
                NativeCore.GcScope.Tombstones,
                NativeCore.GcScope.Staging,
            },
            allReport.Scopes.Select(scope => scope.Scope).ToArray(),
            "GcScope.All must report cache, history, tombstones, staging in order");

        Assert.AreEqual(1, reports[1].Scopes.Length, "GcScope.Cache must report one scope");
        Assert.AreEqual(NativeCore.GcScope.Cache, reports[1].Scopes[0].Scope, "cache scope report");
        Assert.AreEqual(1, reports[2].Scopes.Length, "GcScope.Staging must report one scope");
        Assert.AreEqual(NativeCore.GcScope.Staging, reports[2].Scopes[0].Scope, "staging scope report");
        Assert.AreEqual(1, reports[3].Scopes.Length, "GcScope.History must report one scope");
        Assert.AreEqual(NativeCore.GcScope.History, reports[3].Scopes[0].Scope, "history scope report");

        // An expired staging temp file must be reclaimed by GcScope.Staging.
        var stagingDirectory = Path.Combine(
            host.Diagnostics.DataRoot,
            "profiles",
            profileId,
            "staging");
        Directory.CreateDirectory(stagingDirectory);
        var stalePath = Path.Combine(stagingDirectory, "expired-probe.tmp");
        await File.WriteAllBytesAsync(stalePath, new byte[] { 1, 2, 3, 4 });
        File.SetLastWriteTimeUtc(stalePath, DateTime.UtcNow.AddMinutes(-10));

        var stagingReport = await host.TriggerGcAsync(NativeCore.GcScope.Staging);
        Assert.AreEqual(1, stagingReport.Scopes.Length, "GcScope.Staging must report one scope");
        Assert.AreEqual(NativeCore.GcScope.Staging, stagingReport.Scopes[0].Scope, "staging scope report");
        Assert.AreEqual(
            1u,
            stagingReport.Scopes[0].StagingFilesRemoved,
            "the expired staging temp file must be reclaimed");
        Assert.AreEqual(4UL, stagingReport.Scopes[0].BytesFreed, "the reclaimed staging file size");
        Assert.AreEqual(4UL, stagingReport.TotalBytesFreed, "the GC report must total the freed bytes");
        Assert.IsFalse(File.Exists(stalePath), "the expired staging temp file must be removed from disk");

        var shutdownReport = await host.ShutdownAsync();
        Assert.IsNotNull(shutdownReport, "shutdown must return a report for the GC probe host");

        var shutdown = await Assert.ThrowsAsync<NativeCore.CoreException>(
            () => host.TriggerGcAsync(NativeCore.GcScope.Cache));
        Assert.IsInstanceOfType<NativeCore.CoreException.ShuttingDown>(
            shutdown,
            "TriggerGcAsync after Shutdown must fail with CoreException.ShuttingDown");
        Assert.AreEqual(
            NativeCore.CoreErrorCode.ShuttingDown,
            NativeCore.CbCoreMethods.CoreErrorCode(shutdown),
            "the typed ShuttingDown error must project to CoreErrorCode.ShuttingDown");
        Assert.AreEqual<NativeCore.CoreErrorCode?>(
            NativeCore.CoreErrorCode.ShuttingDown,
            host.Diagnostics.LastErrorCode,
            "diagnostics must expose ShuttingDown after the rejected GC call");
    }

    [TestMethod]
    public async Task RotatePassword_RecoverWithKey_AndPolicyUpdate_RoundTrip()
    {
        using var temp = new TempDirectory();
        using var host = ProbeHost.Create(temp, new InMemoryHostKeyStore());
        var profileId = ProbeHost.NewProfileId();
        var recoveryKey = CoreLifecycleHost.GenerateRecoveryKey();
        Assert.AreEqual(39, recoveryKey.Length, "the recovery key must use the grouped 160-bit display form");

        await host.InitializeAsync(new CoreProfileOpenRequest(
            profileId,
            TestData.DeviceName,
            TestData.AccountUid,
            new NativeCore.CoreAuthMode.CreateProfile(TestData.AccountPassword, recoveryKey)));
        Assert.AreEqual(CoreState.Ready, host.State, "create profile must enter Ready");

        var endpointId = host.EndpointId;
        Assert.IsNotNull(endpointId, "an opened Core must expose its EndpointId");
        Assert.AreEqual(64, endpointId!.Length, "EndpointId must be 64 hex characters");
        Assert.IsTrue(
            endpointId.All(character => character is (>= '0' and <= '9') or (>= 'a' and <= 'f')),
            "EndpointId must be lowercase hex");
        Assert.AreEqual(endpointId, host.Diagnostics.EndpointId, "diagnostics must expose the EndpointId");

        var initial = host.GetPolicy();
        Assert.IsTrue(initial.Sync.Enabled, "the default sync policy is enabled");
        Assert.IsTrue(initial.Capture.Enabled, "the default capture policy is enabled");
        var patched = await host.UpdatePolicyAsync(new NativeCore.PolicyPatch(
            null,
            null,
            null,
            null,
            null,
            null,
            null,
            new NativeCore.SyncPolicy(false),
            null,
            null,
            null));
        Assert.IsFalse(patched.Sync.Enabled, "update_policy must replace the sync section");
        Assert.AreEqual(initial.Capture.Enabled, patched.Capture.Enabled, "unspecified sections must keep their values");
        Assert.AreEqual(initial.Cache.MaxBytes, patched.Cache.MaxBytes, "the cache section must keep its value");

        await host.ShutdownAsync();
        Assert.IsNull(host.EndpointId, "shutdown must clear the EndpointId");
        await host.InitializeAsync(ProbeHost.Unlock(profileId));
        Assert.AreEqual(endpointId, host.EndpointId, "the EndpointId must survive a restart");
        Assert.IsFalse(host.GetPolicy().Sync.Enabled, "the patched sync policy must persist across a restart");

        const string rotatedPassword = "rotate-horse-battery-staple";
        var outcome = await host.RotateAccountPasswordAsync(
            new NativeCore.RotatePasswordRequest(TestData.AccountPassword, rotatedPassword));
        Assert.AreEqual(1UL, outcome.AccountKeyEpoch, "rotate_account_password must advance the account key epoch");
        Assert.IsTrue(outcome.RewrappedSpaces >= 1u, "rotate_account_password must rewrap the space keys");

        await host.ShutdownAsync();
        var stale = await Assert.ThrowsAsync<NativeCore.CoreException>(
            () => host.InitializeAsync(ProbeHost.Unlock(profileId)));
        Assert.AreEqual(
            NativeCore.CoreErrorCode.InvalidCredentials,
            NativeCore.CbCoreMethods.CoreErrorCode(stale),
            "the old password must fail after rotation");
        await host.InitializeAsync(ProbeHost.Unlock(profileId, rotatedPassword));
        Assert.AreEqual(CoreState.Ready, host.State, "the new password must unlock the profile");

        const string recoveredPassword = "recovered-horse-battery-staple";
        await host.ShutdownAsync();
        await host.InitializeAsync(new CoreProfileOpenRequest(
            profileId,
            TestData.DeviceName,
            TestData.AccountUid,
            new NativeCore.CoreAuthMode.RecoverWithKey(recoveryKey, recoveredPassword)));
        Assert.AreEqual(CoreState.Ready, host.State, "the recovery key must restore access");
        await host.ShutdownAsync();
        await host.InitializeAsync(ProbeHost.Unlock(profileId, recoveredPassword));
        Assert.AreEqual(CoreState.Ready, host.State, "the recovered password must unlock the profile");
        await host.ShutdownAsync();
    }

    [TestMethod]
    public async Task UnlockWithoutDeviceKey_ReturnsDeviceKeyMissing()
    {
        using var temp = new TempDirectory();
        var keyStore = new InMemoryHostKeyStore();
        using var host = ProbeHost.Create(temp, keyStore);
        var profileId = ProbeHost.NewProfileId();
        await host.InitializeAsync(ProbeHost.CreateProfile(profileId));
        await host.ShutdownAsync();

        keyStore.DeleteDeviceKey(profileId);

        var missing = await Assert.ThrowsAsync<NativeCore.CoreException>(
            () => host.InitializeAsync(ProbeHost.Unlock(profileId)));
        Assert.AreEqual(
            NativeCore.CoreErrorCode.DeviceKeyMissing,
            NativeCore.CbCoreMethods.CoreErrorCode(missing),
            "an unlock without a device key must fail with DeviceKeyMissing");
        Assert.AreEqual(
            CoreState.Degraded,
            host.State,
            "a missing device key must enter Degraded rather than a normal gate");
        Assert.AreEqual<NativeCore.CoreErrorCode?>(
            NativeCore.CoreErrorCode.DeviceKeyMissing,
            host.Diagnostics.LastErrorCode,
            "diagnostics must expose DeviceKeyMissing");
    }
}
