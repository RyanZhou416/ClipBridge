using System.Collections;
using System.Text.Json;
using ClipBridgeShell_CS.Views;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class LogDocumentPublishPlanTests
{
    [TestMethod]
    public async Task PreparePublish_InitialAndReplacementPreserveWireVersionAndUtf16Offsets()
    {
        var input = new[] { "首条😀", "next" };
        var initial = await LogDocumentHost.PreparePublishAsync(
            new("session", 0, 0, []), new LogDocumentInitial(input, "zh-CN", "dark"), CancellationToken.None);
        using var initJson = JsonDocument.Parse(initial.Json);
        var init = initJson.RootElement;
        Assert.AreEqual("init", init.GetProperty("type").GetString());
        Assert.AreEqual(1, init.GetProperty("version").GetInt32());
        Assert.AreEqual("首条😀", init.GetProperty("lines")[0].GetString());
        Assert.AreEqual(9, initial.Pending.ExpectedChars);
        input[0] = "must not mutate the already prepared snapshot";
        Assert.AreEqual("首条😀", initial.Pending.ResultLines[0]);

        var replace = await LogDocumentHost.PreparePublishAsync(
            new("session", 1, 2, initial.Pending.ResultLines),
            new LogDocumentReplace(["English", "中文"], Follow: false, Live: false,
                AnchorLine: 2, AnchorOffset: 7.5, Locale: "en-US", Theme: "light"), CancellationToken.None);
        using var replaceJson = JsonDocument.Parse(replace.Json);
        var json = replaceJson.RootElement;
        Assert.AreEqual(1, json.GetProperty("baseVersion").GetInt32());
        Assert.AreEqual(2, json.GetProperty("version").GetInt32());
        Assert.AreEqual(2, json.GetProperty("anchorLine").GetInt32());
        Assert.AreEqual(7.5, json.GetProperty("anchorOffset").GetDouble());
        Assert.IsFalse(json.GetProperty("follow").GetBoolean());
        Assert.AreEqual("light", json.GetProperty("theme").GetString());
        Assert.AreEqual(10, replace.Pending.ExpectedChars);
    }

    [TestMethod]
    public async Task PreparePublish_PatchSendsOnlyDeltaAndKeepsAppliedSnapshotIntact()
    {
        var applied = new[] { "drop", "保留" };
        var plan = await LogDocumentHost.PreparePublishAsync(
            new("session", 4, 2, applied), new LogDocumentPatch(1, ["new 😀"], Live: true), CancellationToken.None);
        using var doc = JsonDocument.Parse(plan.Json);
        var json = doc.RootElement;
        Assert.AreEqual("patch", json.GetProperty("type").GetString());
        Assert.AreEqual(4, json.GetProperty("baseVersion").GetInt32());
        Assert.AreEqual(5, json.GetProperty("version").GetInt32());
        Assert.AreEqual(1, json.GetProperty("removeHead").GetInt32());
        Assert.AreEqual(1, json.GetProperty("append").GetArrayLength());
        Assert.AreEqual("new 😀", json.GetProperty("append")[0].GetString());
        CollectionAssert.AreEqual(new[] { "drop", "保留" }, applied);
        CollectionAssert.AreEqual(new[] { "保留", "new 😀" }, plan.Pending.ResultLines);
        Assert.AreEqual(9, plan.Pending.ExpectedChars);
    }

    [TestMethod]
    public async Task PreparePublish_ReadsLinesOnTheThreadPool()
    {
        await LogDocumentHost.PreparePublishAsync(new("session", 0, 0, []),
            new LogDocumentInitial(new ThreadPoolLines(), "en-US", "light"), CancellationToken.None);
    }

    private sealed class ThreadPoolLines : IReadOnlyList<string>
    {
        public int Count => 1;

        public string this[int index]
        {
            get
            {
                Assert.IsTrue(Thread.CurrentThread.IsThreadPoolThread);
                return "worker";
            }
        }

        public IEnumerator<string> GetEnumerator()
        {
            yield return this[0];
        }

        IEnumerator IEnumerable.GetEnumerator() => GetEnumerator();
    }

    [TestMethod]
    public async Task PreparePublish_RejectsInvalidLineAndDoesNotPlanWhenAlreadyCancelled()
    {
        await Assert.ThrowsExactlyAsync<ArgumentException>(() => LogDocumentHost.PreparePublishAsync(
            new("session", 0, 0, []), new LogDocumentInitial(["not\na preview"], "en-US", "light"), CancellationToken.None));
        using var cancelled = new CancellationTokenSource();
        cancelled.Cancel();
        await Assert.ThrowsAsync<OperationCanceledException>(() => LogDocumentHost.PreparePublishAsync(
            new("session", 0, 0, []), new LogDocumentInitial(["valid"], "en-US", "light"), cancelled.Token));
    }
}
