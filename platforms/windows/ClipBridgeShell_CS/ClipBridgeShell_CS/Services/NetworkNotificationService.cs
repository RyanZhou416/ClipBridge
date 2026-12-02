using System;
using System.Diagnostics;

using ClipBridgeShell_CS.Contracts.Services;
using ClipBridgeShell_CS.Core.Models.Events;
using ClipBridgeShell_CS.Core.Models.Notifications;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// 网络自愈的**用户可见出口**：把 Core 的两条自愈事件接到系统应用通知上
/// （F4 体验债 —— 在此之前 <see cref="IAppNotificationService.Show"/> 没有任何调用方）。
///
/// <para>规则（与核心文档 4.5.6 的事件语义一一对应）：</para>
/// <list type="bullet">
///   <item><c>NET_UNRECOVERABLE { attempts, reason }</c>：连续重建失败达上限、已放弃自动
///         重建 → 发“网络不可用”（正文含原因，<c>action=settings</c>）；
///         同一轮降级只发一条（事件在放弃后不再重发，这里再兜一次去重）；</item>
///   <item><c>CORE_PHASE{RUNNING}</c> 且此前处于 <c>DEGRADED</c>（或收到过
///         <c>NET_RECOVERING</c>/<c>NET_UNRECOVERABLE</c>）→ 发“网络已恢复”，
///         然后清掉降级态；首次进入 RUNNING 不算“恢复”，不发通知；</item>
///   <item><c>NET_RECOVERING</c>：只记“降级中”，不发通知（重建过程可能连续多次）。</item>
/// </list>
///
/// <para>失败降级：系统通知不可用（非打包模式下 <c>Register()</c> 失败是常态）时
/// <see cref="IAppNotificationService.Show"/> 返回 false 或抛异常 —— 这里**绝不**把异常
/// 传回事件泵，而是静默降级到应用内 Toast（<see cref="InAppToastService"/>）。</para>
/// </summary>
public sealed class NetworkNotificationService : IDisposable
{
    private readonly EventPumpService _eventPump;
    private readonly IAppNotificationService _notifications;
    private readonly InAppToastService _inAppToast;

    private readonly object _gate = new();
    private bool _started;
    private bool _disposed;
    /// <summary>曾进入过网络降级（CORE_PHASE{DEGRADED} / NET_RECOVERING / NET_UNRECOVERABLE）。</summary>
    private bool _degraded;
    /// <summary>本轮降级已经发过“网络不可用”，避免重复刷通知。</summary>
    private bool _unavailableNotified;

    public NetworkNotificationService(
        EventPumpService eventPump,
        IAppNotificationService notifications,
        InAppToastService inAppToast)
    {
        _eventPump = eventPump;
        _notifications = notifications;
        _inAppToast = inAppToast;
    }

    /// <summary>开始监听事件泵（幂等）。必须在系统通知 <c>Initialize()</c> 之前或同时调用。</summary>
    public void Start()
    {
        lock (_gate)
        {
            if (_started || _disposed)
            {
                return;
            }

            _started = true;
        }

        _eventPump.EventReceived += OnCoreEvent;
    }

    private void OnCoreEvent(CoreEvent coreEvent)
    {
        try
        {
            switch (coreEvent)
            {
                case NetUnrecoverableEvent unrecoverable:
                    OnNetUnrecoverable(unrecoverable.Payload);
                    break;

                case NetRecoveringEvent:
                    // 正在重建：只标记降级态（重建可能连续多次，不该每轮弹一条通知）。
                    MarkDegraded();
                    break;

                case CorePhaseEvent phase:
                    OnCorePhase(phase.Payload);
                    break;
            }
        }
        catch (Exception ex)
        {
            // 通知是“锦上添花”：任何异常都不能影响事件泵/其他订阅者。
            Debug.WriteLine($"[NetworkNotification] {coreEvent.Type} handling failed: {ex}");
        }
    }

    private void OnNetUnrecoverable(NetUnrecoverablePayload payload)
    {
        bool shouldNotify;
        lock (_gate)
        {
            _degraded = true;
            shouldNotify = !_unavailableNotified;
            _unavailableNotified = true;
        }

        if (!shouldNotify)
        {
            return;
        }

        var reason = payload.Reason?.Trim();
        Debug.WriteLine(
            $"[NetworkNotification] NET_UNRECOVERABLE attempts={payload.Attempts} reason={reason}");

        Raise(
            NetworkNotificationPayload.Unavailable(reason),
            NetworkNotificationPayload.UnavailableTitle,
            isSuccess: false);
    }

    private void OnCorePhase(CorePhasePayload payload)
    {
        var phase = payload.Phase ?? string.Empty;

        if (string.Equals(phase, "DEGRADED", StringComparison.OrdinalIgnoreCase))
        {
            MarkDegraded();
            return;
        }

        if (!string.Equals(phase, "RUNNING", StringComparison.OrdinalIgnoreCase))
        {
            return;
        }

        bool recovered;
        lock (_gate)
        {
            recovered = _degraded;
            _degraded = false;
            _unavailableNotified = false;
        }

        if (!recovered)
        {
            // 首次进入 RUNNING（启动完成）不是“恢复”，不发通知。
            return;
        }

        Debug.WriteLine("[NetworkNotification] CORE_PHASE RUNNING after DEGRADED → 网络已恢复");
        Raise(
            NetworkNotificationPayload.Recovered(),
            NetworkNotificationPayload.RecoveredTitle,
            isSuccess: true);
    }

    private void MarkDegraded()
    {
        lock (_gate)
        {
            _degraded = true;
        }
    }

    /// <summary>
    /// 发系统应用通知；不可用时静默降级到应用内 Toast（**永不抛**）。
    /// </summary>
    private void Raise(string payload, string fallbackTitle, bool isSuccess)
    {
        var delivered = false;
        try
        {
            delivered = _notifications.Show(payload);
        }
        catch (Exception ex)
        {
            // 非打包模式的常见路径：AppNotificationManager 未注册 → Show 抛 COMException。
            Debug.WriteLine($"[NetworkNotification] AppNotification unavailable: {ex.Message}");
        }

        if (delivered)
        {
            return;
        }

        if (!_inAppToast.Show(fallbackTitle, isSuccess))
        {
            Debug.WriteLine($"[NetworkNotification] notification dropped (no system toast, no in-app toast): {fallbackTitle}");
        }
    }

    public void Dispose()
    {
        lock (_gate)
        {
            if (_disposed)
            {
                return;
            }

            _disposed = true;

            if (!_started)
            {
                return;
            }

            _started = false;
        }

        _eventPump.EventReceived -= OnCoreEvent;
    }
}
