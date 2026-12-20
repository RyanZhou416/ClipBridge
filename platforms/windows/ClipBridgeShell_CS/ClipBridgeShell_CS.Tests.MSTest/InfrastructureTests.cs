using System.Text;

using ClipBridgeShell_CS.Core.Services;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class InfrastructureTests
{
    [TestMethod]
    public async Task AtomicFileWriter_ReplacesShorterContentAndSweepsOrphans()
    {
        var dir = Path.Combine(Path.GetTempPath(), "ClipBridge-AtomicTest-" + Guid.NewGuid().ToString("N")[..8]);
        Directory.CreateDirectory(dir);
        try
        {
            var target = Path.Combine(dir, "settings.json");
            var orphan = Path.Combine(dir, "settings.json.999999-0.tmp");
            await File.WriteAllTextAsync(orphan, "stale");

            await AtomicFileWriter.WriteAllTextAtomicAsync(target, "longer-first-payload");
            Assert.AreEqual("longer-first-payload", await File.ReadAllTextAsync(target, Encoding.UTF8));
            Assert.IsFalse(File.Exists(orphan), "Orphan staging file must be swept.");

            await AtomicFileWriter.WriteAllTextAtomicAsync(target, "short");
            Assert.AreEqual("short", await File.ReadAllTextAsync(target, Encoding.UTF8));
        }
        finally
        {
            try { Directory.Delete(dir, recursive: true); } catch (IOException) { }
        }
    }

    [TestMethod]
    public async Task BoundedOperationRunner_EnforcesBudgetAndTracksTelemetry()
    {
        var runner = new BoundedOperationRunner();
        var budget = new OperationBudget(
            TimeSpan.FromMilliseconds(90),
            TimeSpan.FromMilliseconds(20),
            TimeSpan.FromSeconds(5));

        var ok = await runner.ExecuteAsync(_ => Task.FromResult(123), budget);
        Assert.IsTrue(ok.Succeeded);
        Assert.IsFalse(ok.TimedOut);
        Assert.AreEqual(123, ok.Value);

        var timedOut = await runner.ExecuteAsync(async ct =>
        {
            await Task.Delay(TimeSpan.FromSeconds(2), ct);
            return 999;
        }, budget);
        Assert.IsFalse(timedOut.Succeeded);
        Assert.IsTrue(timedOut.TimedOut);

        var now = DateTimeOffset.UtcNow;
        Assert.IsFalse(runner.IsStale(now.AddSeconds(-2), now, budget.StaleAfter));
        Assert.IsTrue(runner.IsStale(now.AddSeconds(-8), now, budget.StaleAfter));

        var snap = runner.GetSnapshot();
        Assert.AreEqual(2, snap.TotalCalls);
        Assert.AreEqual(1, snap.Timeouts);
        Assert.AreEqual(1, snap.StaleDrops);
        Assert.IsTrue(snap.MaxElapsedMs >= 50);
    }

    [TestMethod]
    public void SettingsTransfer_SingleSourceLocalBoundaryStripsOnExportAndPreservesOnImport()
    {
        var machineA = new PortablePreferencesRecord
        {
            Theme = "Dark",
            Language = "en-US",
            HotkeyToggleQuickPaste = "Ctrl+Shift+V",
            LogRetentionDays = 14,
            BackgroundImagePath = @"C:\Users\Alice\Pictures\secret.jpg",
            ShowFirstCloseHint = false,
            LaunchOnStartup = true,
            EnableLocalMcp = true,
            LocalMcpAllowWrite = true,
            PeerNotes = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase) { ["ep-1"] = "Alice Laptop" },
        };

        var exportedJson = SettingsTransfer.SerializeExport(machineA);
        Assert.IsFalse(exportedJson.Contains("secret.jpg", StringComparison.Ordinal), "Local file path must not leak on export.");
        Assert.IsFalse(exportedJson.Contains("Alice Laptop", StringComparison.Ordinal), "Local peer notes must not leak on export.");
        Assert.IsFalse(exportedJson.Contains("\"enableLocalMcp\": true", StringComparison.Ordinal), "Security toggle must not export as enabled.");

        var machineB = new PortablePreferencesRecord
        {
            Theme = "Light",
            Language = "zh-CN",
            BackgroundImagePath = @"D:\Bob\wall.png",
            ShowFirstCloseHint = true,
            LaunchOnStartup = false,
            EnableLocalMcp = false,
            LocalMcpAllowWrite = false,
            PeerNotes = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase) { ["ep-2"] = "Bob Desk" },
        };

        var tampered = exportedJson
            .Replace("\"enableLocalMcp\": false", "\"enableLocalMcp\": true", StringComparison.Ordinal)
            .Replace("\"localMcpAllowWrite\": false", "\"localMcpAllowWrite\": true", StringComparison.Ordinal)
            .Replace("\"launchOnStartup\": false", "\"launchOnStartup\": true", StringComparison.Ordinal);

        var imported = SettingsTransfer.DeserializeImport(tampered, machineB);
        Assert.AreEqual("Dark", imported.Theme);
        Assert.AreEqual("en-US", imported.Language);
        Assert.AreEqual("Ctrl+Shift+V", imported.HotkeyToggleQuickPaste);
        Assert.AreEqual(14, imported.LogRetentionDays);
        Assert.AreEqual(@"D:\Bob\wall.png", imported.BackgroundImagePath);
        Assert.IsTrue(imported.ShowFirstCloseHint);
        Assert.IsFalse(imported.LaunchOnStartup);
        Assert.IsFalse(imported.EnableLocalMcp);
        Assert.IsFalse(imported.LocalMcpAllowWrite);
        Assert.AreEqual("Bob Desk", imported.PeerNotes["ep-2"]);

        Assert.ThrowsExactly<InvalidDataException>(() =>
            SettingsTransfer.DeserializeImport("{\"schemaVersion\":99,\"preferences\":{}}", machineB));
    }
}
