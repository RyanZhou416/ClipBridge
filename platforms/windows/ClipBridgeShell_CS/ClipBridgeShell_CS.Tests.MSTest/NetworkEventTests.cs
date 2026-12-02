using System;
using System.Diagnostics;
using System.Threading.Tasks;
using ClipBridgeShell_CS.Core.Models.Events;
using ClipBridgeShell_CS.Core.Models.Notifications;
using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.Stores;
using Microsoft.VisualStudio.TestTools.UnitTesting;

namespace ClipBridgeShell_CS.Tests.MSTest;

/// <summary>
/// F1/F4 回归：网络自愈的两条新事件（<c>NET_RECOVERING</c> / <c>NET_UNRECOVERABLE</c>）
/// 必须被外壳**精确**解析（解析器是严格白名单：未知 type 会整条丢弃），
/// 且通知载荷/激活参数分发与 Core 的契约逐字一致。
/// </summary>
[TestClass]
public class NetworkEventTests
{
    private const string Instance = "6d1c2b7a-0000-4000-8000-0000000000f1";

    private static string Event(long seq, string type, string payloadJson)
        => $$"""
        {
            "instance_id": "{{Instance}}",
            "seq": {{seq}},
            "ts_ms": 1730000001000,
            "type": "{{type}}",
            "payload": {{payloadJson}}
        }
        """;

    [TestMethod]
    public void Parse_NetRecovering_ShouldExposeAttemptAndReason()
    {
        var json = Event(7, "NET_RECOVERING", """{"attempt":3,"reason":"control endpoint (accept returned None)"}""");

        Assert.IsTrue(
            CoreEventParser.TryParse(json, out var coreEvent, out var error),
            $"NET_RECOVERING 必须被解析（否则外壳报 unknown event type）: {error}");
        Assert.IsInstanceOfType<NetRecoveringEvent>(coreEvent);
        var recovering = (NetRecoveringEvent)coreEvent!;
        Assert.AreEqual(CoreEventType.NetRecovering, recovering.Type);
        Assert.AreEqual(3L, recovering.Payload.Attempt);
        Assert.AreEqual("control endpoint (accept returned None)", recovering.Payload.Reason);
        Assert.AreEqual(7L, recovering.Seq);
        Assert.AreEqual(Instance, recovering.InstanceId);
        Assert.AreEqual(1730000001000L, recovering.TsMs);
    }

    [TestMethod]
    public void Parse_NetUnrecoverable_ShouldExposeAttemptsAndReason()
    {
        var json = Event(8, "NET_UNRECOVERABLE", """{"attempts":10,"reason":"transport init failed: address in use"}""");

        Assert.IsTrue(
            CoreEventParser.TryParse(json, out var coreEvent, out var error),
            $"NET_UNRECOVERABLE 必须被解析（否则外壳报 unknown event type）: {error}");
        Assert.IsInstanceOfType<NetUnrecoverableEvent>(coreEvent);
        var unrecoverable = (NetUnrecoverableEvent)coreEvent!;
        Assert.AreEqual(CoreEventType.NetUnrecoverable, unrecoverable.Type);
        Assert.AreEqual(10L, unrecoverable.Payload.Attempts);
        Assert.AreEqual("transport init failed: address in use", unrecoverable.Payload.Reason);
    }

    /// <summary>
    /// 事件类型字符串必须与 Core 的 <c>api/events.rs</c> 逐字一致；
    /// 解析器不接受大小写变体（严格白名单，不做归一化）。
    ///
    /// 逐字一致不在这里直接比常量（两个常量相等是编译期事实，断言它恒真）：由上面两条
    /// “拿 Core 真实事件 JSON 去解析”的用例保证 —— 一旦常量改名，它们立刻失败。
    /// </summary>
    [TestMethod]
    public void EventTypeStrings_AreExactAndStrict()
    {
        Assert.IsTrue(CoreEventTypes.TryParse("NET_RECOVERING", out var recovering));
        Assert.AreEqual(CoreEventType.NetRecovering, recovering);
        Assert.IsTrue(CoreEventTypes.TryParse("NET_UNRECOVERABLE", out var unrecoverable));
        Assert.AreEqual(CoreEventType.NetUnrecoverable, unrecoverable);

        Assert.IsFalse(
            CoreEventTypes.TryParse("net_recovering", out _),
            "解析器不做大小写归一化：小写变体必须被拒绝");
    }

    /// <summary>两条新事件走事件泵全链路（解析 → 分发 → 订阅者），payload 不被吞掉。</summary>
    [TestMethod]
    public async Task EventPump_DispatchesNetworkEventsToSubscribers()
    {
        var pump = new EventPumpService(
            new HistoryStore(),
            new PeerStore(),
            new TransferStore(),
            new ContentFetchAwaiter());
        pump.SetCoreInstance(Instance, 0, resetProjections: true);

        NetUnrecoverablePayload? seen = null;
        pump.EventReceived += coreEvent =>
        {
            if (coreEvent is NetUnrecoverableEvent unrecoverable)
            {
                seen = unrecoverable.Payload;
            }
        };

        pump.Enqueue(Event(1, "NET_UNRECOVERABLE", """{"attempts":10,"reason":"boom"}"""));

        var deadline = Stopwatch.StartNew();
        while (seen is null && deadline.ElapsedMilliseconds < 5000)
        {
            await Task.Delay(10);
        }

        Assert.IsNotNull(seen, "订阅者必须收到 NET_UNRECOVERABLE（关键通道不可丢）");
        Assert.AreEqual(10L, seen!.Attempts);
        Assert.AreEqual("boom", seen.Reason);

        pump.Shutdown();
    }

    /// <summary>
    /// “网络不可用”通知：标题固定、正文含原因、带 <c>action=settings</c>，
    /// 且原因里的 XML 元字符必须被转义（否则整条 toast 无法解析）。
    /// </summary>
    [TestMethod]
    public void UnavailablePayload_CarriesReasonAndSettingsAction()
    {
        var payload = NetworkNotificationPayload.Unavailable("address in use & <retry>");

        StringAssert.StartsWith(payload, "<toast launch=\"action=settings\">");
        StringAssert.Contains(payload, NetworkNotificationPayload.UnavailableTitle);
        StringAssert.Contains(payload, "address in use &amp; &lt;retry&gt;");
        StringAssert.Contains(payload, "arguments=\"action=settings\"");
        StringAssert.Contains(payload, "activationType=\"foreground\"");
        Assert.IsFalse(
            payload.Contains("<retry>", StringComparison.Ordinal),
            "原因里的 XML 元字符必须转义，不能原样拼进 toast");
    }

    [TestMethod]
    public void UnavailablePayload_FallsBackWhenReasonMissing()
    {
        var payload = NetworkNotificationPayload.Unavailable(null);
        StringAssert.Contains(payload, NetworkNotificationPayload.UnavailableTitle);
        StringAssert.Contains(payload, "action=settings");
        Assert.IsTrue(payload.Length > 100, "空原因也要有可读的兜底正文");
    }

    [TestMethod]
    public void RecoveredPayload_HasRecoveredTitle()
    {
        var payload = NetworkNotificationPayload.Recovered();
        StringAssert.Contains(payload, NetworkNotificationPayload.RecoveredTitle);
        StringAssert.Contains(payload, "action=settings");
    }

    /// <summary>
    /// 激活参数解析：<c>action</c> 区分出来；未知 action / 空参数返回 null
    /// （旧实现的 “TODO” 对话框已删除，未知参数必须什么都不做）。
    /// </summary>
    [TestMethod]
    public void TryParseAction_ReadsActionKeyAndIgnoresUnknown()
    {
        Assert.AreEqual(NotificationActions.Settings, NetworkNotificationPayload.TryParseAction("action=settings"));
        Assert.AreEqual(
            NotificationActions.Settings,
            NetworkNotificationPayload.TryParseAction("foo=1&action=settings&bar=2"));
        // 解析器不改写值（键名大小写不敏感，值原样返回）；分发端按 OrdinalIgnoreCase 比较。
        Assert.IsTrue(
            string.Equals(
                NetworkNotificationPayload.TryParseAction("Action=Settings"),
                NotificationActions.Settings,
                StringComparison.OrdinalIgnoreCase),
            "键名大小写不敏感，值按不区分大小写匹配 action");
        Assert.IsNull(NetworkNotificationPayload.TryParseAction(null));
        Assert.IsNull(NetworkNotificationPayload.TryParseAction(""));
        Assert.IsNull(NetworkNotificationPayload.TryParseAction("action="));
        Assert.IsNull(NetworkNotificationPayload.TryParseAction("other=settings"));
    }
}
