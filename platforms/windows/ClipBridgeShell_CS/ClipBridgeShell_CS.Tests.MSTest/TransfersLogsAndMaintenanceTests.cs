using System.Text;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;

using NativeCore = global::ClipBridge.Native.Core;
using NativeLog = global::ClipBridge.Native.LogStore;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class TransfersLogsAndMaintenanceTests
{
    [TestMethod]
    public async Task DirectedTransfer_TwoNodes_AcceptTransferAndVerifyDestinationFile()
    {
        var accountUid = "transfer-" + Guid.NewGuid().ToString("N")[..12];
        using var sourceDir = new TempDirectory();
        using var downloadDir = new TempDirectory();
        await using var sender = await TestNode.StartAsync("tx-sender", accountUid);
        await using var receiver = await TestNode.StartAsync("tx-receiver", accountUid, downloadDir.Root);
        await PairAsync(sender, receiver);
        var payload = new byte[40 * 1024];
        for (var index = 0; index < payload.Length; index++)
        {
            payload[index] = (byte)((index * 31 + 17) & 0xff);
        }

        var sourcePath = Path.Combine(sourceDir.Root, "payload.bin");
        File.WriteAllBytes(sourcePath, payload);
        string? approvalTaskId = null;
        receiver.Transfers.IncomingApprovalRequested += (_, task) =>
        {
            if (task.Direction == NativeCore.TransferDirection.Incoming)
            {
                Volatile.Write(ref approvalTaskId, task.TaskId);
            }
        };

        var taskId = await sender.Host.CreateTransferTaskAsync(new NativeCore.CreateTransferTaskRequest(
            receiver.EndpointId, new[] { new NativeCore.TransferSource(sourcePath, "payload.bin") }));
        Assert.IsFalse(string.IsNullOrEmpty(taskId), "CreateTransferTaskAsync must return a task id");
        TestWait.Until(
            () => string.Equals(Volatile.Read(ref approvalTaskId), taskId, StringComparison.Ordinal),
            "receiver IncomingApprovalRequested for the new incoming task",
            timeoutMs: 30_000);
        TestWait.Until(
            () => receiver.Transfers.GetPendingIncomingApprovals().Any(task => task.TaskId == taskId),
            "TransferStore exposes the pending incoming approval",
            timeoutMs: 10_000);
        Assert.AreEqual(1, receiver.Transfers.GetPendingIncomingApprovals().Count, "one pending approval expected");

        var reconciled = new TransferStore();
        var reconcileApprovals = 0;
        reconciled.IncomingApprovalRequested += (_, _) => reconcileApprovals++;
        await reconciled.ReconcileAsync(receiver.Host);
        Assert.AreEqual(1, reconcileApprovals, "ReconcileAsync must announce a new awaiting task");

        var accepted = await receiver.Host.ControlTransferTaskAsync(taskId, NativeCore.TransferControlAction.Accept);
        Assert.AreEqual(taskId, accepted.TaskId);
        var doneSender = await WaitForTaskAsync(sender.Host, taskId, NativeCore.TransferTaskState.Completed, 120_000);
        var doneReceiver = await WaitForTaskAsync(receiver.Host, taskId, NativeCore.TransferTaskState.Completed, 120_000);
        Assert.AreEqual(1u, doneSender.FilesDone);
        Assert.AreEqual((ulong)payload.Length, doneSender.BytesDone);
        Assert.AreEqual(1u, doneReceiver.FilesDone);
        Assert.AreEqual((ulong)payload.Length, doneReceiver.BytesDone);
        var destination = Path.Combine(downloadDir.Root, "payload.bin");
        TestWait.Until(() => File.Exists(destination), "received file materializes in the download dir", timeoutMs: 15_000);
        CollectionAssert.AreEqual(payload, File.ReadAllBytes(destination), "received bytes must match the source file");
        await receiver.Transfers.ReconcileAsync(receiver.Host);
        var stored = receiver.Transfers.FindById(taskId)!;
        Assert.IsNotNull(stored, "reconciled store must contain the completed task");
        Assert.AreEqual((NativeCore.TransferTaskState.Completed, 0), (stored.State, receiver.Transfers.GetPendingIncomingApprovals().Count), "task must be completed and the approval cleared");
    }

    [TestMethod]
    public async Task DataBackup_And_IdentityBundle_ExportAndRestore_EndToEnd()
    {
        var accountUid = "maint-" + Guid.NewGuid().ToString("N")[..12];
        const string backupPassphrase = "backup-passphrase-2026!";
        const string bundlePassphrase = "Xk9!mQ2#vL7@pR4&";
        using var workspace = new TempDirectory();
        var backupDir = Path.Combine(workspace.Root, "backup");
        var bundleFile = Path.Combine(workspace.Root, "migration.cbid");
        await using var source = await TestNode.StartAsync("maint-source", accountUid);
        var sourceEndpointId = source.EndpointId;
        var itemId = await IngestTextAsync(source, "backup-roundtrip-payload-2026");

        var backupReceipt = await source.Host.ExportDataBackupAsync(
            new NativeCore.ExportBackupRequest(backupDir, true, backupPassphrase));
        Assert.AreEqual(backupDir, backupReceipt.DestinationDir);
        Assert.IsTrue(backupReceipt.FilesWritten >= 2, "backup must contain state.db and manifest");
        Assert.IsTrue(backupReceipt.BlobsIncluded >= 1, "backup must include the ingested text blob");
        Assert.AreEqual(64, backupReceipt.ManifestBlake3Hex.Length);

        var bundleReceipt = await source.Host.ExportIdentityBundleAsync(
            new NativeCore.ExportIdentityRequest(bundleFile, bundlePassphrase));
        Assert.AreEqual(bundleFile, bundleReceipt.DestinationFile);
        Assert.IsTrue(bundleReceipt.BytesWritten > 0UL);
        Assert.IsTrue(bundleReceipt.BlobsIncluded >= 1, "identity bundle must include the profile blob");
        Assert.AreEqual(64, bundleReceipt.ManifestBlake3Hex.Length);
        source.Host.OnHostSignal(NativeCore.HostSignal.SystemSleep);
        source.Host.OnHostSignal(NativeCore.HostSignal.SystemWake);
        Assert.AreEqual(CoreState.Ready, source.Host.State);

        await using var restoreTarget = await TestNode.StartAsync("maint-restore", accountUid);
        var restoreProfileId = restoreTarget.ProfileId;
        var restoreReceipt = await restoreTarget.Host.RestoreDataBackupAsync(
            new NativeCore.RestoreBackupRequest(backupDir, backupPassphrase));
        Assert.AreEqual(restoreProfileId, restoreReceipt.ProfileId);
        Assert.IsTrue(restoreReceipt.RestartRequired);
        await restoreTarget.RestartCoreAsync();
        await restoreTarget.History.ReconcileAsync(restoreTarget.Host);
        Assert.IsNotNull(restoreTarget.History.FindById(itemId), "restored profile must unlock and expose the item");
        Assert.AreNotEqual(sourceEndpointId, restoreTarget.EndpointId, "data backup restore keeps the target DeviceKey");

        await using var identityTarget = await TestNode.StartAsync("maint-identity", accountUid);
        var identityProfileId = identityTarget.ProfileId;
        var importReceipt = await identityTarget.Host.ImportIdentityBundleAsync(
            new NativeCore.ImportIdentityRequest(bundleFile, bundlePassphrase));
        Assert.AreEqual(identityProfileId, importReceipt.ProfileId);
        Assert.IsTrue(importReceipt.RestartRequired);
        await identityTarget.RestartCoreAsync();
        Assert.AreEqual(sourceEndpointId, identityTarget.EndpointId, "identity bundle import preserves the DeviceKey");
        await identityTarget.History.ReconcileAsync(identityTarget.Host);
        Assert.IsNotNull(identityTarget.History.FindById(itemId), "imported identity bundle carries the item");
    }

    [TestMethod]
    public void LogDocumentProjection_And_CsvExport_HandleIncrementalSelectionAndSanitization()
    {
        Assert.AreEqual("a  b cdefgh", LogDocumentProjection.SanitizeLine("a\r\nb\tc\u0001d\u2028e\u2029f\u007fg\u0085h"));
        Assert.AreEqual("(empty)", LogDocumentProjection.SanitizeLine("\u0000\u0001\u007f"));
        Assert.AreEqual(1024, LogDocumentProjection.SanitizeLine(new string('x', 1100)).Length);
        var pairTruncated = LogDocumentProjection.SanitizeLine(new string('a', 1023) + "\U0001F600b");
        Assert.AreEqual(1023, pairTruncated.Length, "truncation must drop a split surrogate pair");
        Assert.IsFalse(char.IsHighSurrogate(pairTruncated[^1]));
        Assert.AreEqual((1, 5000, 1024), (LogDocumentProjection.ProtocolVersion, LogDocumentProjection.MaxDocumentLines, LogDocumentProjection.MaxLineLength));

        var formatted = LogDocumentProjection.FormatLine(
            LogEntry(7, "line1\r\nline2\tend", NativeLog.StoreLogLevel.Warn, NativeLog.StoreLogSource.HostILogger, "ClipBoard.Mod"));
        StringAssert.Contains(formatted, "] [WARN] [HOSTILOGGER] ClipBoard.Mod: line1  line2 end");
        Assert.IsTrue(formatted.IndexOfAny(new[] { '\r', '\n' }) < 0 && formatted.Length <= LogDocumentProjection.MaxLineLength);

        var projection = new LogDocumentProjection();
        var initial = Enumerable.Range(1, 5005).Reverse().Select(logId => LogEntry(logId, "message-" + logId)).ToList();
        var lines = projection.Replace(initial);
        Assert.AreEqual(5000, lines.Length);
        Assert.AreEqual(5000, projection.Entries.Count);
        Assert.AreEqual(6, projection.Entries[0].LogId, "Replace must sort ascending and keep the newest 5000");
        Assert.AreEqual(5005, projection.Entries[^1].LogId);
        Assert.AreEqual(5005, projection.LastLogId);
        CollectionAssert.AreEqual(projection.Entries.Select(entry => entry.DisplayLine).ToArray(), lines, "Replace must align lines with Entries");
        Assert.IsTrue(lines.All(line => line.Length > 0 && line.Length <= LogDocumentProjection.MaxLineLength && LogDocumentProjection.SanitizeLine(line) == line), "every projected line must satisfy the editor protocol");

        var newer = Enumerable.Range(5006, 10).Select(logId => LogEntry(logId, "message-" + logId)).ToList();
        var (removeHead, appendLines) = projection.AppendIncremental(newer);
        Assert.AreEqual(10, removeHead);
        Assert.AreEqual(10, appendLines.Length);
        Assert.AreEqual(5000, projection.Entries.Count);
        Assert.AreEqual(16, projection.Entries[0].LogId);
        Assert.AreEqual(5015, projection.Entries[^1].LogId);
        Assert.AreEqual(5015, projection.LastLogId);
        Assert.AreEqual(projection.Entries[4990].DisplayLine, appendLines[0]);
        Assert.AreEqual(projection.Entries[4999].DisplayLine, appendLines[^1]);
        var (staleRemove, staleAppend) = projection.AppendIncremental(new[] { LogEntry(5, "stale"), LogEntry(5015, "duplicate") });
        Assert.AreEqual((0, 0), (staleRemove, staleAppend.Length));
        Assert.AreEqual(5015, projection.LastLogId);

        var selection = new LogDocumentProjection();
        var selectionLines = selection.Replace(new[] { LogEntry(1, "alpha"), LogEntry(2, "beta"), LogEntry(3, "gamma") });
        var line2Start = selectionLines[0].Length + 1;
        var line3Start = line2Start + selectionLines[1].Length + 1;
        var spanning = selection.ResolveSelection(line2Start + 2, line3Start + 3);
        CollectionAssert.AreEqual(new long[] { 2, 3 }, spanning.Select(entry => entry.LogId).ToArray());
        var caretAtLine2 = selection.ResolveSelection(0, 0, line2Start);
        Assert.AreEqual((1, 2L), (caretAtLine2.Count, caretAtLine2[0].LogId), "pointerOffset at a line start selects that line");
        var caretAtLine1End = selection.ResolveSelection(0, 0, line2Start - 1);
        Assert.AreEqual(1, caretAtLine1End[0].LogId, "pointerOffset at a line end selects the previous line");
        Assert.AreEqual(0, selection.ResolveSelection(0, 0).Count, "empty selection without pointer has no records");
        var exactLine2 = selection.ResolveSelection(line2Start, line2Start + selectionLines[1].Length);
        Assert.AreEqual((1, 2L), (exactLine2.Count, exactLine2[0].LogId));

        var document = string.Join("\n", selectionLines);
        var selectionStart = line2Start + 2;
        var selectionEnd = line3Start + 3;
        Assert.AreEqual(document.Substring(selectionStart, selectionEnd - selectionStart), selection.ExtractSelectionText(selectionStart, selectionEnd));
        Assert.AreEqual(document, selection.ExtractSelectionText(-5, int.MaxValue));
        Assert.AreEqual(string.Empty, selection.ExtractSelectionText(5, 2));

        var sample = new[] { LogEntry(1, "alpha"), LogEntry(2, "beta\nnext") };
        Assert.AreEqual(2, LogDocumentProjection.FormatFullRecords(sample).Split('\n').Length);
        Assert.AreEqual("alpha\nbeta\nnext", LogDocumentProjection.FormatMessagesOnly(sample));

        var csv = LogExportFormatter.FormatCsv(new[]
        {
            new NativeLog.StoredLogEntry(1, 1_700_000_000_001, NativeLog.StoreLogLevel.Info, NativeLog.StoreLogSource.Core,
                "mod,one", null, null, "he said \"hi\", ok", "{\"k\":\"v\"}"),
            new NativeLog.StoredLogEntry(2, 1_700_000_000_002, NativeLog.StoreLogLevel.Warn, NativeLog.StoreLogSource.HostILogger,
                "mod", "tr-1", "prof-1", "line1\nline2", null),
        });
        var csvLines = csv.Split("\r\n");
        Assert.AreEqual("log_id,ts_ms,level,source,module,trace_id,profile_id,message,fields_json", csvLines[0]);
        Assert.AreEqual("1,1700000000001,Info,Core,\"mod,one\",,,\"he said \"\"hi\"\", ok\",\"{\"\"k\"\":\"\"v\"\"}\"", csvLines[1]);
        Assert.AreEqual("2,1700000000002,Warn,HostILogger,mod,tr-1,prof-1,\"line1\nline2\",", csvLines[2]);

        var endpointId = new string('a', 64);
        var stats = new NativeLog.LogStats(TotalRows: 1234, DbBytes: 4096, DroppedTotal: 7, FlushFailures: 1);
        var summary = LogExportFormatter.BuildDiagnosticsSummary("0.1.0", "profile-abc", endpointId, "Ready", BuildDiagnosticsPolicy(), stats);
        foreach (var expected in new[] { "app_version: 0.1.0", "profile_id: profile-abc", "core_state: Ready", "network: mdns=on, relay=custom", "download_dir: ClipBridge", "hard_limits: text=16 MiB, image=256 MiB, file_total=2 GiB", "log_stats: rows=1234, dropped=7", "endpoint_id: aaaaaaaa..." })
        {
            StringAssert.Contains(summary, expected);
        }

        Assert.IsFalse(summary.Contains(endpointId, StringComparison.Ordinal), "full endpoint id must not be exposed");
        foreach (var secret in new[] { "correct-horse-battery-staple", "relay.secret.example", "cb-pair://", "clipboard-body" })
        {
            Assert.IsFalse(summary.Contains(secret, StringComparison.Ordinal), $"diagnostics must not contain {secret}");
        }

        var empty = LogExportFormatter.BuildDiagnosticsSummary(string.Empty, string.Empty, string.Empty, string.Empty, null, null);
        StringAssert.Contains(empty, "network: n/a");
        StringAssert.Contains(empty, "log_stats: n/a");
    }

    [TestMethod]
    public void TransferStore_AppliesTaskUpdatedAndProgressAndDeduplicatesApprovals()
    {
        var store = new TransferStore();
        var changed = 0;
        var approvals = new List<string>();
        store.Changed += (_, _) => changed++;
        store.IncomingApprovalRequested += (_, task) => approvals.Add(task.TaskId);
        store.Upsert(FakeTask("completed", NativeCore.TransferTaskState.Completed, updatedTsMs: 900, destinationRoot: "C:\\out"));
        store.Upsert(FakeTask("running", NativeCore.TransferTaskState.Running, updatedTsMs: 300));
        store.Upsert(FakeTask("queued", NativeCore.TransferTaskState.Queued, updatedTsMs: 100));
        store.Upsert(FakeTask("paused", NativeCore.TransferTaskState.Paused, updatedTsMs: 200));
        store.Upsert(FakeTask("failed", NativeCore.TransferTaskState.Failed, updatedTsMs: 950));
        CollectionAssert.AreEqual(
            new[] { "running", "paused", "queued", "failed", "completed" },
            store.GetSnapshot().Select(task => task.TaskId).ToArray(),
            "active tasks must sort first, then UpdatedTsMs descending");

        store.Upsert(FakeTask("merge", NativeCore.TransferTaskState.Queued, updatedTsMs: 10,
            destinationRoot: "C:\\dest", createdTsMs: 7, lastError: "old-error"));
        store.ApplyTaskUpdated(new NativeCore.CoreEvent.TaskUpdated(
            "merge", "peer-1", NativeCore.TransferDirection.Incoming, NativeCore.TransferTaskState.Failed,
            "verify_failed", 2u, 1u, 1u, 200UL, 100UL, 3u, NativeCore.TaskErrorCode.TaskVerifyFailed, "transfer-9"));
        var merged = store.FindById("merge")!;
        Assert.IsNotNull(merged);
        Assert.AreEqual(
            (NativeCore.TransferTaskState.Failed, "verify_failed", "C:\\dest", 7L, "old-error", "transfer-9", 3u, 100UL, 200UL),
            (merged.State, merged.Reason, merged.DestinationRoot, merged.CreatedTsMs, merged.LastError,
                merged.CurrentTransferId, merged.RetryCount, merged.BytesDone, merged.BytesTotal),
            "TaskUpdated must refresh state/progress and keep DestinationRoot/CreatedTsMs/LastError");
        Assert.AreEqual<NativeCore.TaskErrorCode?>(NativeCore.TaskErrorCode.TaskVerifyFailed, merged.LastErrorCode);

        store.ApplyTaskUpdated(new NativeCore.CoreEvent.TaskUpdated(
            "brand-new", "peer-1", NativeCore.TransferDirection.Outgoing, NativeCore.TransferTaskState.Running,
            "hashing", 1u, 0u, 0u, 50UL, 0UL, 0u, null, null));
        var created = store.FindById("brand-new")!;
        Assert.IsNotNull(created);
        Assert.AreEqual("hashing", created.Reason);
        store.ApplyTransferProgress(new NativeCore.CoreEvent.TransferProgress(
            "transfer-x", "brand-new", NativeCore.TransferDirection.Outgoing, null, null, 25UL, 50UL));
        var progressed = store.FindById("brand-new")!;
        Assert.AreEqual(25UL, progressed.BytesDone);
        Assert.AreEqual(50UL, progressed.BytesTotal);
        var changedBefore = changed;
        store.ApplyTransferProgress(new NativeCore.CoreEvent.TransferProgress(
            "transfer-y", null, null, null, null, 99UL, 99UL));
        Assert.AreEqual(changedBefore, changed, "progress without a task id must not raise Changed");

        approvals.Clear();
        var pendingIncoming = FakeTask("incoming-1", NativeCore.TransferTaskState.Queued, reason: "awaiting_accept");
        store.Upsert(pendingIncoming);
        store.Upsert(pendingIncoming);
        CollectionAssert.AreEqual(new[] { "incoming-1" }, approvals, "approval must be raised once per task id");
        Assert.AreEqual(1, store.GetPendingIncomingApprovals().Count);
        store.ApplyTaskUpdated(new NativeCore.CoreEvent.TaskUpdated(
            "incoming-1", "peer-1", NativeCore.TransferDirection.Incoming, NativeCore.TransferTaskState.Running,
            "downloading", 1u, 0u, 0u, 100UL, 0UL, 0u, null, null));
        Assert.AreEqual(0, store.GetPendingIncomingApprovals().Count);
        store.Upsert(pendingIncoming);
        CollectionAssert.AreEqual(new[] { "incoming-1", "incoming-1" }, approvals,
            "leaving and re-entering awaiting_accept must request approval again");
    }

    private static async Task PairAsync(TestNode nodeA, TestNode nodeB)
    {
        PendingPeerApprovalNotice? noticeA = null;
        PendingPeerApprovalNotice? noticeB = null;
        nodeA.Peers.PendingApprovalReceived += (_, notice) =>
        {
            if (string.Equals(notice.EndpointId, nodeB.EndpointId, StringComparison.Ordinal))
            {
                Volatile.Write(ref noticeA, notice);
            }
        };
        nodeB.Peers.PendingApprovalReceived += (_, notice) =>
        {
            if (string.Equals(notice.EndpointId, nodeA.EndpointId, StringComparison.Ordinal))
            {
                Volatile.Write(ref noticeB, notice);
            }
        };

        var ticket = await nodeA.Host.ExportPairTicketAsync(600);
        var imported = await nodeB.Host.ImportPairTicketAsync(ticket.Uri);
        Assert.AreEqual(NativeCore.PairImportState.Dialing, imported.State);
        Assert.AreEqual(nodeA.EndpointId, imported.EndpointId);
        TestWait.Until(
            () => Volatile.Read(ref noticeA) is not null && Volatile.Read(ref noticeB) is not null,
            "both nodes receive the pending SAS notice",
            timeoutMs: 30_000);
        var a = Volatile.Read(ref noticeA)!;
        var b = Volatile.Read(ref noticeB)!;
        Assert.AreEqual(a.Sas, b.Sas, "both sides must derive the same SAS");
        await nodeA.Host.ApprovePeerAsync(nodeB.EndpointId, a.Sas);
        await nodeB.Host.ApprovePeerAsync(nodeA.EndpointId, b.Sas);
        TestWait.Until(
            () => nodeA.Peers.FindById(nodeB.EndpointId) is { TrustState: NativeCore.TrustState.Trusted, Online: true }
                && nodeB.Peers.FindById(nodeA.EndpointId) is { TrustState: NativeCore.TrustState.Trusted, Online: true },
            "both peers become Trusted and Online",
            timeoutMs: 30_000);
    }

    private static async Task<NativeCore.TransferTask> WaitForTaskAsync(
        CoreLifecycleHost host,
        string taskId,
        NativeCore.TransferTaskState expected,
        int timeoutMs)
    {
        var deadline = Environment.TickCount64 + timeoutMs;
        while (true)
        {
            var page = await host.ListTransferTasksAsync(new NativeCore.TransferTaskQuery(null, null, null, null, 200));
            var task = page.Tasks.FirstOrDefault(candidate =>
                string.Equals(candidate.TaskId, taskId, StringComparison.Ordinal));
            if (task is not null && task.State == expected)
            {
                return task;
            }

            if (Environment.TickCount64 >= deadline)
            {
                Assert.Fail($"Timed out after {timeoutMs} ms waiting for task {taskId} to reach {expected}.");
            }

            await Task.Delay(50);
        }
    }

    private static async Task<string> IngestTextAsync(TestNode node, string text)
    {
        var snapshot = new ClipboardSnapshot(
            NativeCore.ItemKind.Text,
            new[] { new SnapshotRepresentation("text/plain", null, Encoding.UTF8.GetBytes(text), null) },
            text[..Math.Min(text.Length, 128)],
            text[..Math.Min(text.Length, 256)]);
        var result = await node.Ingestion.IngestSnapshotAsync(snapshot);
        Assert.IsNotNull(result.Outcome, "text ingest must return an outcome");
        Assert.IsNull(result.DeniedCode, "text ingest must not be denied");
        var itemId = result.Outcome!.ItemId;
        return itemId;
    }

    private static NativeLog.StoredLogEntry LogEntry(
        long logId,
        string message,
        NativeLog.StoreLogLevel level = NativeLog.StoreLogLevel.Info,
        NativeLog.StoreLogSource source = NativeLog.StoreLogSource.Core,
        string module = "Test.Module") =>
        new(logId, 1_700_000_000_000 + logId, level, source, module, null, null, message, null);

    private static NativeCore.ProfilePolicy BuildDiagnosticsPolicy() => new(
        Capture: new NativeCore.CapturePolicy(true, 128),
        Limits: new NativeCore.LimitsPolicy(1, 2, 3, 16UL * 1024 * 1024, 256UL * 1024 * 1024, 2UL * 1024 * 1024 * 1024),
        History: new NativeCore.HistoryPolicy(50000, 0),
        Cache: new NativeCore.CachePolicy(1024UL * 1024 * 1024),
        Search: new NativeCore.SearchPolicy(2000),
        Transfer: new NativeCore.TransferPolicy(NativeCore.TransferAcceptPolicy.ManualApprove,
            Path.Combine(Path.GetTempPath(), "ClipBridge"), 512, 4UL << 30, 16UL << 30, 8UL << 30, 2, 30, 200,
            NativeCore.NameConflictPolicy.AutoSuffix),
        Trust: new NativeCore.TrustPolicy(NativeCore.TrustPolicyMode.ManualApprove),
        Sync: new NativeCore.SyncPolicy(true),
        Peers: new NativeCore.PeersPolicy(true, true),
        Network: new NativeCore.NetworkPolicy(true, new NativeCore.RelayConfig.Custom(new[] { "https://relay.secret.example" })),
        LogLevel: NativeCore.LogLevel.Info);

    private static NativeCore.TransferTask FakeTask(
        string taskId,
        NativeCore.TransferTaskState state,
        NativeCore.TransferDirection direction = NativeCore.TransferDirection.Incoming,
        string? reason = null,
        long updatedTsMs = 1000,
        string? destinationRoot = null,
        long createdTsMs = 500,
        string? lastError = null) =>
        new(taskId, "peer-1", direction, state, reason, 1u, 0u, 0u, 100UL, 0UL, 0u, null,
            destinationRoot, createdTsMs, updatedTsMs, null, lastError);

    private sealed class TestNode(
        TempDirectory temp,
        CoreLifecycleHost host,
        HistoryStore history,
        PeerStore peers,
        TransferStore transfers,
        CoreEventPump pump,
        ClipboardIngestionService ingestion,
        string accountUid,
        string deviceName,
        string profileId) : IAsyncDisposable
    {
        public CoreLifecycleHost Host => host;
        public HistoryStore History => history;
        public PeerStore Peers => peers;
        public TransferStore Transfers => transfers;
        public ClipboardIngestionService Ingestion => ingestion;
        public string EndpointId => host.EndpointId ?? throw new InvalidOperationException("EndpointId not ready");
        public string ProfileId => profileId;

        public static async Task<TestNode> StartAsync(string deviceName, string accountUid, string? downloadDir = null)
        {
            var temp = new TempDirectory();
            var host = ProbeHost.Create(temp, new InMemoryHostKeyStore());
            var history = new HistoryStore();
            var content = new ContentStore();
            var peers = new PeerStore();
            var transfers = new TransferStore();
            var awaiter = new CoreFetchAwaiter();
            var policy = new PolicyStore();
            var pump = new CoreEventPump(history, policy, content, awaiter, peers, transfers);
            host.CoreEventReceived += pump.Enqueue;
            pump.Start();
            var profileId = ProbeHost.NewProfileId();
            try
            {
                await host.InitializeAsync(new CoreProfileOpenRequest(profileId, deviceName, accountUid,
                    new NativeCore.CoreAuthMode.CreateProfile(TestData.AccountPassword, TestData.RecoveryKey)));
                var transfer = host.GetPolicy().Transfer;
                if (downloadDir is not null)
                {
                    transfer = transfer with
                    {
                        DownloadDir = downloadDir,
                        AcceptPolicy = NativeCore.TransferAcceptPolicy.ManualApprove,
                    };
                }
                await host.UpdatePolicyAsync(new NativeCore.PolicyPatch(
                    Capture: null, Limits: null, History: null, Cache: null, Search: null, Transfer: transfer,
                    Trust: new NativeCore.TrustPolicy(NativeCore.TrustPolicyMode.ManualApprove), Sync: null, Peers: null,
                    Network: new NativeCore.NetworkPolicy(false, new NativeCore.RelayConfig.Disabled()), LogLevel: null));
                TestWait.Until(
                    () => policy.Current is { Network.MdnsEnabled: false } current && current.Network.Relay is NativeCore.RelayConfig.Disabled,
                    "loopback network policy applied");
                return new TestNode(temp, host, history, peers, transfers, pump,
                    new ClipboardIngestionService(host, content, awaiter), accountUid, deviceName, profileId);
            }
            catch
            {
                host.CoreEventReceived -= pump.Enqueue;
                await pump.StopAndDrainAsync();
                pump.Dispose();
                host.Dispose();
                temp.Dispose();
                throw;
            }
        }

        public async Task RestartCoreAsync()
        {
            await Host.ShutdownAsync();
            await Host.InitializeAsync(new CoreProfileOpenRequest(profileId, deviceName, accountUid,
                new NativeCore.CoreAuthMode.Unlock(TestData.AccountPassword)));
        }

        public async ValueTask DisposeAsync()
        {
            Host.CoreEventReceived -= pump.Enqueue;
            await pump.StopAndDrainAsync();
            try
            {
                await Host.ShutdownAsync();
            }
            catch (Exception)
            {
                // Best-effort shutdown in test teardown.
            }
            pump.Dispose();
            Host.Dispose();
            temp.Dispose();
        }
    }
}
