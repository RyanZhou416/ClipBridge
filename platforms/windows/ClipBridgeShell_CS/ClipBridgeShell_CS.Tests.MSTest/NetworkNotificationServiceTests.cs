using System;
using System.Collections.Generic;
using System.Collections.Specialized;
using System.Diagnostics;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;

using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Models.Events;
using ClipBridgeShell_CS.Core.Models.Notifications;
using ClipBridgeShell_CS.Helpers;
using ClipBridgeShell_CS.Services;
using ClipBridgeShell_CS.Stores;
using ClipBridgeShell_CS.ViewModels;

using Microsoft.UI.Xaml.Navigation;
using Microsoft.VisualStudio.TestTools.UnitTesting;

namespace ClipBridgeShell_CS.Tests.MSTest;

/// <summary>
/// F4（体验债）：系统应用通知的**真实用例** —— 网络自愈。
///
/// <para>覆盖三件事（都是此前完全没有测试的死架子）：</para>
/// <list type="number">
///   <item><c>NET_UNRECOVERABLE</c> → 发“网络不可用”（含原因、<c>action=settings</c>），同一轮只发一次；</item>
///   <item>从 <c>DEGRADED</c> 回到 <c>RUNNING</c> → 发“网络已恢复”；首次进入 RUNNING 不发；</item>
///   <item><c>Show()</c> 返回 false / 抛异常时静默降级（应用内 Toast），**绝不**把异常抛回事件泵。</item>
/// </list>
/// </summary>
[TestClass]
public class NetworkNotificationServiceTests
{
    private const string Instance = "6d1c2b7a-0000-4000-8000-0000000000f2";

    private static string Event(long seq, string type, string payloadJson)
        => $$"""
        {
            "instance_id": "{{Instance}}",
            "seq": {{seq}},
            "ts_ms": 1730000002000,
            "type": "{{type}}",
            "payload": {{payloadJson}}
        }
        """;

    /// <summary>记录所有 Show() 调用的假通知服务；可配置返回值/抛出。</summary>
    private sealed class RecordingNotificationService : IAppNotificationService
    {
        private readonly List<string> _payloads = new();

        public bool ShowResult { get; set; } = true;

        public bool ThrowOnShow
        {
            get; set;
        }

        public int ShowCalls
        {
            get
            {
                lock (_payloads)
                {
                    return _payloads.Count;
                }
            }
        }

        public IReadOnlyList<string> Payloads
        {
            get
            {
                lock (_payloads)
                {
                    return _payloads.ToList();
                }
            }
        }

        public void Initialize()
        {
        }

        public bool Show(string payload)
        {
            lock (_payloads)
            {
                _payloads.Add(payload);
            }

            if (ThrowOnShow)
            {
                throw new InvalidOperationException("AppNotificationManager is not registered (unpackaged)");
            }

            return ShowResult;
        }

        public NameValueCollection ParseArguments(string arguments) => new();

        public void Unregister()
        {
        }
    }

    private static (EventPumpService Pump, RecordingNotificationService Notifications, NetworkNotificationService Service)
        CreateSystem(bool showResult = true, bool throwOnShow = false)
    {
        var pump = new EventPumpService(
            new HistoryStore(),
            new PeerStore(),
            new TransferStore(),
            new ContentFetchAwaiter());
        pump.SetCoreInstance(Instance, 0, resetProjections: true);

        var notifications = new RecordingNotificationService
        {
            ShowResult = showResult,
            ThrowOnShow = throwOnShow,
        };
        var service = new NetworkNotificationService(pump, notifications, new InAppToastService());
        service.Start();
        return (pump, notifications, service);
    }

    private static async Task<bool> WaitUntilAsync(Func<bool> condition, int timeoutMs = 5000)
    {
        var sw = Stopwatch.StartNew();
        while (!condition())
        {
            if (sw.ElapsedMilliseconds >= timeoutMs)
            {
                return false;
            }

            await Task.Delay(10);
        }

        return true;
    }

    [TestMethod]
    public async Task NetUnrecoverable_ShowsUnavailableNotificationOnce()
    {
        var (pump, notifications, service) = CreateSystem();
        try
        {
            pump.Enqueue(Event(1, "NET_UNRECOVERABLE", """{"attempts":10,"reason":"transport init failed"}"""));

            Assert.IsTrue(await WaitUntilAsync(() => notifications.ShowCalls == 1),
                "NET_UNRECOVERABLE 必须发一条系统通知（此前 Show() 没有任何调用方）");

            var payload = notifications.Payloads[0];
            StringAssert.Contains(payload, "网络不可用");
            StringAssert.Contains(payload, "transport init failed");
            StringAssert.Contains(payload, "action=settings");

            // 同一轮降级再收到一次：不重复刷通知。
            pump.Enqueue(Event(2, "NET_UNRECOVERABLE", """{"attempts":10,"reason":"transport init failed"}"""));
            await Task.Delay(150);
            Assert.AreEqual(1, notifications.ShowCalls, "同一轮降级只应通知一次");
        }
        finally
        {
            service.Dispose();
            pump.Shutdown();
        }
    }

    [TestMethod]
    public async Task RunningAfterDegraded_ShowsRecoveredNotification()
    {
        var (pump, notifications, service) = CreateSystem();
        try
        {
            pump.Enqueue(Event(1, "NET_RECOVERING", """{"attempt":2,"reason":"endpoint accept stream ended"}"""));
            pump.Enqueue(Event(2, "CORE_PHASE", """{"phase":"DEGRADED","step":"net.restarting"}"""));
            pump.Enqueue(Event(3, "CORE_PHASE", """{"phase":"RUNNING","step":"net.recovered"}"""));

            Assert.IsTrue(await WaitUntilAsync(() => notifications.ShowCalls == 1),
                "从 DEGRADED 回到 RUNNING 必须发一条“网络已恢复”");
            StringAssert.Contains(notifications.Payloads[0], "网络已恢复");
        }
        finally
        {
            service.Dispose();
            pump.Shutdown();
        }
    }

    [TestMethod]
    public async Task FirstRunningPhase_DoesNotNotify()
    {
        var (pump, notifications, service) = CreateSystem();
        try
        {
            // 启动完成：INITIALIZING → RUNNING，从未降级，不该当成“恢复”发通知。
            pump.Enqueue(Event(1, "CORE_PHASE", """{"phase":"INITIALIZING"}"""));
            pump.Enqueue(Event(2, "CORE_PHASE", """{"phase":"RUNNING"}"""));

            await Task.Delay(200);
            Assert.AreEqual(0, notifications.ShowCalls, "首次进入 RUNNING 不是“恢复”");
        }
        finally
        {
            service.Dispose();
            pump.Shutdown();
        }
    }

    [TestMethod]
    public async Task ShowFailure_IsSilentlyDegraded()
    {
        // 非打包模式：Register() 失败 → Show 抛异常。通知服务必须吞掉，事件泵继续工作。
        var (pump, notifications, service) = CreateSystem(throwOnShow: true);
        try
        {
            pump.Enqueue(Event(1, "NET_UNRECOVERABLE", """{"attempts":10,"reason":"boom"}"""));
            Assert.IsTrue(await WaitUntilAsync(() => notifications.ShowCalls == 1),
                "Show 抛异常前必须已经被调用（异常不得中断事件泵之前的路径）");

            // 恢复 → 再一轮不可用：每一轮降级各自通知一次（恢复复位去重状态）。
            pump.Enqueue(Event(2, "CORE_PHASE", """{"phase":"RUNNING"}"""));
            pump.Enqueue(Event(3, "NET_UNRECOVERABLE", """{"attempts":10,"reason":"boom2"}"""));

            Assert.IsTrue(await WaitUntilAsync(() => notifications.ShowCalls == 3),
                "Show 抛异常后必须继续处理后续事件（静默降级）：恢复 + 新一轮不可用共 3 次");
        }
        finally
        {
            service.Dispose();
            pump.Shutdown();
        }
    }

    [TestMethod]
    public async Task ShowReturningFalse_FallsBackWithoutThrowing()
    {
        var (pump, notifications, service) = CreateSystem(showResult: false);
        try
        {
            pump.Enqueue(Event(1, "NET_UNRECOVERABLE", """{"attempts":10,"reason":"boom"}"""));

            Assert.IsTrue(await WaitUntilAsync(() => notifications.ShowCalls == 1),
                "Show 返回 false 也必须已经被调用（调用方据此降级到应用内 Toast）");

            // 没有窗口/订阅方时应用内 Toast 返回 false：这是允许的静默降级，不得抛。
            // 从 DEGRADED 恢复会再发一条“网络已恢复”，因此这里应当变成 2 次。
            pump.Enqueue(Event(2, "CORE_PHASE", """{"phase":"RUNNING"}"""));
            Assert.IsTrue(await WaitUntilAsync(() => notifications.ShowCalls == 2),
                "降级到应用内 Toast 后，恢复事件仍要尝试系统通知（每次一条，不重复）");
        }
        finally
        {
            service.Dispose();
            pump.Shutdown();
        }
    }

    /// <summary>
    /// 通知激活分发（纯映射）：<c>action=settings</c> → 设置页；未知/缺失 → null
    /// （旧实现弹 “TODO: Handle notification activations.” 对话框的行为已删除）。
    /// </summary>
    [TestMethod]
    public void ResolveTargetPage_MapsSettingsActionOnly()
    {
        var settingsPage = typeof(SettingsViewModel).FullName;

        Assert.AreEqual(settingsPage, NotificationActionRouter.ResolveTargetPage("action=settings"));
        Assert.AreEqual(settingsPage, NotificationActionRouter.ResolveTargetPage("action=Settings"));
        Assert.IsNull(NotificationActionRouter.ResolveTargetPage("action=unknown"));
        Assert.IsNull(NotificationActionRouter.ResolveTargetPage(null));
        Assert.IsNull(NotificationActionRouter.ResolveTargetPage(""));
    }

    /// <summary>没有窗口时（单测/退出中）导航只返回 false，绝不抛。</summary>
    [TestMethod]
    public void TryNavigate_WithoutWindow_ReturnsFalse()
    {
        Assert.IsFalse(NotificationActionRouter.TryNavigate("action=settings", new NullNavigationService()));
    }

    private sealed class NullNavigationService : INavigationService
    {
        public event NavigatedEventHandler? Navigated
        {
            add
            {
            }
            remove
            {
            }
        }

        public bool CanGoBack => false;

        public Microsoft.UI.Xaml.Controls.Frame? Frame
        {
            get => null;
            set
            {
            }
        }

        public bool NavigateTo(string pageKey, object? parameter = null, bool clearNavigation = false) => true;

        public bool GoBack() => false;
    }
}
