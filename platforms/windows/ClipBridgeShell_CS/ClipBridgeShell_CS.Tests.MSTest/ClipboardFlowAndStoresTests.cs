using System.Globalization;
using System.Text;

using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class ClipboardFlowAndStoresTests
{
    [TestMethod]
    public async Task IngestAndListAndSearch_AllFourKinds_RoundTrip()
    {
        using var temp = new TempDirectory();
        using var host = ProbeHost.Create(temp, new InMemoryHostKeyStore());
        await host.InitializeAsync(ProbeHost.CreateProfile(ProbeHost.NewProfileId()));
        var history = new HistoryStore();
        var policy = new PolicyStore();
        var content = new ContentStore();
        var awaiter = new CoreFetchAwaiter();
        using var pump = new CoreEventPump(history, policy, content, awaiter);
        host.CoreEventReceived += pump.Enqueue;
        pump.Start();
        var service = new ClipboardIngestionService(host, content, awaiter);

        const string text = "hello clipboard 你好世界";
        const string richPlain = "rich text fallback";
        const string richHtml = "<b>rich</b> 中文测试";
        var imageBytes = new byte[] { 0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4 };
        var fileA = Path.Combine(temp.Root, "alpha.txt");
        var fileB = Path.Combine(temp.Root, "beta.txt");
        await File.WriteAllTextAsync(fileA, "alpha file content", Encoding.UTF8);
        await File.WriteAllTextAsync(fileB, "beta file content", Encoding.UTF8);

        var textOutcome = RequireOutcome(await service.IngestSnapshotAsync(TextSnapshot(text)));
        var richOutcome = RequireOutcome(await service.IngestSnapshotAsync(new ClipboardSnapshot(
            NativeCore.ItemKind.RichText,
            new[] { TextRep(richPlain), HtmlRep(richHtml) },
            "rich 中文测试",
            "rich html 中文测试")));
        var imageOutcome = RequireOutcome(await service.IngestSnapshotAsync(new ClipboardSnapshot(
            NativeCore.ItemKind.Image,
            new[] { BytesRep("image/png", imageBytes) },
            "image preview",
            "image preview")));
        var fileOutcome = RequireOutcome(await service.IngestSnapshotAsync(new ClipboardSnapshot(
            NativeCore.ItemKind.FileList,
            new[] { FileRep(fileA, "alpha.txt"), FileRep(fileB, "beta.txt") },
            "alpha.txt beta.txt",
            "alpha.txt beta.txt")));

        var ids = new[]
        {
            textOutcome.ItemId,
            richOutcome.ItemId,
            imageOutcome.ItemId,
            fileOutcome.ItemId,
        };
        TestWait.Until(
            () => history.GetSnapshot().Count == ids.Length,
            "four ItemAdded events reach HistoryStore");
        foreach (var id in ids)
        {
            Assert.IsNotNull(history.FindById(id), $"HistoryStore must contain {id}");
        }

        AssertDescendingOrder(history.GetSnapshot());

        var listed = await host.ListHistoryAsync(ListQuery());
        Assert.AreEqual(4, listed.Items.Length, "list_history must return all four kinds");
        CollectionAssert.AreEquivalent(ids, listed.Items.Select(item => item.ItemId).ToArray());

        var english = await host.SearchHistoryAsync(Search("clipboard"));
        Assert.AreEqual(1, english.Items.Length, "English trigram search");
        Assert.AreEqual(textOutcome.ItemId, english.Items[0].ItemId);
        var chineseTrigram = await host.SearchHistoryAsync(Search("你好世"));
        Assert.AreEqual(1, chineseTrigram.Items.Length, "CJK trigram search");
        Assert.AreEqual(textOutcome.ItemId, chineseTrigram.Items[0].ItemId);
        var shortChinese = await host.SearchHistoryAsync(Search("中文"));
        Assert.AreEqual(1, shortChinese.Items.Length, "two-scalar CJK fallback search");
        Assert.AreEqual(richOutcome.ItemId, shortChinese.Items[0].ItemId);
        var shortEnglish = await host.SearchHistoryAsync(Search("al"));
        Assert.AreEqual(1, shortEnglish.Items.Length, "two-character fallback search");
        Assert.AreEqual(fileOutcome.ItemId, shortEnglish.Items[0].ItemId);

        var pin = await host.SetItemPinnedAsync(textOutcome.ItemId, true);
        Assert.IsTrue(pin.Pinned, "pin outcome");
        Assert.IsTrue(pin.Changed, "pin must report a change");
        TestWait.Until(
            () => history.FindById(textOutcome.ItemId)?.Pinned == true,
            "ItemUpdated from pin reaches HistoryStore");
        var pinnedOnly = await host.SearchHistoryAsync(Search("clipboard", pinnedOnly: true));
        Assert.AreEqual(1, pinnedOnly.Items.Length, "pinned-only search");

        var deleted = await host.DeleteItemAsync(imageOutcome.ItemId);
        Assert.IsFalse(deleted.AlreadyDeleted, "delete outcome");
        TestWait.Until(
            () => history.FindById(imageOutcome.ItemId) is null,
            "ItemDeleted reaches HistoryStore");
        Assert.AreEqual(3, history.GetSnapshot().Count, "deleted item must leave the projection");

        history.Clear();
        Assert.AreEqual(0, history.GetSnapshot().Count, "Clear empties the projection");
        await history.ReconcileAsync(host, 50);
        Assert.AreEqual(3, history.GetSnapshot().Count, "ReconcileAsync restores the first page");
        AssertDescendingOrder(history.GetSnapshot());

        var afterDelete = await host.ListHistoryAsync(ListQuery());
        Assert.AreEqual(3, afterDelete.Items.Length);
        var imageSearch = await host.SearchHistoryAsync(Search("image"));
        Assert.AreEqual(0, imageSearch.Items.Length, "deleted item must not match search");

        await pump.StopAndDrainAsync();
        await host.ShutdownAsync();
    }

    [TestMethod]
    public async Task SoftLimitExceeded_ConfirmAndCancel_LeaseLifecycle()
    {
        using var temp = new TempDirectory();
        using var host = ProbeHost.Create(temp, new InMemoryHostKeyStore());
        await host.InitializeAsync(ProbeHost.CreateProfile(ProbeHost.NewProfileId()));
        var content = new ContentStore();
        var awaiter = new CoreFetchAwaiter();
        var service = new ClipboardIngestionService(host, content, awaiter);

        var limits = host.GetPolicy().Limits with { SoftTextBytes = 64 };
        var patched = await host.UpdatePolicyAsync(new NativeCore.PolicyPatch(
            Capture: null,
            Limits: limits,
            History: null,
            Cache: null,
            Search: null,
            Transfer: null,
            Trust: null,
            Sync: null,
            Peers: null,
            Network: null,
            LogLevel: null));
        Assert.AreEqual(64UL, patched.Limits.SoftTextBytes, "soft text limit must be patched");

        var payload = "over-soft-limit-payload-" + new string('x', 200);
        var first = await service.IngestSnapshotAsync(TextSnapshot(payload));
        Assert.IsNull(first.Outcome, "soft limit must not return an outcome");
        Assert.IsNull(first.DeniedCode, "soft limit is pending, not a denial");
        Assert.IsNotNull(first.PendingSoftLimit, "soft limit must surface as pending");
        var pending = first.PendingSoftLimit!;
        Assert.AreEqual(64UL, pending.LimitBytes);
        Assert.IsTrue(pending.ActualBytes > 64UL, "actual bytes must exceed the soft limit");
        Assert.AreEqual(1, pending.LeaseIds.Count, "one ingest lease must be retained");
        Assert.AreEqual(1u, host.GetHealthSnapshot().ActiveIngestLeases, "lease must stay open");

        service.CancelPendingSoftLimit(pending);
        Assert.AreEqual(0u, host.GetHealthSnapshot().ActiveIngestLeases, "cancel must release the lease");
        service.CancelPendingSoftLimit(pending);
        Assert.AreEqual(0u, host.GetHealthSnapshot().ActiveIngestLeases, "cancel must be idempotent");

        var second = await service.IngestSnapshotAsync(TextSnapshot(payload));
        Assert.IsNotNull(second.PendingSoftLimit, "second soft-limit rejection");
        var confirmed = await service.ConfirmSoftLimitAsync(second.PendingSoftLimit!);
        Assert.IsNull(confirmed.PendingSoftLimit, "confirm must resolve the pending state");
        Assert.IsNull(confirmed.DeniedCode, "confirm must not be denied");
        Assert.IsNotNull(confirmed.Outcome, "confirm must return an outcome");
        Assert.IsTrue(confirmed.Outcome!.OverSoftLimit, "confirmed ingest is over the soft limit");
        Assert.AreEqual(0u, host.GetHealthSnapshot().ActiveIngestLeases, "confirm consumes the lease");

        await host.ShutdownAsync();
    }

    [TestMethod]
    public async Task FileListExportLease_MaterializeAndRelease_AndReadLeaseImmediateRelease()
    {
        using var temp = new TempDirectory();
        using var host = ProbeHost.Create(temp, new InMemoryHostKeyStore());
        await host.InitializeAsync(ProbeHost.CreateProfile(ProbeHost.NewProfileId()));
        var history = new HistoryStore();
        var content = new ContentStore();
        var awaiter = new CoreFetchAwaiter();
        using var pump = new CoreEventPump(history, new PolicyStore(), content, awaiter);
        host.CoreEventReceived += pump.Enqueue;
        pump.Start();
        var service = new ClipboardIngestionService(host, content, awaiter);

        const string text = "clipboard read lease payload";
        var textOutcome = RequireOutcome(await service.IngestSnapshotAsync(TextSnapshot(text)));
        var textItem = RequireItem(history, textOutcome.ItemId);
        var prepared = await service.PrepareClipboardWriteAsync(textItem);
        Assert.AreEqual(text, prepared.PlainText, "prepared text");
        Assert.IsNull(prepared.HtmlFragment);
        Assert.IsNull(prepared.ImageBytes);
        Assert.IsNull(prepared.ExportLease);
        Assert.AreEqual(0u, host.GetHealthSnapshot().ActiveReadLeases, "text read lease must be released");
        Assert.AreEqual(0u, host.GetHealthSnapshot().ActiveIngestLeases, "ingest leases must be consumed");
        Assert.AreEqual(
            ContentTransferState.Ready,
            content.GetState(textItem, 0).State,
            "prepared text must be Ready");

        var fileA = Path.Combine(temp.Root, "one.txt");
        var fileB = Path.Combine(temp.Root, "two.txt");
        await File.WriteAllTextAsync(fileA, "file one contents", Encoding.UTF8);
        await File.WriteAllTextAsync(fileB, "file two contents", Encoding.UTF8);
        var fileOutcome = RequireOutcome(await service.IngestSnapshotAsync(new ClipboardSnapshot(
            NativeCore.ItemKind.FileList,
            new[] { FileRep(fileA, "one.txt"), FileRep(fileB, "two.txt") },
            "one.txt two.txt",
            "one.txt two.txt")));
        var fileItem = RequireItem(history, fileOutcome.ItemId);
        var exportPayload = await service.PrepareClipboardWriteAsync(fileItem);
        Assert.IsNotNull(exportPayload.ExportLease, "file list must return an export lease");
        Assert.IsNull(exportPayload.PlainText);
        Assert.IsNull(exportPayload.HtmlFragment);
        Assert.IsNull(exportPayload.ImageBytes);
        var export = exportPayload.ExportLease!;
        Assert.AreEqual(2, export.Files.Length, "export must contain both files");
        Assert.AreEqual(
            ContentTransferState.Ready,
            content.GetState(fileItem, 0).State,
            "a local file representation derives as Ready");
        var exportDir = Path.GetDirectoryName(export.Files[0].ExportedPath);
        Assert.IsNotNull(exportDir, "exported file must have a directory");
        Assert.IsTrue(Directory.Exists(exportDir), "export directory must exist");
        foreach (var file in export.Files)
        {
            Assert.IsTrue(File.Exists(file.ExportedPath), "exported file must exist");
            var expected = file.RelName == "one.txt" ? "file one contents" : "file two contents";
            Assert.AreEqual(expected, await File.ReadAllTextAsync(file.ExportedPath, Encoding.UTF8));
        }

        Assert.AreEqual(0u, host.GetHealthSnapshot().ActiveReadLeases, "export is not a read lease");
        host.ReleaseExport(export.ExportId);
        Assert.IsFalse(Directory.Exists(exportDir), "ReleaseExport removes the export directory");
        host.ReleaseExport(export.ExportId);

        await pump.StopAndDrainAsync();
        await host.ShutdownAsync();
    }

    [TestMethod]
    public void CfHtmlFormat_Utf8ByteOffsets_AndEchoGuard_RoundTrip()
    {
        const string fragment = "<b>你好</b> 😀 <i>clip</i>";
        var payload = CfHtmlFormat.Format(fragment);
        var fragmentBytes = Encoding.UTF8.GetBytes(fragment);
        Assert.IsTrue(fragmentBytes.Length > fragment.Length, "fixture must be multi-byte UTF-8");

        var startHtml = ReadOffset(payload, "StartHTML:");
        var endHtml = ReadOffset(payload, "EndHTML:");
        var startFragment = ReadOffset(payload, "StartFragment:");
        var endFragment = ReadOffset(payload, "EndFragment:");
        Assert.AreEqual(97L, startHtml, "the 8-digit header is 97 bytes");
        Assert.AreEqual((long)payload.Length, endHtml, "EndHTML must be the total byte length");
        Assert.AreEqual((long)payload.AsSpan().IndexOf("<html>"u8), startHtml, "StartHTML must be the byte offset of <html>");
        Assert.IsTrue(startFragment > startHtml, "fragment must follow the HTML start");
        Assert.AreEqual((long)fragmentBytes.Length, endFragment - startFragment, "fragment span uses UTF-8 bytes");
        Assert.IsTrue(
            payload.AsSpan((int)startFragment - 20, 20).SequenceEqual("<!--StartFragment-->"u8),
            "StartFragment must point just past the start marker");
        Assert.IsTrue(
            payload.AsSpan((int)endFragment, 18).SequenceEqual("<!--EndFragment-->"u8),
            "EndFragment must point at the end marker");
        Assert.IsTrue(
            payload.AsSpan((int)startFragment, fragmentBytes.Length).SequenceEqual(fragmentBytes),
            "fragment bytes must round-trip");
        Assert.AreEqual(fragment, CfHtmlFormat.TryExtractFragment(payload));

        Assert.IsNull(CfHtmlFormat.TryExtractFragment(ReadOnlySpan<byte>.Empty), "empty payload");
        Assert.IsNull(
            CfHtmlFormat.TryExtractFragment(Encoding.UTF8.GetBytes(
                "Version:0.9\r\nStartFragment:0000000200\r\nEndFragment:0000000210\r\n<html>")),
            "out-of-range offsets must be rejected");

        var guard = new ClipboardEchoGuard(TimeSpan.FromMilliseconds(250));
        Assert.IsFalse(guard.ShouldSuppress(7, "unseen"), "baseline");
        guard.RecordWriteSequence(41, "fp-alpha");
        Assert.IsTrue(guard.ShouldSuppress(41), "recorded sequence is suppressed");
        Assert.IsTrue(guard.ShouldSuppress(0, "fp-alpha"), "recorded fingerprint is suppressed");
        Assert.IsFalse(guard.ShouldSuppress(42, "fp-beta"), "foreign sequence is not suppressed");
        using (guard.BeginManagedWrite("fp-beta"))
        {
            Assert.IsTrue(guard.ShouldSuppress(999, "unrelated"), "in-flight write suppresses every change");
        }

        Assert.IsTrue(guard.ShouldSuppress(0, "fp-beta"), "fingerprint survives the write scope");
        TestWait.Until(
            () => !guard.ShouldSuppress(41)
                && !guard.ShouldSuppress(0, "fp-alpha")
                && !guard.ShouldSuppress(0, "fp-beta"),
            "echo suppression window expires");
        using (guard.BeginManagedWrite())
        {
        }

        Assert.IsFalse(
            guard.ShouldSuppress(4242, "after-normal"),
            "a normal write only suppresses its recorded tokens");
        using (guard.BeginManagedWrite(internalOnly: true))
        {
        }

        Assert.IsTrue(
            guard.ShouldSuppress(123, "brand-new"),
            "internal-only writes suppress any change for the window");
        TestWait.Until(
            () => !guard.ShouldSuppress(123, "brand-new"),
            "internal-only suppression expires");
    }

    [TestMethod]
    public async Task PolicyUpdated_DrivesPolicyStoreCaptureEnabled()
    {
        using var temp = new TempDirectory();
        using var host = ProbeHost.Create(temp, new InMemoryHostKeyStore());
        await host.InitializeAsync(ProbeHost.CreateProfile(ProbeHost.NewProfileId()));
        var history = new HistoryStore();
        var policy = new PolicyStore();
        var content = new ContentStore();
        var awaiter = new CoreFetchAwaiter();
        using var pump = new CoreEventPump(history, policy, content, awaiter);
        host.CoreEventReceived += pump.Enqueue;
        pump.Start();
        var service = new ClipboardIngestionService(host, content, awaiter);

        Assert.IsNull(policy.Current, "policy is unknown before the first refresh");
        Assert.IsTrue(policy.CaptureEnabled, "capture defaults to enabled while unknown");
        policy.RefreshFromHost(host);
        Assert.IsNotNull(policy.Current, "RefreshFromHost must load the snapshot");
        Assert.IsTrue(policy.CaptureEnabled, "default capture is enabled");

        var updated = await host.UpdatePolicyAsync(CapturePatch(false));
        Assert.IsFalse(updated.Capture.Enabled, "update_policy must disable capture");
        TestWait.Until(
            () => !policy.CaptureEnabled,
            "PolicyUpdated drives PolicyStore.CaptureEnabled");
        Assert.IsNotNull(policy.Current);
        Assert.IsFalse(policy.Current!.Capture.Enabled, "PolicyStore must hold the updated snapshot");

        var denied = await service.IngestSnapshotAsync(TextSnapshot("capture disabled payload"));
        Assert.IsNull(denied.Outcome, "capture-disabled ingest must be denied");
        Assert.IsNull(denied.PendingSoftLimit);
        Assert.AreEqual<NativeCore.CoreErrorCode?>(
            NativeCore.CoreErrorCode.PolicyDenied,
            denied.DeniedCode,
            "capture-disabled ingest must report PolicyDenied");
        Assert.IsFalse(string.IsNullOrEmpty(denied.ErrorMessage), "denial reason must be present");
        Assert.AreEqual(0u, host.GetHealthSnapshot().ActiveIngestLeases, "denied ingest must release leases");

        await pump.StopAndDrainAsync();
        await host.ShutdownAsync();
    }

    private static NativeCore.IngestOutcome RequireOutcome(IngestSnapshotResult result)
    {
        Assert.IsNull(result.PendingSoftLimit, "unexpected soft-limit confirmation");
        Assert.IsNull(result.DeniedCode, "unexpected ingest denial");
        Assert.IsNotNull(result.Outcome, "ingest must return an outcome");
        return result.Outcome!;
    }

    private static NativeCore.HistoryItem RequireItem(HistoryStore history, string itemId)
    {
        TestWait.Until(() => history.FindById(itemId) is not null, $"HistoryStore item {itemId}");
        return history.FindById(itemId)!;
    }

    private static void AssertDescendingOrder(IReadOnlyList<NativeCore.HistoryItem> items)
    {
        for (var index = 1; index < items.Count; index++)
        {
            var older = items[index - 1];
            var newer = items[index];
            Assert.IsTrue(
                older.SortTsMs > newer.SortTsMs
                    || (older.SortTsMs == newer.SortTsMs
                        && string.CompareOrdinal(older.ItemId, newer.ItemId) > 0),
                "HistoryStore must order by (SortTsMs DESC, ItemId DESC)");
        }
    }

    private static long ReadOffset(byte[] payload, string key)
    {
        var header = Encoding.ASCII.GetString(payload, 0, Math.Min(payload.Length, 512));
        var index = header.IndexOf(key, StringComparison.Ordinal);
        Assert.IsTrue(index >= 0, $"missing {key}");
        var start = index + key.Length;
        Assert.IsTrue(start + 8 <= header.Length, "offset field is truncated");
        return long.Parse(header.AsSpan(start, 8), NumberStyles.None, CultureInfo.InvariantCulture);
    }

    private static SnapshotRepresentation TextRep(string text) =>
        new("text/plain", null, Encoding.UTF8.GetBytes(text), null);

    private static SnapshotRepresentation HtmlRep(string html) =>
        new("text/html", null, Encoding.UTF8.GetBytes(html), null);

    private static SnapshotRepresentation BytesRep(string mime, byte[] bytes) =>
        new(mime, null, bytes, null);

    private static SnapshotRepresentation FileRep(string path, string relName) =>
        new("text/plain", relName, null, path);

    private static ClipboardSnapshot TextSnapshot(string text) =>
        new(
            NativeCore.ItemKind.Text,
            new[] { new SnapshotRepresentation("text/plain", null, Encoding.UTF8.GetBytes(text), null) },
            text,
            text);

    private static NativeCore.HistoryQuery ListQuery(uint limit = 50) =>
        new(null, limit, null, null, null, false, null, null);

    private static NativeCore.SearchQuery Search(string query, bool pinnedOnly = false) =>
        new(query, null, null, null, pinnedOnly, null, null, null, 50, null);

    private static NativeCore.PolicyPatch CapturePatch(bool enabled) =>
        new(
            Capture: new NativeCore.CapturePolicy(enabled, 128),
            Limits: null,
            History: null,
            Cache: null,
            Search: null,
            Transfer: null,
            Trust: null,
            Sync: null,
            Peers: null,
            Network: null,
            LogLevel: null);
}
