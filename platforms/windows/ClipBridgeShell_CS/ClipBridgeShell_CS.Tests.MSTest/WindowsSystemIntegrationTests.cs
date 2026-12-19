using System.Collections.Concurrent;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Services;

using Microsoft.Win32;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class WindowsSystemIntegrationTests
{
    [TestMethod]
    public async Task SingleInstance_SecondInstanceSignalsFirstAndExits()
    {
        var sessionKey = "mstest-" + Guid.NewGuid().ToString("N");
        var received = new ConcurrentQueue<ActivationCommand>();
        using var signal = new SemaphoreSlim(0);
        using (var first = new SingleInstanceService(sessionKey))
        {
            first.ActivationReceived += (_, command) =>
            {
                received.Enqueue(command);
                signal.Release();
            };
            Assert.IsTrue(first.TryAcquirePrimary(), "the first instance must acquire the named mutex");
            using var second = new SingleInstanceService(sessionKey);
            Assert.IsFalse(
                second.TryAcquirePrimary(),
                "a second instance must not acquire the primary mutex");
            Assert.IsTrue(
                SignalWithRetry(second, ActivationCommand.ActivateMainWindow),
                "the second instance must connect to the primary pipe");
            Assert.IsTrue(
                await signal.WaitAsync(TimeSpan.FromSeconds(5)),
                "the primary must receive the activate command");
            Assert.IsTrue(received.TryDequeue(out var activate));
            Assert.AreEqual(ActivationCommand.ActivateMainWindow, activate);

            Assert.IsTrue(
                SignalWithRetry(second, ActivationCommand.ToggleQuickPaste),
                "the second instance must send the quick-paste command");
            Assert.IsTrue(
                await signal.WaitAsync(TimeSpan.FromSeconds(5)),
                "the primary must receive the quick-paste command");
            Assert.IsTrue(received.TryDequeue(out var quickPaste));
            Assert.AreEqual(ActivationCommand.ToggleQuickPaste, quickPaste);
        }

        using var third = new SingleInstanceService(sessionKey);
        Assert.IsTrue(
            third.TryAcquirePrimary(),
            "disposing the primary must release the mutex for the next start");
    }

    [TestMethod]
    public void StartupService_EnableDisableAndDisabledByUserDetection()
    {
        var testRoot = @"Software\ClipBridge\TestStartup_" + Guid.NewGuid().ToString("N");
        const string valueName = "ClipBridge";
        const string executablePath = @"C:\Program Files\ClipBridge\ClipBridge.exe";
        var approvedSubKey = testRoot + @"\StartupApproved";
        var service = new StartupService(
            runSubKeyPath: testRoot,
            approvedSubKeyPath: approvedSubKey,
            valueName: valueName,
            executablePath: executablePath);
        try
        {
            Assert.AreEqual(
                StartupState.Disabled,
                service.GetState(),
                "an isolated Run key must start disabled");

            var enabled = service.SetEnabled(true);
            Assert.IsTrue(enabled.Success, enabled.Error);
            Assert.AreEqual(StartupState.Enabled, enabled.State);
            using (var run = Registry.CurrentUser.OpenSubKey(testRoot, writable: false))
            {
                Assert.IsNotNull(run, "enabling must create the isolated Run key");
                Assert.AreEqual(
                    "\"" + executablePath + "\" --background",
                    run!.GetValue(valueName) as string,
                    "the Run value must quote the executable and pass --background");
            }

            var approvedBytes = new byte[12];
            approvedBytes[0] = 0x03;
            using (var approved = Registry.CurrentUser.CreateSubKey(approvedSubKey))
            {
                Assert.IsNotNull(approved, "the isolated StartupApproved key must be created");
                approved!.SetValue(valueName, approvedBytes, RegistryValueKind.Binary);
            }

            Assert.AreEqual(
                StartupState.DisabledByUser,
                service.GetState(),
                "an odd StartupApproved first byte must map to DisabledByUser");

            var blocked = service.SetEnabled(true);
            Assert.IsFalse(blocked.Success, "SetEnabled(true) must not override a user disable");
            Assert.AreEqual(StartupState.DisabledByUser, blocked.State);
            Assert.IsNotNull(blocked.Error);
            StringAssert.Contains(
                blocked.Error ?? string.Empty,
                "启动应用",
                "the error must point at Windows Startup apps");
            using (var approved = Registry.CurrentUser.OpenSubKey(approvedSubKey, writable: false))
            {
                var stored = approved!.GetValue(valueName) as byte[];
                Assert.IsNotNull(stored);
                Assert.AreEqual((byte)0x03, stored![0], "StartupApproved must not be overwritten");
            }

            var disabled = service.SetEnabled(false);
            Assert.IsTrue(disabled.Success, disabled.Error);
            Assert.AreEqual(StartupState.Disabled, disabled.State);
            using (var run = Registry.CurrentUser.OpenSubKey(testRoot, writable: false))
            {
                Assert.IsNull(run?.GetValue(valueName), "disabling must delete the Run value");
            }
        }
        finally
        {
            Registry.CurrentUser.DeleteSubKeyTree(testRoot, throwOnMissingSubKey: false);
        }
    }

    [TestMethod]
    public void CloseBehaviorPolicy_DeterminesHideVsExitAndFirstHint()
    {
        Assert.AreEqual(
            CloseWindowAction.HideToTrayWithFirstHint,
            CloseBehaviorPolicy.Decide("MinimizeToTray", showFirstCloseHint: true, isExplicitExit: false));
        Assert.AreEqual(
            CloseWindowAction.HideToTray,
            CloseBehaviorPolicy.Decide("MinimizeToTray", showFirstCloseHint: false, isExplicitExit: false));
        Assert.AreEqual(
            CloseWindowAction.ExitApplication,
            CloseBehaviorPolicy.Decide("ExitApp", showFirstCloseHint: true, isExplicitExit: false));
        Assert.AreEqual(
            CloseWindowAction.ExitApplication,
            CloseBehaviorPolicy.Decide("ExitApp", showFirstCloseHint: false, isExplicitExit: false));
        Assert.AreEqual(
            CloseWindowAction.ExitApplication,
            CloseBehaviorPolicy.Decide("MinimizeToTray", showFirstCloseHint: true, isExplicitExit: true),
            "an explicit tray exit must always exit, even with a pending first hint");
        Assert.AreEqual(
            CloseWindowAction.HideToTrayWithFirstHint,
            CloseBehaviorPolicy.Decide(null, showFirstCloseHint: true, isExplicitExit: false),
            "a missing preference falls back to the default Close-to-tray behavior");
        Assert.AreEqual(
            CloseWindowAction.HideToTrayWithFirstHint,
            CloseBehaviorPolicy.Decide("minimizetotray", showFirstCloseHint: true, isExplicitExit: false));
    }

    [TestMethod]
    public void LaunchOptions_TestModeIsolatesDataAndOverrides()
    {
        var prod = LaunchOptions.Parse(new[] { "ClipBridgeShell_CS.exe", "--background", "--dev" });
        Assert.IsFalse(prod.TestMode);
        Assert.IsTrue(prod.Background);
        Assert.IsTrue(prod.DevMode);
        Assert.IsNull(prod.DataRoot);
        Assert.IsNull(prod.TestPipe);

        var isolated = LaunchOptions.Parse(new[]
        {
            "ClipBridgeShell_CS.exe",
            "--test-mode",
            "--test-id", "ui smoke/1",
            "--data-root", Path.Combine(Path.GetTempPath(), "cb-unit-test-root"),
            "--test-pipe=ClipBridge.Pipe.Test",
            "--theme=Light",
            "--lang=en-US",
            "--width=760",
            "--height=700",
            "--auth-gate",
        });
        Assert.IsTrue(isolated.TestMode);
        Assert.IsTrue(isolated.AuthGate);
        Assert.AreEqual("ui-smoke-1", isolated.TestId);
        Assert.AreEqual("ClipBridge.Pipe.Test", isolated.TestPipe);
        Assert.AreEqual("Light", isolated.ThemeOverride);
        Assert.AreEqual("en-US", isolated.LanguageOverride);
        Assert.AreEqual(760, isolated.WidthLogical);
        Assert.AreEqual(700, isolated.HeightLogical);
        Assert.IsNotNull(isolated.DataRoot);
    }

    private static bool SignalWithRetry(SingleInstanceService service, ActivationCommand command)
    {
        var deadline = Environment.TickCount64 + 5000;
        while (Environment.TickCount64 < deadline)
        {
            if (service.TrySignalPrimary(command, timeoutMs: 300))
            {
                return true;
            }

            Thread.Sleep(25);
        }

        return false;
    }
}
