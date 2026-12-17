using System.Text;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class DevicesAndMeshSyncTests
{
    [TestMethod]
    public async Task TwoNodeNativeCore_PairTicketSasApproval_SyncsAndLazyFetchesAcrossIroh()
    {
        var accountUid = "mesh-sas-" + Guid.NewGuid().ToString("N")[..12];
        await using var nodeA = await TestNode.StartAsync("node-a", accountUid, NativeCore.TrustPolicyMode.ManualApprove);
        await using var nodeB = await TestNode.StartAsync("node-b", accountUid, NativeCore.TrustPolicyMode.ManualApprove);
        Assert.AreNotEqual(nodeA.EndpointId, nodeB.EndpointId, "each node must have its own EndpointId");

        PendingPeerApprovalNotice? pendingOnA = null;
        PendingPeerApprovalNotice? pendingOnB = null;
        nodeA.Peers.PendingApprovalReceived += (_, notice) =>
        {
            if (string.Equals(notice.EndpointId, nodeB.EndpointId, StringComparison.Ordinal))
            {
                Volatile.Write(ref pendingOnA, notice);
            }
        };
        nodeB.Peers.PendingApprovalReceived += (_, notice) =>
        {
            if (string.Equals(notice.EndpointId, nodeA.EndpointId, StringComparison.Ordinal))
            {
                Volatile.Write(ref pendingOnB, notice);
            }
        };

        var expectedText = Build36KiBUtf8Payload();
        Assert.IsTrue(Encoding.UTF8.GetByteCount(expectedText) >= 36 * 1024, "fixture must be at least 36 KiB UTF-8");
        var ingest = await nodeA.Ingestion.IngestSnapshotAsync(TextSnapshot(expectedText));
        Assert.IsNull(ingest.PendingSoftLimit, "36 KiB text should not hit soft limit");
        Assert.IsNull(ingest.DeniedCode, "36 KiB text should not be denied");
        Assert.IsNotNull(ingest.Outcome, "node A ingest must return an outcome");
        var itemId = ingest.Outcome!.ItemId;
        TestWait.Until(() => nodeA.History.FindById(itemId) is not null, "node A HistoryStore receives local 36 KiB item");

        var ticket = await nodeA.Host.ExportPairTicketAsync(600);
        Assert.IsTrue(ticket.Uri.StartsWith("cb-pair://", StringComparison.Ordinal), "pair ticket must use cb-pair://");
        Assert.AreEqual(nodeA.EndpointId, ticket.EndpointId);

        var importOutcome = await nodeB.Host.ImportPairTicketAsync(ticket.Uri);
        Assert.AreEqual(NativeCore.PairImportState.Dialing, importOutcome.State);
        Assert.AreEqual(nodeA.EndpointId, importOutcome.EndpointId);

        TestWait.Until(
            () => Volatile.Read(ref pendingOnA) is not null && Volatile.Read(ref pendingOnB) is not null,
            "both nodes receive PendingApprovalReceived over loopback iroh",
            timeoutMs: 20_000);

        var noticeA = Volatile.Read(ref pendingOnA)!;
        var noticeB = Volatile.Read(ref pendingOnB)!;
        Assert.AreEqual(6, noticeA.Sas.Length, "SAS must be 6 digits");
        Assert.AreEqual(noticeA.Sas, noticeB.Sas, "both sides must derive the exact same SAS");
        Assert.IsNotNull(nodeA.Peers.GetActivePendingApproval(nodeB.EndpointId));
        Assert.IsNotNull(nodeB.Peers.GetActivePendingApproval(nodeA.EndpointId));

        var wrongSas = string.Equals(noticeB.Sas, "000000", StringComparison.Ordinal) ? "000001" : "000000";
        await AssertThrowsAsync<NativeCore.CoreException.SasMismatch>(
            () => nodeB.Host.ApprovePeerAsync(nodeA.EndpointId, wrongSas),
            "wrong SAS approval");

        var approvedOnA = await nodeA.Host.ApprovePeerAsync(nodeB.EndpointId, noticeA.Sas);
        var approvedOnB = await nodeB.Host.ApprovePeerAsync(nodeA.EndpointId, noticeB.Sas);
        Assert.AreEqual(NativeCore.TrustState.Trusted, approvedOnA.TrustState);
        Assert.AreEqual(NativeCore.TrustState.Trusted, approvedOnB.TrustState);

        TestWait.Until(
            () => nodeA.Peers.FindById(nodeB.EndpointId) is { TrustState: NativeCore.TrustState.Trusted, Online: true }
                && nodeB.Peers.FindById(nodeA.EndpointId) is { TrustState: NativeCore.TrustState.Trusted, Online: true },
            "both PeerStores report Trusted and Online",
            timeoutMs: 20_000);
        Assert.IsNull(nodeA.Peers.GetActivePendingApproval(nodeB.EndpointId), "pending SAS on A must clear after trust");
        Assert.IsNull(nodeB.Peers.GetActivePendingApproval(nodeA.EndpointId), "pending SAS on B must clear after trust");

        TestWait.Until(
            () => nodeB.History.FindById(itemId) is not null,
            "node B HistoryStore syncs node A 36 KiB item",
            timeoutMs: 20_000);

        var remoteItem = nodeB.History.FindById(itemId)!;
        var prepared = await nodeB.Ingestion.PrepareClipboardWriteAsync(remoteItem, TimeSpan.FromSeconds(20));
        Assert.AreEqual(NativeCore.ItemKind.Text, prepared.Kind);
        Assert.AreEqual(expectedText, prepared.PlainText, "lazy-fetched 36 KiB text must match");
        Assert.AreEqual(0u, nodeB.Host.GetHealthSnapshot().ActiveReadLeases, "node B read lease must be released");
        Assert.AreEqual(0u, nodeA.Host.GetHealthSnapshot().ActiveReadLeases, "node A read leases must stay 0");
    }

    [TestMethod]
    public async Task PeerStore_ReconcileOrderingPolicyToggleAndRevoke_WorksEndToEnd()
    {
        var accountUid = "mesh-auto-" + Guid.NewGuid().ToString("N")[..12];
        await using var nodeA = await TestNode.StartAsync("alpha-node", accountUid, NativeCore.TrustPolicyMode.AutoTrustSameAccount);
        await using var nodeB = await TestNode.StartAsync("beta-node", accountUid, NativeCore.TrustPolicyMode.AutoTrustSameAccount);

        NativeCore.PeerInfo? autoTrustedOnA = null;
        NativeCore.PeerInfo? autoTrustedOnB = null;
        nodeA.Peers.PeerAutoTrusted += (_, peer) =>
        {
            if (string.Equals(peer.EndpointId, nodeB.EndpointId, StringComparison.Ordinal))
            {
                Volatile.Write(ref autoTrustedOnA, peer);
            }
        };
        nodeB.Peers.PeerAutoTrusted += (_, peer) =>
        {
            if (string.Equals(peer.EndpointId, nodeA.EndpointId, StringComparison.Ordinal))
            {
                Volatile.Write(ref autoTrustedOnB, peer);
            }
        };

        var ticket = await nodeA.Host.ExportPairTicketAsync(600);
        var importOutcome = await nodeB.Host.ImportPairTicketAsync(ticket.Uri);
        Assert.AreEqual(NativeCore.PairImportState.Dialing, importOutcome.State);

        TestWait.Until(
            () => Volatile.Read(ref autoTrustedOnA) is not null
                && Volatile.Read(ref autoTrustedOnB) is not null
                && nodeA.Peers.FindById(nodeB.EndpointId) is { TrustState: NativeCore.TrustState.Trusted, Online: true }
                && nodeB.Peers.FindById(nodeA.EndpointId) is { TrustState: NativeCore.TrustState.Trusted, Online: true },
            "AutoTrustSameAccount fires PeerAutoTrusted on both nodes",
            timeoutMs: 20_000);

        var patched = await nodeA.Host.SetPeerPolicyAsync(
            nodeB.EndpointId,
            new NativeCore.PeerPolicyPatch(ShareTo: false, AcceptFrom: true));
        Assert.IsFalse(patched.ShareTo);
        Assert.IsTrue(patched.AcceptFrom);
        TestWait.Until(
            () => nodeA.Peers.FindById(nodeB.EndpointId) is { ShareTo: false, AcceptFrom: true },
            "SetPeerPolicyAsync pushes updated flags into PeerStore");

        nodeA.Peers.Clear();
        Assert.AreEqual(0, nodeA.Peers.GetSnapshot().Count);
        await nodeA.Peers.ReconcileAsync(nodeA.Host, includeRevoked: true);
        var reconciled = nodeA.Peers.FindById(nodeB.EndpointId);
        Assert.IsNotNull(reconciled, "ReconcileAsync must restore peer state");
        Assert.AreEqual(NativeCore.TrustState.Trusted, reconciled!.TrustState);
        Assert.IsFalse(reconciled.ShareTo);
        Assert.IsTrue(reconciled.AcceptFrom);

        VerifyPeerStoreDeterministicOrdering();

        var revoked = await nodeA.Host.RevokePeerAsync(nodeB.EndpointId);
        Assert.AreEqual(NativeCore.TrustState.Revoked, revoked.TrustState);
        Assert.IsNull(revoked.PendingSas);
        TestWait.Until(
            () => nodeA.Peers.FindById(nodeB.EndpointId) is { TrustState: NativeCore.TrustState.Revoked, PendingSas: null },
            "RevokePeerAsync updates PeerStore to Revoked with null PendingSas");

        await nodeA.Peers.ReconcileAsync(nodeA.Host, includeRevoked: true);
        var revokedAfterReconcile = nodeA.Peers.FindById(nodeB.EndpointId);
        Assert.IsNotNull(revokedAfterReconcile);
        Assert.AreEqual(NativeCore.TrustState.Revoked, revokedAfterReconcile!.TrustState);
        Assert.IsNull(revokedAfterReconcile.PendingSas);

        await nodeA.Peers.ReconcileAsync(nodeA.Host, includeRevoked: false);
        Assert.IsNull(nodeA.Peers.FindById(nodeB.EndpointId), "ReconcileAsync(includeRevoked: false) omits revoked peers");
    }

    [TestMethod]
    public void QrMatrixEncoder_EncodesPairTicketAndRejectsOversizedWithoutTruncation()
    {
        const string pairUri =
            "cb-pair://v1?id=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            + "&addrs=127.0.0.1:41234,192.168.1.24:41234"
            + "&exp=1893456000000"
            + "&nonce=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            + "&sig=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

        Assert.IsTrue(QrMatrixEncoder.TryEncode(pairUri, out var matrix), "valid cb-pair URI must encode");
        Assert.IsNotNull(matrix);
        Assert.IsTrue(matrix!.Version is >= 1 and <= 25, "version must be within 1..25");
        Assert.AreEqual(17 + (4 * matrix.Version), matrix.Size, "size must equal 17 + 4*Version");

        AssertFinderPattern(matrix, 0, 0);
        AssertFinderPattern(matrix, matrix.Size - 7, 0);
        AssertFinderPattern(matrix, 0, matrix.Size - 7);
        Assert.IsTrue(matrix.GetModule(8, matrix.Size - 8), "dark module at (8, Size-8) must be set");

        var darkCount = 0;
        var totalModules = matrix.Size * matrix.Size;
        for (var y = 0; y < matrix.Size; y++)
        {
            for (var x = 0; x < matrix.Size; x++)
            {
                if (matrix.GetModule(x, y))
                {
                    darkCount++;
                }
            }
        }

        Assert.IsTrue(darkCount > 0 && darkCount < totalModules, "matrix must contain both dark and light modules");

        var maxPayload = new string('A', QrMatrixEncoder.MaxUtf8Bytes);
        Assert.IsTrue(QrMatrixEncoder.TryEncode(maxPayload, out var maxMatrix), "exact MaxUtf8Bytes must encode");
        Assert.IsNotNull(maxMatrix);
        Assert.AreEqual(25, maxMatrix!.Version);
        Assert.AreEqual(117, maxMatrix.Size);

        Assert.IsFalse(QrMatrixEncoder.TryEncode(string.Empty, out var emptyMatrix), "empty string must be rejected");
        Assert.IsNull(emptyMatrix);

        var oversizedAscii = new string('B', QrMatrixEncoder.MaxUtf8Bytes + 1);
        Assert.IsFalse(QrMatrixEncoder.TryEncode(oversizedAscii, out var oversizedMatrix), "oversized ASCII rejected");
        Assert.IsNull(oversizedMatrix);

        var oversizedUtf8 = new string('中', (QrMatrixEncoder.MaxUtf8Bytes / 3) + 1);
        Assert.IsTrue(Encoding.UTF8.GetByteCount(oversizedUtf8) > QrMatrixEncoder.MaxUtf8Bytes);
        Assert.IsFalse(QrMatrixEncoder.TryEncode(oversizedUtf8, out var oversizedUtf8Matrix), "oversized UTF-8 rejected");
        Assert.IsNull(oversizedUtf8Matrix);
    }

    private static void VerifyPeerStoreDeterministicOrdering()
    {
        var store = new PeerStore();
        store.ApplyPeerUpdated(FakePeer("id-rev", "Zeta", NativeCore.TrustState.Revoked, false, 900), false);
        store.ApplyPeerUpdated(FakePeer("id-off", "Beta", NativeCore.TrustState.Trusted, false, 800), false);
        store.ApplyPeerUpdated(FakePeer("id-on-old", "Gamma", NativeCore.TrustState.Trusted, true, 500), false);
        store.ApplyPeerUpdated(FakePeer("id-on-new", "Delta", NativeCore.TrustState.Trusted, true, 700), false);
        store.ApplyPeerUpdated(FakePeer("id-pend", "Alpha", NativeCore.TrustState.PendingTrust, true, 100), false);

        var orderedIds = store.GetSnapshot().Select(peer => peer.EndpointId).ToArray();
        CollectionAssert.AreEqual(
            new[] { "id-pend", "id-on-new", "id-on-old", "id-off", "id-rev" },
            orderedIds,
            "PeerStore must order PendingTrust -> Trusted(online) -> Trusted(offline) -> Revoked by LastSeenMs DESC");
    }

    private static NativeCore.PeerInfo FakePeer(
        string id,
        string name,
        NativeCore.TrustState state,
        bool online,
        long? lastSeenMs) =>
        new(id, name, state, true, true, online, 1, lastSeenMs, null, null);

    private static void AssertFinderPattern(QrMatrix matrix, int originX, int originY)
    {
        for (var dy = 0; dy < 7; dy++)
        {
            for (var dx = 0; dx < 7; dx++)
            {
                var dist = Math.Max(Math.Abs(dx - 3), Math.Abs(dy - 3));
                Assert.AreEqual(
                    dist != 2,
                    matrix.GetModule(originX + dx, originY + dy),
                    $"finder module mismatch at ({originX + dx}, {originY + dy})");
            }
        }
    }

    private static string Build36KiBUtf8Payload()
    {
        const string segment = "ClipBridge-M5.5-Iroh-LazyFetch-你好世界-0123456789ABCDEF\n";
        var segmentBytes = Encoding.UTF8.GetByteCount(segment);
        var repeats = ((36 * 1024) + segmentBytes - 1) / segmentBytes;
        var builder = new StringBuilder(repeats * segment.Length);
        for (var i = 0; i < repeats; i++)
        {
            builder.Append(segment);
        }

        return builder.ToString();
    }

    private static ClipboardSnapshot TextSnapshot(string text) =>
        new(
            NativeCore.ItemKind.Text,
            new[] { new SnapshotRepresentation("text/plain", null, Encoding.UTF8.GetBytes(text), null) },
            text[..Math.Min(text.Length, 128)],
            text[..Math.Min(text.Length, 256)]);

    private static async Task AssertThrowsAsync<TException>(Func<Task> action, string description)
        where TException : Exception
    {
        try
        {
            await action();
        }
        catch (TException)
        {
            return;
        }

        Assert.Fail($"Expected {typeof(TException).Name} for {description}.");
    }

    private sealed class TestNode : IAsyncDisposable
    {
        private readonly TempDirectory _temp;
        private readonly CoreEventPump _pump;

        private TestNode(
            TempDirectory temp,
            CoreLifecycleHost host,
            HistoryStore history,
            PeerStore peers,
            CoreEventPump pump,
            ClipboardIngestionService ingestion)
        {
            _temp = temp;
            Host = host;
            History = history;
            Peers = peers;
            _pump = pump;
            Ingestion = ingestion;
        }

        public CoreLifecycleHost Host
        {
            get;
        }

        public HistoryStore History
        {
            get;
        }

        public PeerStore Peers
        {
            get;
        }

        public ClipboardIngestionService Ingestion
        {
            get;
        }

        public string EndpointId => Host.EndpointId ?? throw new InvalidOperationException("EndpointId not ready");

        public static async Task<TestNode> StartAsync(
            string deviceName,
            string accountUid,
            NativeCore.TrustPolicyMode trustMode)
        {
            var temp = new TempDirectory();
            var host = ProbeHost.Create(temp, new InMemoryHostKeyStore());
            var history = new HistoryStore();
            var policy = new PolicyStore();
            var content = new ContentStore();
            var peers = new PeerStore();
            var awaiter = new CoreFetchAwaiter();
            var pump = new CoreEventPump(history, policy, content, awaiter, peers);
            host.CoreEventReceived += pump.Enqueue;
            pump.Start();

            try
            {
                var openRequest = new CoreProfileOpenRequest(
                    ProbeHost.NewProfileId(),
                    deviceName,
                    accountUid,
                    new NativeCore.CoreAuthMode.CreateProfile(TestData.AccountPassword, TestData.RecoveryKey));
                await host.InitializeAsync(openRequest);
                policy.RefreshFromHost(host);

                await host.UpdatePolicyAsync(new NativeCore.PolicyPatch(
                    Capture: null,
                    Limits: null,
                    History: null,
                    Cache: null,
                    Search: null,
                    Transfer: null,
                    Trust: new NativeCore.TrustPolicy(trustMode),
                    Sync: null,
                    Peers: null,
                    Network: new NativeCore.NetworkPolicy(false, new NativeCore.RelayConfig.Disabled()),
                    LogLevel: null));

                TestWait.Until(
                    () => policy.Current is { Network.MdnsEnabled: false } current
                        && current.Network.Relay is NativeCore.RelayConfig.Disabled
                        && current.Trust.Policy == trustMode,
                    $"{deviceName} PolicyStore receives local-only network and trust policy");

                var ingestion = new ClipboardIngestionService(host, content, awaiter);
                return new TestNode(temp, host, history, peers, pump, ingestion);
            }
            catch
            {
                await pump.StopAndDrainAsync();
                pump.Dispose();
                host.Dispose();
                temp.Dispose();
                throw;
            }
        }

        public async ValueTask DisposeAsync()
        {
            Host.CoreEventReceived -= _pump.Enqueue;
            await _pump.StopAndDrainAsync();
            try
            {
                await Host.ShutdownAsync();
            }
            catch (Exception)
            {
                // Best-effort shutdown in test teardown.
            }

            _pump.Dispose();
            Host.Dispose();
            _temp.Dispose();
        }
    }
}
