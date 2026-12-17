using System.Globalization;

using Microsoft.UI.Xaml;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Read-only UI projection of a Core transfer task (ADR-011). The six visible
/// states come from Core unchanged; <c>reason</c> only annotates the state.
/// </summary>
public sealed class TransferTaskItemView
{
    private TransferTaskItemView(NativeCore.TransferTask task, string? peerName)
    {
        Task = task;
        TaskId = task.TaskId;
        EndpointId = task.EndpointId;
        PeerName = string.IsNullOrWhiteSpace(peerName)
            ? PeerItemView.FormatShortEndpointId(task.EndpointId)
            : peerName.Trim();

        DirectionText = task.Direction == NativeCore.TransferDirection.Incoming ? "接收" : "发送";
        StateText = task.State switch
        {
            NativeCore.TransferTaskState.Queued => "排队中",
            NativeCore.TransferTaskState.Running => "传输中",
            NativeCore.TransferTaskState.Paused => "已暂停",
            NativeCore.TransferTaskState.Completed => "已完成",
            NativeCore.TransferTaskState.Failed => "失败",
            NativeCore.TransferTaskState.Cancelled => "已取消",
            _ => task.State.ToString(),
        };
        ReasonText = MapReason(task.State, task.Reason);
        FilesText = $"{task.FilesDone} / {task.FilesTotal}";
        BytesText = $"{FormatBytes(task.BytesDone)} / {FormatBytes(task.BytesTotal)}";
        ProgressPercent = ComputeProgress(task);
        ProgressText = ProgressPercent.ToString("0", CultureInfo.InvariantCulture) + "%";

        var detail = new List<string>();
        if (task.FilesFailed > 0) detail.Add($"失败文件 {task.FilesFailed}");
        if (task.RetryCount > 0) detail.Add($"重试 {task.RetryCount}");
        if (task.LastErrorCode is { } code) detail.Add($"错误码 {code}");
        if (!string.IsNullOrWhiteSpace(task.LastError)) detail.Add(task.LastError.Trim());
        DetailText = string.Join(" · ", detail);
        DestinationText = string.IsNullOrWhiteSpace(task.DestinationRoot)
            ? string.Empty
            : $"保存位置: {task.DestinationRoot}";
    }

    public NativeCore.TransferTask Task
    {
        get;
    }

    public string TaskId
    {
        get;
    }

    public string EndpointId
    {
        get;
    }

    public string PeerName
    {
        get;
    }

    public string DirectionText
    {
        get;
    }

    public string StateText
    {
        get;
    }

    public string ReasonText
    {
        get;
    }

    public string FilesText
    {
        get;
    }

    public string BytesText
    {
        get;
    }

    public double ProgressPercent
    {
        get;
    }

    public string ProgressText
    {
        get;
    }

    public string DetailText
    {
        get;
    }

    public string DestinationText
    {
        get;
    }

    public bool IsIncomingApproval =>
        Task.Direction == NativeCore.TransferDirection.Incoming
        && Task.State == NativeCore.TransferTaskState.Queued
        && string.Equals(Task.Reason, "awaiting_accept", StringComparison.Ordinal);

    public bool CanAcceptOrReject => IsIncomingApproval;

    public bool CanPause => Task.State is NativeCore.TransferTaskState.Running or NativeCore.TransferTaskState.Queued;

    public bool CanResume => Task.State == NativeCore.TransferTaskState.Paused;

    public bool CanCancel => Task.State is NativeCore.TransferTaskState.Queued
        or NativeCore.TransferTaskState.Running
        or NativeCore.TransferTaskState.Paused;

    public bool CanRetry => Task.State is NativeCore.TransferTaskState.Failed or NativeCore.TransferTaskState.Cancelled;

    public bool CanOpenDestination =>
        Task.State == NativeCore.TransferTaskState.Completed && !string.IsNullOrWhiteSpace(Task.DestinationRoot);

    public Visibility AcceptVisibility => CanAcceptOrReject ? Visibility.Visible : Visibility.Collapsed;

    public Visibility RejectVisibility => CanAcceptOrReject ? Visibility.Visible : Visibility.Collapsed;

    public Visibility PauseVisibility => CanPause ? Visibility.Visible : Visibility.Collapsed;

    public Visibility ResumeVisibility => CanResume ? Visibility.Visible : Visibility.Collapsed;

    public Visibility CancelVisibility => CanCancel ? Visibility.Visible : Visibility.Collapsed;

    public Visibility RetryVisibility => CanRetry ? Visibility.Visible : Visibility.Collapsed;

    public Visibility OpenDestinationVisibility => CanOpenDestination ? Visibility.Visible : Visibility.Collapsed;

    public Visibility ReasonVisibility => ReasonText.Length > 0 ? Visibility.Visible : Visibility.Collapsed;

    public Visibility DetailVisibility => DetailText.Length > 0 ? Visibility.Visible : Visibility.Collapsed;

    public Visibility DestinationVisibility => DestinationText.Length > 0 ? Visibility.Visible : Visibility.Collapsed;

    public static TransferTaskItemView Create(NativeCore.TransferTask task, string? peerName = null)
    {
        ArgumentNullException.ThrowIfNull(task);
        return new TransferTaskItemView(task, peerName);
    }

    public static string FormatBytes(ulong bytes)
    {
        const double KiB = 1024;
        const double MiB = KiB * 1024;
        const double GiB = MiB * 1024;
        if (bytes >= GiB) return (bytes / GiB).ToString("0.##", CultureInfo.InvariantCulture) + " GiB";
        if (bytes >= MiB) return (bytes / MiB).ToString("0.##", CultureInfo.InvariantCulture) + " MiB";
        if (bytes >= KiB) return (bytes / KiB).ToString("0.##", CultureInfo.InvariantCulture) + " KiB";
        return bytes.ToString(CultureInfo.InvariantCulture) + " B";
    }

    private static double ComputeProgress(NativeCore.TransferTask task)
    {
        if (task.State == NativeCore.TransferTaskState.Completed) return 100;
        if (task.BytesTotal > 0) return Math.Clamp(task.BytesDone * 100.0 / task.BytesTotal, 0, 100);
        if (task.FilesTotal > 0) return Math.Clamp(task.FilesDone * 100.0 / task.FilesTotal, 0, 100);
        return 0;
    }

    private static string MapReason(NativeCore.TransferTaskState state, string? reason)
    {
        if (string.IsNullOrWhiteSpace(reason)) return string.Empty;
        var raw = reason.Trim();
        var key = raw.ToLowerInvariant();
        return state switch
        {
            NativeCore.TransferTaskState.Queued => key switch
            {
                "awaiting_accept" => "等待接收确认",
                "peer_offline" => "对端离线，等待重连",
                "waiting_network" => "等待网络恢复",
                "offering" => "等待对端响应",
                "hashing" => "校验中（准备文件）",
                "retry_backoff" => "重试等待中",
                "app_restart" => "重启恢复",
                _ => raw,
            },
            NativeCore.TransferTaskState.Running => key switch
            {
                "verifying" => "校验中",
                "resuming" => "续传中",
                _ => raw,
            },
            NativeCore.TransferTaskState.Paused => key switch
            {
                "system_suspend" or "system_sleep" => "系统休眠暂停",
                "user" => "用户暂停",
                _ => raw,
            },
            _ => raw,
        };
    }
}
