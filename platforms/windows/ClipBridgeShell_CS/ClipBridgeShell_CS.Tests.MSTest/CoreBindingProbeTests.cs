using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;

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
        Assert.AreEqual(0, initialProfiles.Count, "fresh data root must list no profiles");
        Assert.AreEqual(
            CoreState.SetupRequired,
            host.State,
            "an empty data root must enter SetupRequired");

        await host.InitializeAsync(ProbeHost.CreateProfile(profileId));
        Assert.AreEqual(CoreState.Ready, host.State, "create profile must enter Ready");
        Assert.AreEqual(profileId, host.ProfileId, "the host must track the active profile");

        var health = host.GetHealthSnapshot();
        Assert.AreEqual(CorePhase.Running, health.Phase, "a new Core must report Running");
        Assert.AreEqual(profileId, health.ProfileId, "health must report the active profile");
        Assert.AreEqual(host.InstanceId, health.InstanceId, "health must echo the unique instance id");
        Assert.AreEqual(
            health.InstanceId,
            host.Diagnostics.InstanceId,
            "diagnostics must expose the same instance id");

        var report = await host.ShutdownAsync();
        Assert.IsNotNull(report, "shutdown must return a report");
        Assert.AreEqual(CorePhase.Stopped, report!.Phase, "shutdown must stop the Core");
        Assert.IsTrue(report.Clean, "shutdown must release the profile lock");
        Assert.AreEqual(CoreState.NotLoaded, host.State, "shutdown must return to NotLoaded");

        var afterShutdown = host.ListProfiles();
        Assert.AreEqual(1, afterShutdown.Count, "the created profile must persist");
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
        Assert.AreEqual(0, host.ListProfiles().Count, "the deleted profile must disappear");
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

        var locked = await Assert.ThrowsAsync<CoreBridgeException>(
            () => second.InitializeAsync(ProbeHost.Unlock(profileId)));
        Assert.AreEqual(
            CoreErrorCode.ProfileLocked,
            locked.Code,
            "the second open must fail closed with ProfileLocked");
        Assert.AreEqual(
            CoreState.Degraded,
            second.State,
            "a failed open must leave the host in Degraded");
        Assert.AreEqual<CoreErrorCode?>(
            CoreErrorCode.ProfileLocked,
            second.Diagnostics.LastErrorCode,
            "diagnostics must expose the typed error code");

        var notReady = Assert.Throws<CoreBridgeException>(() =>
        {
            _ = second.GetHealthSnapshot();
        });
        Assert.AreEqual(
            CoreErrorCode.NotReady,
            notReady.Code,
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

        var invalid = await Assert.ThrowsAsync<CoreBridgeException>(
            () => host.InitializeAsync(ProbeHost.Unlock(profileId, string.Empty)));
        Assert.AreEqual(
            CoreErrorCode.InvalidCredentials,
            invalid.Code,
            "an empty unlock password must map to InvalidCredentials");
        Assert.AreEqual(
            CoreState.Degraded,
            host.State,
            "a failed unlock must leave the host in Degraded");
        Assert.AreEqual<CoreErrorCode?>(
            CoreErrorCode.InvalidCredentials,
            host.Diagnostics.LastErrorCode,
            "diagnostics must expose InvalidCredentials");

        var missing = await Assert.ThrowsAsync<CoreBridgeException>(
            () => host.InitializeAsync(ProbeHost.Unlock(ProbeHost.NewProfileId())));
        Assert.AreEqual(
            CoreErrorCode.ProfileNotFound,
            missing.Code,
            "an unknown profile must map to ProfileNotFound");
        Assert.AreEqual<CoreErrorCode?>(
            CoreErrorCode.ProfileNotFound,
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
        Assert.AreEqual(CorePhase.Running, host.GetHealthSnapshot().Phase, "Core must be running");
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
}
