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
        using var first = ProbeHost.Create(temp, new InMemoryHostKeyStore());
        await first.InitializeAsync(ProbeHost.CreateProfile(profileId));
        using var second = ProbeHost.Create(temp, new InMemoryHostKeyStore());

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
            CoreState.Degraded,
            host.State,
            "a failed unlock must leave the host in Degraded");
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
}
