using ClipBridgeShell_CS.Services;

namespace ClipBridgeShell_CS.Tests.MSTest;

/// <summary>
/// 设备策略写入的确定性隔离测试：不启动 Core、不碰 FFI/SQLite/UI。
/// 覆盖排队等待、严格串行、失败不阻塞后续、以及“最新意图优先”的登记/结算语义。
/// </summary>
[TestClass]
public class CorePolicySerializationTests
{
    [TestMethod]
    public async Task SerializedTail_QueuesBehindInFlightWork_AndCompletesInEnqueueOrder()
    {
        var tail = new SerializedTaskTail();
        var firstStarted = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var releaseFirst = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var order = new List<string>();
        var active = 0;
        var maxActive = 0;

        var first = tail.Enqueue(async () =>
        {
            Enter();
            lock (order)
            {
                order.Add("first-start");
            }

            firstStarted.TrySetResult();

            await releaseFirst.Task.ConfigureAwait(false);

            lock (order)
            {
                order.Add("first-end");
            }

            Exit();
        });

        await firstStarted.Task.WaitAsync(TimeSpan.FromSeconds(5));

        var second = tail.Enqueue(() =>
        {
            Enter();
            lock (order)
            {
                order.Add("second");
            }

            Exit();
            return Task.CompletedTask;
        });

        var third = tail.Enqueue(() =>
        {
            Enter();
            lock (order)
            {
                order.Add("third");
            }

            Exit();
            return Task.CompletedTask;
        });

        // 第二个操作必须还在等待第一个：这正是“慢写入期间继续点开关”的排队语义。
        Assert.IsFalse(second.IsCompleted, "second operation must wait for the in-flight first operation");
        Assert.IsFalse(third.IsCompleted, "third operation must wait for the in-flight first operation");

        releaseFirst.TrySetResult();

        await Task.WhenAll(first, second, third).WaitAsync(TimeSpan.FromSeconds(5));

        CollectionAssert.AreEqual(
            new[] { "first-start", "first-end", "second", "third" },
            order);
        Assert.AreEqual(1, maxActive, "policy operations must never overlap");

        void Enter()
        {
            var now = Interlocked.Increment(ref active);
            if (now > maxActive)
            {
                maxActive = now;
            }
        }

        void Exit()
        {
            Interlocked.Decrement(ref active);
        }
    }

    [TestMethod]
    public async Task SerializedTail_ContinuesAfterFailure_AndOnlyFailedCallerSeesException()
    {
        var tail = new SerializedTaskTail();
        var secondRan = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);

        var first = tail.Enqueue(() => throw new InvalidOperationException("simulated policy write failure"));
        var second = tail.Enqueue(() =>
        {
            secondRan.TrySetResult();
            return Task.CompletedTask;
        });

        await Assert.ThrowsExactlyAsync<InvalidOperationException>(() => first)
            .WaitAsync(TimeSpan.FromSeconds(5));

        await secondRan.Task.WaitAsync(TimeSpan.FromSeconds(5));
        await second.WaitAsync(TimeSpan.FromSeconds(5));

        Assert.IsTrue(second.IsCompletedSuccessfully, "a failed write must not block the next queued write");
    }

    [TestMethod]
    public void IntentRegistry_KeepsNewestIntent_AndOldSettlementCannotClearIt()
    {
        var registry = new PeerPolicyIntentRegistry();

        var first = registry.Record("peer-1", shareTo: true, acceptFrom: null);
        var second = registry.Record("peer-1", shareTo: false, acceptFrom: null);

        Assert.IsTrue(registry.TryGet("peer-1", out var shareTo, out var acceptFrom));
        Assert.AreEqual(false, shareTo);
        Assert.IsNull(acceptFrom);

        // 旧写入（true）结束时不能清掉用户后来点的 false。
        registry.Settle("peer-1", shareChanged: true, acceptChanged: false, first);

        Assert.IsTrue(registry.TryGet("peer-1", out shareTo, out _));
        Assert.AreEqual(false, shareTo, "latest intent must survive an older write completing");

        registry.Settle("peer-1", shareChanged: true, acceptChanged: false, second);

        Assert.IsFalse(registry.TryGet("peer-1", out _, out _), "settling the latest write clears the intent");
        Assert.AreEqual(0, registry.Count);
    }

    [TestMethod]
    public void IntentRegistry_ClearDropsPendingIntentsWithoutTouchingTheTail()
    {
        var registry = new PeerPolicyIntentRegistry();
        registry.Record("peer-3", shareTo: true, acceptFrom: null);
        Assert.AreEqual(1, registry.Count);

        // 模拟 shutdown/重新初始化时的生命周期切换：旧账号意图必须整体丢弃。
        registry.Clear();

        Assert.AreEqual(0, registry.Count);
        Assert.IsFalse(registry.TryGet("peer-3", out _, out _));
    }

    [TestMethod]
    public void IntentRegistry_TracksShareAndAcceptIndependently()
    {
        var registry = new PeerPolicyIntentRegistry();

        var share = registry.Record("peer-2", shareTo: true, acceptFrom: null);
        var accept = registry.Record("peer-2", shareTo: null, acceptFrom: false);

        Assert.IsTrue(registry.TryGet("peer-2", out var shareTo, out var acceptFrom));
        Assert.AreEqual(true, shareTo);
        Assert.AreEqual(false, acceptFrom);

        // 旧 share 意图结束：只清 share，最新的 accept 意图必须保留。
        registry.Settle("peer-2", shareChanged: true, acceptChanged: false, share);

        Assert.IsTrue(registry.TryGet("peer-2", out shareTo, out acceptFrom));
        Assert.IsNull(shareTo);
        Assert.AreEqual(false, acceptFrom);

        registry.Settle("peer-2", shareChanged: false, acceptChanged: true, accept);

        Assert.IsFalse(registry.TryGet("peer-2", out _, out _));
    }
}
