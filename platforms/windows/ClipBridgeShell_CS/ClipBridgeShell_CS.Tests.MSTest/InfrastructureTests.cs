using System.Security.Cryptography;
using System.Text;
using System.Text.Json.Nodes;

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

    [TestMethod]
    public async Task LocalMcpDispatcher_EnforcesOptInPromptInjectionGuardAndWriteTier()
    {
        var backend = new FakeMcpBackend();
        var dispatcher = new LocalMcpDispatcher(backend, "0.1.0");

        var initRaw = await dispatcher.HandleLineAsync(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-11-25\"}}");
        var initObj = JsonNode.Parse(initRaw!)!.AsObject();
        var instructions = initObj["result"]!["instructions"]!.GetValue<string>();
        Assert.IsTrue(instructions.Contains("untrusted DATA", StringComparison.Ordinal));
        Assert.AreEqual("2025-11-25", initObj["result"]!["protocolVersion"]!.GetValue<string>());

        Assert.IsNull(await dispatcher.HandleLineAsync("{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}"));

        var disabledRaw = await dispatcher.HandleLineAsync(
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"list_recent_clipboard\",\"arguments\":{}}}");
        Assert.IsTrue(JsonNode.Parse(disabledRaw!)!["result"]!["isError"]!.GetValue<bool>());

        backend.IsEnabled = true;
        backend.IsUnlocked = false;
        var lockedRaw = await dispatcher.HandleLineAsync(
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"list_recent_clipboard\",\"arguments\":{}}}");
        Assert.IsTrue(JsonNode.Parse(lockedRaw!)!["result"]!["isError"]!.GetValue<bool>());

        backend.IsUnlocked = true;
        var toolsRo = JsonNode.Parse((await dispatcher.HandleLineAsync("{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/list\"}"))!)!;
        Assert.AreEqual(4, toolsRo["result"]!["tools"]!.AsArray().Count);
        var deniedWrite = await dispatcher.HandleLineAsync(
            "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"write_clipboard_text\",\"arguments\":{\"text\":\"hello\"}}}");
        Assert.IsTrue(JsonNode.Parse(deniedWrite!)!["result"]!["isError"]!.GetValue<bool>());

        backend.AllowWrite = true;
        var okWrite = await dispatcher.HandleLineAsync(
            "{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"tools/call\",\"params\":{\"name\":\"write_clipboard_text\",\"arguments\":{\"text\":\"hello\"}}}");
        Assert.IsFalse(JsonNode.Parse(okWrite!)!["result"]!["isError"]!.GetValue<bool>());
        Assert.AreEqual("hello", backend.LastWrittenText);

        var huge = new string('x', LocalMcpDispatcher.MaxWriteTextBytes + 16);
        var tooBig = await dispatcher.HandleLineAsync(
            $"{{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\",\"params\":{{\"name\":\"write_clipboard_text\",\"arguments\":{{\"text\":\"{huge}\"}}}}}}");
        Assert.IsTrue(JsonNode.Parse(tooBig!)!["result"]!["isError"]!.GetValue<bool>());
    }

    [TestMethod]
    public void UpdateManifestVerifier_VerifiesValidES256RejectsTamperAndBlocksDowngrade()
    {
        using var key = ECDsa.Create(ECCurve.NamedCurves.nistP256);
        var pubPem = key.ExportSubjectPublicKeyInfoPem();

        var fakeSha = Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes("installer-bytes"))).ToLowerInvariant();
        var payload = new UpdateManifestPayload(
            SchemaVersion: 1,
            Channel: "stable",
            Version: "0.2.0",
            PublishedAtUtc: "2026-12-20T00:00:00Z",
            ReleaseNotesUrl: "https://github.com/RyanZhou416/ClipBridge/releases/tag/v0.2.0",
            Artifacts: new[]
            {
                new UpdateArtifact("msi", "ClipBridge-0.2.0-x64.msi", "https://github.com/RyanZhou416/ClipBridge/releases/download/v0.2.0/ClipBridge-0.2.0-x64.msi", 102400, fakeSha),
            });

        var signedJson = UpdateManifestVerifier.SignManifestJson(payload, key, "test-key-1");

        var ok = UpdateManifestVerifier.VerifyManifestJson(signedJson, pubPem, "0.1.0");
        Assert.IsTrue(ok.Valid, ok.Error);
        Assert.IsTrue(ok.IsNewerThanCurrent);
        Assert.AreEqual("0.2.0", ok.Payload!.Version);

        var same = UpdateManifestVerifier.VerifyManifestJson(signedJson, pubPem, "0.2.0");
        Assert.IsTrue(same.Valid);
        Assert.IsFalse(same.IsNewerThanCurrent);
        var older = UpdateManifestVerifier.VerifyManifestJson(signedJson, pubPem, "0.3.0");
        Assert.IsTrue(older.Valid);
        Assert.IsFalse(older.IsNewerThanCurrent);

        var tampered = signedJson.Replace("ClipBridge-0.2.0-x64.msi", "ClipBridge-evil-x64.msi", StringComparison.Ordinal);
        var bad = UpdateManifestVerifier.VerifyManifestJson(tampered, pubPem, "0.1.0");
        Assert.IsFalse(bad.Valid);

        var tmpFile = Path.Combine(Path.GetTempPath(), "cb-art-" + Guid.NewGuid().ToString("N")[..8] + ".bin");
        try
        {
            File.WriteAllBytes(tmpFile, Encoding.UTF8.GetBytes("installer-bytes"));
            Assert.IsTrue(UpdateManifestVerifier.VerifyArtifactSha256(tmpFile, fakeSha));
            Assert.IsFalse(UpdateManifestVerifier.VerifyArtifactSha256(tmpFile, new string('0', 64)));
        }
        finally
        {
            try { File.Delete(tmpFile); } catch (IOException) { }
        }
    }

    private sealed class FakeMcpBackend : ILocalMcpBackend
    {
        public bool IsEnabled
        {
            get; set;
        }
        public bool AllowWrite
        {
            get; set;
        }
        public bool IsUnlocked
        {
            get; set;
        }
        public string? LastWrittenText
        {
            get; private set;
        }

        public JsonObject GetStatus() => new() { ["unlocked"] = IsUnlocked };
        public JsonArray ListRecentClipboard(int limit) => new() { new JsonObject { ["previewText"] = "sample" } };
        public JsonArray SearchClipboard(string query, int limit) => new();
        public JsonArray ListPeers() => new();
        public Task<JsonObject> WriteClipboardTextAsync(string text, CancellationToken cancellationToken)
        {
            LastWrittenText = text;
            return Task.FromResult(new JsonObject { ["ok"] = true });
        }
    }
}
