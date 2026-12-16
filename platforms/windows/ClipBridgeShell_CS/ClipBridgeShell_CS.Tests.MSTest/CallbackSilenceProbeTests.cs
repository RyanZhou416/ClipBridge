using ClipBridgeShell_CS.Core.Models;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class CallbackSilenceProbeTests
{
    [TestMethod]
    public async Task Lifecycle_50Cycles_NoLeakAndZeroPostShutdownCallbacks()
    {
        using var temp = new TempDirectory();
        var keyStore = new InMemoryHostKeyStore();
        var recorder = new CoreCallbackRecorder();
        using var host = ProbeHost.Create(temp, keyStore, recorder);
        var profileId = ProbeHost.NewProfileId();
        var previousInstanceId = 0UL;

        for (var cycle = 0; cycle < 50; cycle++)
        {
            var runningBefore = recorder.RunningPhaseCount;
            var coreLogsBefore = recorder.CoreLogCount;

            var request = cycle == 0
                ? ProbeHost.CreateProfile(profileId)
                : ProbeHost.Unlock(profileId);
            await host.InitializeAsync(request);

            Assert.AreEqual(CoreState.Ready, host.State, $"cycle {cycle}: state must be Ready");
            Assert.IsTrue(
                recorder.RunningPhaseCount > runningBefore,
                $"cycle {cycle}: PhaseChanged(Running) must reach the host");
            Assert.IsTrue(
                recorder.CoreLogCount > coreLogsBefore,
                $"cycle {cycle}: Core structured logs must reach the host");

            var health = host.GetHealthSnapshot();
            Assert.AreEqual(NativeCore.CorePhase.Running, health.Phase, $"cycle {cycle}: health phase");
            Assert.AreEqual(host.InstanceId, health.InstanceId, $"cycle {cycle}: health instance id");
            Assert.AreEqual(0u, health.ActiveIngestLeases, $"cycle {cycle}: ingest leases must be released");
            Assert.AreEqual(0u, health.ActiveReadLeases, $"cycle {cycle}: read leases must be released");
            Assert.IsTrue(
                health.InstanceId > previousInstanceId,
                $"cycle {cycle}: instance_id must be unique and increasing");
            previousInstanceId = health.InstanceId;

            var report = await host.ShutdownAsync();
            Assert.IsNotNull(report, $"cycle {cycle}: shutdown report");
            Assert.AreEqual(NativeCore.CorePhase.Stopped, report!.Phase, $"cycle {cycle}: shutdown phase");
            Assert.IsTrue(report.Clean, $"cycle {cycle}: shutdown must release the profile lock");
            Assert.AreEqual(CoreState.NotLoaded, host.State, $"cycle {cycle}: state after shutdown");

            var eventsAtReturn = recorder.EventCount;
            var logsAtReturn = recorder.LogCount;
            await Task.Delay(20);
            Assert.AreEqual(
                eventsAtReturn,
                recorder.EventCount,
                $"cycle {cycle}: zero events may arrive after Shutdown returned");
            Assert.AreEqual(
                logsAtReturn,
                recorder.LogCount,
                $"cycle {cycle}: zero logs may arrive after Shutdown returned");
        }
    }
}
