using System.Diagnostics;
using System.Threading.Tasks;
using ClipBridgeShell_CS.Core.Models.Events;
using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.Stores;
using Microsoft.VisualStudio.TestTools.UnitTesting;

namespace ClipBridgeShell_CS.Tests.MSTest;

/// <summary>
/// 事件泵契约测试（核心文档 4.5.6）：固定信封 + 强类型载荷 + instance_id/seq 语义。
/// 所有事件都写成 Core 真实产生的形态；旧形态（字段平铺、大小写混写、payload 即业务对象）
/// 必须被整条丢弃，不允许再被兼容。
/// </summary>
[TestClass]
public class EventPumpTests
{
    private const string Instance = "6d1c2b7a-0000-4000-8000-000000000001";

    // EventPump 内部用后台 Channel 消费，事件是异步处理的。
    // 这里用“轮询 + 超时”等待条件成立，避免固定 Task.Delay(100) 在慢机器上偶发失败。
    private static async Task<bool> WaitUntilAsync(Func<bool> condition, int timeoutMs = 5000)
    {
        var sw = Stopwatch.StartNew();
        while (!condition())
        {
            if (sw.ElapsedMilliseconds >= timeoutMs)
                return false;
            await Task.Delay(10);
        }
        return true;
    }

    /// <summary>构造一条固定信封事件（4.5.6）。</summary>
    private static string Event(long seq, string type, string payloadJson, string instanceId = Instance)
        => $$"""
        {
            "instance_id": "{{instanceId}}",
            "seq": {{seq}},
            "ts_ms": 1730000000000,
            "type": "{{type}}",
            "payload": {{payloadJson}}
        }
        """;

    private static (
        EventPumpService Pump,
        HistoryStore History,
        PeerStore Peer,
        TransferStore Transfer,
        ContentFetchAwaiter Awaiter,
        IngestLedger Ledger) CreateSystem()
    {
        var historyStore = new HistoryStore();
        var peerStore = new PeerStore();
        var transferStore = new TransferStore();
        var awaiter = new ContentFetchAwaiter();
        var ledger = new IngestLedger();
        var pump = new EventPumpService(historyStore, peerStore, transferStore, awaiter, ledger);

        // 事件泵只接受当前实例的事件：先接管实例标识（等价于 cb_init 成功后的装配）。
        pump.SetCoreInstance(Instance, 0, resetProjections: true);

        return (pump, historyStore, peerStore, transferStore, awaiter, ledger);
    }

    private static string ItemMetaPayloadJson(string itemId = "item-local-001", string text = "History Item Test")
        => $$"""
        {
            "meta": {
                "type": "ItemMeta",
                "item_id": "{{itemId}}",
                "kind": "text",
                "created_ts_ms": 1703923200000,
                "source_device_id": "device_local_01",
                "source_device_name": "Local PC",
                "size_bytes": 18,
                "preview": { "text": "{{text}}" },
                "content": {
                    "mime": "text/plain",
                    "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                    "total_bytes": 18
                }
            },
            "origin": "local"
        }
        """;

    [TestMethod]
    public async Task Enqueue_ItemMetaAdded_ShouldUpdateHistoryStore()
    {
        var (pump, historyStore, _, _, _, _) = CreateSystem();

        pump.Enqueue(Event(1, CoreEventTypes.ItemMetaAdded, ItemMetaPayloadJson()));

        Assert.IsTrue(await WaitUntilAsync(() => historyStore.Items.Count == 1),
            "HistoryStore 应增加 1 条记录（ITEM_META_ADDED payload.meta 形态）");
        var item = historyStore.Items[0];
        Assert.AreEqual("item-local-001", item.ItemId);
        Assert.AreEqual("text", item.Kind);
        Assert.AreEqual("device_local_01", item.SourceDeviceId);
        Assert.AreEqual("History Item Test", item.Preview?.Text);
        Assert.AreEqual(1703923200000L, item.CreatedTsMs);

        pump.Shutdown();
    }

    [TestMethod]
    public async Task Enqueue_ItemMetaAddedLocal_ShouldCommitIngestLedger()
    {
        // 命令应答只登记 pending；去重状态必须等到 ITEM_META_ADDED(origin=local) 才推进。
        var (pump, _, _, _, _, ledger) = CreateSystem();
        ledger.RegisterPending("req-1", "fp-a");
        Assert.IsNull(ledger.LastCommittedFingerprint, "命令被接受时不得推进去重状态");
        Assert.AreEqual(1, ledger.PendingCount);

        pump.Enqueue(Event(1, CoreEventTypes.ItemMetaAdded, ItemMetaPayloadJson()));

        Assert.IsTrue(await WaitUntilAsync(() => ledger.LastCommittedFingerprint == "fp-a"),
            "ITEM_META_ADDED(origin=local) 到达后应把最早一条 pending 落为已提交");
        Assert.AreEqual(0, ledger.PendingCount);

        pump.Shutdown();
    }

    [TestMethod]
    public async Task Enqueue_IngestRejected_ShouldDropPendingWithoutAdvancingDedup()
    {
        var (pump, _, _, _, _, ledger) = CreateSystem();
        ledger.RegisterPending("req-1", "fp-a");

        pump.Enqueue(Event(1, CoreEventTypes.IngestRejected,
            """{ "request_id": "req-1", "code": "CONTENT_TOO_LARGE", "message": "too big" }"""));

        Assert.IsTrue(await WaitUntilAsync(() => ledger.PendingCount == 0),
            "INGEST_REJECTED 应按 request_id 丢弃对应 pending");
        Assert.IsNull(ledger.LastCommittedFingerprint, "被拒绝的 ingest 不得推进去重状态");

        pump.Shutdown();
    }

    [TestMethod]
    public async Task Enqueue_PeerEvents_ShouldUpdatePeerStore()
    {
        var (pump, _, peerStore, _, _, _) = CreateSystem();

        pump.Enqueue(Event(1, CoreEventTypes.PeerOnline, """{ "device_id": "peer_abc_123", "name": "Phone" }"""));
        Assert.IsTrue(await WaitUntilAsync(() => peerStore.Peers.Count == 1), "PEER_ONLINE 应新增设备");
        Assert.IsTrue(peerStore.Peers[0].IsOnline);
        Assert.AreEqual("Phone", peerStore.Peers[0].Name);

        pump.Enqueue(Event(2, CoreEventTypes.PeerChanged,
            """{ "device_id": "peer_abc_123", "share_to_peer": true, "accept_from_peer": false }"""));
        Assert.IsTrue(await WaitUntilAsync(() =>
                peerStore.Peers.Count == 1 && peerStore.Peers[0].ShareToPeer && !peerStore.Peers[0].AcceptFromPeer),
            "PEER_CHANGED 应只更新策略字段");

        pump.Enqueue(Event(3, CoreEventTypes.PeerOffline, """{ "device_id": "peer_abc_123", "reason": "Timeout" }"""));
        Assert.IsTrue(await WaitUntilAsync(() => peerStore.Peers.Count == 1 && !peerStore.Peers[0].IsOnline),
            "PEER_OFFLINE 应把设备标记为离线");

        pump.Shutdown();
    }

    [TestMethod]
    public async Task Enqueue_TransferProgress_ShouldUpdateTransferStore()
    {
        var (pump, _, _, transferStore, _, _) = CreateSystem();

        pump.Enqueue(Event(1, CoreEventTypes.TransferProgress,
            """{ "transfer_id": "55555555-5555-5555-5555-555555555555", "bytes_done": 1024, "bytes_total": 2048 }"""));

        Assert.IsTrue(await WaitUntilAsync(() => transferStore.Transfers.Count == 1),
            "TransferStore 应增加 1 条传输记录（TRANSFER_PROGRESS）");
        var transfer = transferStore.Transfers[0];
        Assert.AreEqual("55555555-5555-5555-5555-555555555555", transfer.TransferId);
        Assert.AreEqual(1024L, transfer.ProcessedBytes);
        Assert.AreEqual(2048L, transfer.TotalBytes);
        Assert.AreEqual(0.5, transfer.Progress, 0.001, "进度计算应为 50%");

        // 幂等性：同一 transfer_id 的后续进度应更新原行而不是新增
        pump.Enqueue(Event(2, CoreEventTypes.TransferProgress,
            """{ "transfer_id": "55555555-5555-5555-5555-555555555555", "bytes_done": 2048, "bytes_total": 2048 }"""));
        Assert.IsTrue(await WaitUntilAsync(() =>
                transferStore.Transfers.Count == 1 && transferStore.Transfers[0].Progress >= 1.0),
            "同一 transfer_id 的进度更新应原地覆盖，不新增行");
        Assert.AreEqual(1, transferStore.Transfers.Count);

        pump.Shutdown();
    }

    [TestMethod]
    public async Task Enqueue_ContentCached_ShouldResolveAwaiterAndCompleteTransfer()
    {
        var (pump, _, _, transferStore, awaiter, _) = CreateSystem();

        pump.Enqueue(Event(1, CoreEventTypes.TransferProgress,
            """{ "transfer_id": "tr-cached-001", "bytes_done": 512, "bytes_total": 1024 }"""));
        Assert.IsTrue(await WaitUntilAsync(() => transferStore.Transfers.Count == 1),
            "CONTENT_CACHED 之前应有 1 条传输行");

        // 先注册 waiter，确保 Resolve 命中而不是进 pending
        var waitTask = awaiter.WaitAsync("tr-cached-001", CancellationToken.None);

        pump.Enqueue(Event(2, CoreEventTypes.ContentCached,
            """
            {
                "request_id": "req-cached-001",
                "transfer_id": "tr-cached-001",
                "local_ref": {
                    "kind": "text",
                    "item_id": "item-remote-001",
                    "mime": "text/plain",
                    "text_utf8": "hello",
                    "local_path": "C:\\cache\\blobs\\0123abcd",
                    "sha256": "0123abcd",
                    "total_bytes": 18
                }
            }
            """));

        var local = await waitTask.WaitAsync(TimeSpan.FromSeconds(5));
        Assert.AreEqual("tr-cached-001", local.TransferId);
        Assert.AreEqual("item-remote-001", local.ItemId);
        Assert.AreEqual("hello", local.TextUtf8);
        Assert.AreEqual("C:\\cache\\blobs\\0123abcd", local.LocalPath);
        Assert.AreEqual("text/plain", local.Mime);

        Assert.IsTrue(await WaitUntilAsync(() => transferStore.Transfers[0].State == "completed"),
            "CONTENT_CACHED 后对应传输应进入 completed 终态");

        pump.Shutdown();
    }

    [TestMethod]
    public async Task Enqueue_TransferFailed_ShouldFailAwaiter()
    {
        var (pump, _, _, transferStore, awaiter, _) = CreateSystem();

        var waitTask = awaiter.WaitAsync("tr-failed-001", CancellationToken.None);

        pump.Enqueue(Event(1, CoreEventTypes.TransferFailed,
            """{ "transfer_id": "tr-failed-001", "code": "NET_TIMEOUT", "message": "peer gone" }"""));

        await Assert.ThrowsExactlyAsync<InvalidOperationException>(
            async () => await waitTask.WaitAsync(TimeSpan.FromSeconds(5)));
        Assert.IsTrue(await WaitUntilAsync(() =>
                transferStore.Transfers.Count == 1 && transferStore.Transfers[0].State == "failed"),
            "TRANSFER_FAILED 应落为 failed 终态行");
        Assert.AreEqual("NET_TIMEOUT", transferStore.Transfers[0].Code);

        pump.Shutdown();
    }

    [TestMethod]
    public async Task Enqueue_ItemDeleted_ShouldRemoveFromHistoryStore()
    {
        var (pump, historyStore, _, _, _, _) = CreateSystem();

        pump.Enqueue(Event(1, CoreEventTypes.ItemMetaAdded, ItemMetaPayloadJson("item-to-delete")));
        Assert.IsTrue(await WaitUntilAsync(() => historyStore.Items.Count == 1),
            "删除前应先有 1 条历史记录");

        pump.Enqueue(Event(2, CoreEventTypes.ItemDeleted, """{ "item_id": "item-to-delete", "origin": "local" }"""));

        Assert.IsTrue(await WaitUntilAsync(() => historyStore.Items.Count == 0),
            "ITEM_DELETED 后 HistoryStore 应移除对应记录");

        pump.Shutdown();
    }

    [TestMethod]
    public async Task Enqueue_LegacyTopLevelMetaShape_ShouldBeDropped()
    {
        // 旧形态（无信封、meta 平铺在顶层）不再兼容：必须整条丢弃，不能落库。
        var (pump, historyStore, _, _, _, _) = CreateSystem();

        pump.Enqueue("""
        {
            "type": "ITEM_META_ADDED",
            "meta": {
                "item_id": "legacy-item",
                "kind": "text",
                "created_ts_ms": 1703923200000,
                "source_device_id": "device_local_01"
            }
        }
        """);

        await Task.Delay(100);
        Assert.AreEqual(0, historyStore.Items.Count, "没有信封的旧事件不得再被兼容");
        Assert.AreEqual(0, pump.LastSeq, "被丢弃的事件不得推进 seq 水位");

        pump.Shutdown();
    }

    [TestMethod]
    public async Task Enqueue_LowercaseType_ShouldBeDropped()
    {
        // 事件类型精确匹配：外壳不再做 ToUpperInvariant 归一化。
        var (pump, _, peerStore, _, _, _) = CreateSystem();

        pump.Enqueue(Event(1, "peer_changed",
            """{ "device_id": "peer_abc_123", "share_to_peer": true, "accept_from_peer": true }"""));

        await Task.Delay(100);
        Assert.AreEqual(0, peerStore.Peers.Count, "小写 type 不得被当成 PEER_CHANGED");

        pump.Shutdown();
    }

    [TestMethod]
    public async Task Enqueue_RemovedLoggingEventType_ShouldBeDropped()
    {
        // 4.5.6 约束 1：日志不走事件。旧外壳曾伪造的“日志写入事件”类型（LOGS_BATCH_WRITTEN）
        // 已从事件目录移除，外壳也不得再伪造/响应它 —— 整条丢弃，不推进任何投影。
        var (pump, historyStore, peerStore, transferStore, _, _) = CreateSystem();

        var received = 0;
        pump.EventReceived += _ => Interlocked.Increment(ref received);

        pump.Enqueue(Event(1, "LOGS_BATCH_WRITTEN", """{ "batch_count": 3 }"""));

        await Task.Delay(100);
        Assert.AreEqual(0, received, "已废弃的日志写入事件不是 Core 事件，应整条丢弃");
        Assert.AreEqual(0, historyStore.Items.Count);
        Assert.AreEqual(0, peerStore.Peers.Count);
        Assert.AreEqual(0, transferStore.Transfers.Count);

        pump.Shutdown();
    }

    [TestMethod]
    public void SetCoreInstance_Changed_ShouldClearLocalProjections()
    {
        var (pump, historyStore, peerStore, transferStore, _, ledger) = CreateSystem();

        historyStore.Upsert(new ItemMetaPayload { ItemId = "old-item", Kind = "text" });
        peerStore.Upsert(new PeerMetaPayload { DeviceId = "old-peer" });
        transferStore.Upsert(new TransferUpdatePayload { TransferId = "old-transfer", State = "downloading" });
        ledger.RegisterPending("req-old", "fp-old");

        Assert.AreEqual(1, historyStore.Items.Count);
        Assert.AreEqual(1, peerStore.Peers.Count);
        Assert.AreEqual(1, transferStore.Transfers.Count);
        Assert.AreEqual(1, ledger.PendingCount);

        // instance_id 变化 = Core 重建（账号切换/重启）：必须整体丢弃旧投影（4.8.1）。
        pump.SetCoreInstance("6d1c2b7a-0000-4000-8000-000000000002", 0, resetProjections: true);

        Assert.AreEqual(0, historyStore.Items.Count, "instance 变化应清空 HistoryStore");
        Assert.AreEqual(0, peerStore.Peers.Count, "instance 变化应清空 PeerStore");
        Assert.AreEqual(0, transferStore.Transfers.Count, "instance 变化应清空 TransferStore");
        Assert.AreEqual(0, ledger.PendingCount, "instance 变化应丢弃旧实例的 ingest 账本");

        pump.Shutdown();
    }

    [TestMethod]
    public async Task Enqueue_EventFromStaleInstance_ShouldBeIgnored()
    {
        var (pump, historyStore, _, _, _, _) = CreateSystem();

        pump.Enqueue(Event(1, CoreEventTypes.ItemMetaAdded, ItemMetaPayloadJson("stale-item"),
            instanceId: "6d1c2b7a-0000-4000-8000-0000000000ff"));

        await Task.Delay(100);
        Assert.AreEqual(0, historyStore.Items.Count, "旧实例的事件不得落到当前投影");
        Assert.AreEqual(0, pump.LastSeq, "旧实例的事件不得推进 seq 水位");

        pump.Shutdown();
    }

    [TestMethod]
    public void Upsert_ShouldBeIdempotentAndNotDowngradeTerminalState()
    {
        var store = new TransferStore();

        store.Upsert(new TransferUpdatePayload { TransferId = "t-1", State = "downloading", Received = 1, Total = 2 });
        store.Upsert(new TransferUpdatePayload { TransferId = "t-1", State = "downloading", Received = 2, Total = 2 });

        Assert.AreEqual(1, store.Transfers.Count, "同一 TransferId 只能有一行");
        Assert.AreEqual(2L, store.Transfers[0].Received);

        // 终态后迟到的非终态更新不得回退 UI 状态
        store.Upsert(new TransferUpdatePayload { TransferId = "t-1", State = "failed", Message = "boom" });
        store.Upsert(new TransferUpdatePayload { TransferId = "t-1", State = "downloading", Received = 0, Total = 2 });

        Assert.AreEqual(1, store.Transfers.Count);
        Assert.AreEqual("failed", store.Transfers[0].State);
    }

    [TestMethod]
    public void Upsert_ShouldCapCollectionSize()
    {
        var store = new TransferStore();

        for (var i = 0; i < TransferStore.MaxTransfers + 50; i++)
        {
            store.Upsert(new TransferUpdatePayload
            {
                TransferId = $"t-{i}",
                State = "completed",
                Received = i,
                Total = TransferStore.MaxTransfers + 50
            });
        }

        Assert.AreEqual(TransferStore.MaxTransfers, store.Transfers.Count, "集合不得超过上限");
        Assert.IsFalse(store.Transfers.Any(t => t.TransferId == "t-0"), "最老的终态行应被淘汰");
        Assert.IsTrue(store.Transfers.Any(t => t.TransferId == "t-249"), "最新行必须保留");
    }
}
