using ClipBridgeShell_CS.Core.Models;

using Microsoft.UI.Xaml.Controls;

using NativeCore = global::ClipBridge.Native.Core;
using TransferState = global::ClipBridge.Native.Core.TransferTaskState;

namespace ClipBridgeShell_CS.ViewModels;

// Command execution, store/peer subscriptions and task projection for the
// Transfers page. Commands only forward to Core; state comes back via stores.
public sealed partial class TransfersViewModel
{
    private async Task ControlAsync(TransferTaskItemView item, NativeCore.TransferControlAction action)
    {
        if (!IsCoreReady) return;
        if (!_busyTasks.Add(item.TaskId)) return;
        try
        {
            var updated = await Core.ControlTransferTaskAsync(item.TaskId, action).ConfigureAwait(true);
            _transfers.Upsert(updated);
            SetBanner("任务已更新", DescribeAction(action, updated), InfoBarSeverity.Informational);
        }
        catch (Exception error)
        {
            SetBanner("任务操作失败", DevicesViewModel.DescribeCoreError(error), InfoBarSeverity.Error);
        }
        finally
        {
            _busyTasks.Remove(item.TaskId);
        }
    }

    private void OnCoreStateChanged(CoreState state) => DispatchIfAlive(() =>
    {
        OnPropertyChanged(nameof(IsCoreReady));
        OnPropertyChanged(nameof(CanRefresh));
        OnPropertyChanged(nameof(CanSend));
        if (state == CoreState.Ready) _ = RefreshAsync();
    });

    private void OnTransfersChanged(object? sender, EventArgs e) => DispatchIfAlive(() =>
    {
        RefreshTasks();
        PromptPendingApprovals();
    });

    private void OnIncomingApprovalRequested(object? sender, NativeCore.TransferTask task) => DispatchIfAlive(() =>
    {
        RefreshTasks();
        if (_prompted.Add(task.TaskId)) ApprovalPromptRequested?.Invoke(this, BuildItem(task));
    });

    private void OnPeersChanged(object? sender, EventArgs e) => DispatchIfAlive(() =>
    {
        RefreshTargets();
        RefreshTasks();
    });

    private void DispatchIfAlive(Action action)
    {
        if (Volatile.Read(ref _disposed) == 0) RunOnUi(action);
    }

    private void RefreshTargets()
    {
        var previousId = _selectedTarget?.EndpointId;
        _targets.Clear();
        foreach (var peer in _peers.GetSnapshot())
        {
            if (peer.TrustState != NativeCore.TrustState.Trusted || !peer.ShareTo) continue;
            _targets.Add(PeerItemView.Create(peer));
        }

        SelectedTarget = previousId is null
            ? null
            : _targets.FirstOrDefault(target => string.Equals(target.EndpointId, previousId, StringComparison.Ordinal));
        OnPropertyChanged(nameof(TargetHint));
    }

    private void RefreshTasks()
    {
        _tasks.Clear();
        foreach (var task in _transfers.GetSnapshot())
        {
            if (!Matches(task)) continue;
            _tasks.Add(BuildItem(task));
        }

        OnPropertyChanged(nameof(TaskCountText));
        OnPropertyChanged(nameof(EmptyVisibility));
        OnPropertyChanged(nameof(HasPendingApproval));
        OnPropertyChanged(nameof(FirstPendingApproval));
        OnPropertyChanged(nameof(PendingApprovalVisibility));
        OnPropertyChanged(nameof(PendingApprovalText));
    }

    private bool Matches(NativeCore.TransferTask task)
    {
        if (_directionFilterIndex == 1 && task.Direction != NativeCore.TransferDirection.Outgoing) return false;
        if (_directionFilterIndex == 2 && task.Direction != NativeCore.TransferDirection.Incoming) return false;
        return _statusFilterIndex switch
        {
            1 => task.State is TransferState.Queued or TransferState.Running or TransferState.Paused,
            2 => IsApproval(task),
            3 => task.State == TransferState.Completed,
            4 => task.State == TransferState.Failed,
            _ => true,
        };
    }

    private static bool IsApproval(NativeCore.TransferTask task) =>
        task.Direction == NativeCore.TransferDirection.Incoming
        && task.State == TransferState.Queued
        && string.Equals(task.Reason, "awaiting_accept", StringComparison.Ordinal);

    private TransferTaskItemView BuildItem(NativeCore.TransferTask task)
    {
        var peer = _peers.FindById(task.EndpointId);
        var name = peer is null || string.IsNullOrWhiteSpace(peer.DeviceName) ? null : peer.DeviceName.Trim();
        return TransferTaskItemView.Create(task, name);
    }

    private static string DescribeAction(
        NativeCore.TransferControlAction action,
        NativeCore.TransferTask task) => action switch
        {
            NativeCore.TransferControlAction.Accept => "已接受传输请求，文件将由 Core 调度下载。",
            NativeCore.TransferControlAction.Reject => "已拒绝该传输请求。",
            NativeCore.TransferControlAction.Pause => "已提交暂停请求。",
            NativeCore.TransferControlAction.Resume => "已提交继续请求。",
            NativeCore.TransferControlAction.Cancel => "已提交取消请求。",
            NativeCore.TransferControlAction.Retry => "已提交重试请求。",
            _ => $"任务状态: {task.State}",
        };

    private void SetBanner(string title, string message, InfoBarSeverity severity)
    {
        BannerTitle = title;
        BannerMessage = message;
        BannerSeverity = severity;
        IsBannerOpen = true;
    }
}
