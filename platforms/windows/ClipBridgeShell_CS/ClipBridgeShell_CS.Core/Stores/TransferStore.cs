using ClipBridgeShell_CS.Core.Services;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Stores;

/// <summary>
/// Thread-safe projection of directed file-transfer tasks. Task events omit some
/// metadata that only the authoritative list query carries (destination root,
/// creation time, error message), so incremental merges keep those fields from
/// the existing row. Pending incoming approvals are raised once per task id
/// while the task stays in the awaiting-accept state.
/// </summary>
public sealed class TransferStore
{
    private const string AwaitingAcceptReason = "awaiting_accept";
    private const uint DefaultPageSize = 200;

    private readonly object _gate = new();
    private readonly Dictionary<string, NativeCore.TransferTask> _tasks =
        new(StringComparer.Ordinal);
    private readonly HashSet<string> _announcedApprovals = new(StringComparer.Ordinal);
    private NativeCore.TransferTask[] _ordered = [];

    public event EventHandler? Changed;

    public event EventHandler<NativeCore.TransferTask>? IncomingApprovalRequested;

    /// <summary>
    /// Active tasks (Running/Queued/Paused) first, then terminal tasks; each group
    /// ordered by <c>UpdatedTsMs</c> descending with a stable task-id tiebreak.
    /// </summary>
    public IReadOnlyList<NativeCore.TransferTask> GetSnapshot()
    {
        lock (_gate)
        {
            return _ordered;
        }
    }

    public NativeCore.TransferTask? FindById(string taskId)
    {
        if (string.IsNullOrEmpty(taskId))
        {
            return null;
        }

        lock (_gate)
        {
            return _tasks.TryGetValue(taskId, out var task) ? task : null;
        }
    }

    public IReadOnlyList<NativeCore.TransferTask> GetPendingIncomingApprovals()
    {
        lock (_gate)
        {
            if (_ordered.Length == 0)
            {
                return Array.Empty<NativeCore.TransferTask>();
            }

            var pending = new List<NativeCore.TransferTask>();
            foreach (var task in _ordered)
            {
                if (IsAwaitingApproval(task))
                {
                    pending.Add(task);
                }
            }

            return pending;
        }
    }

    /// <summary>
    /// Re-pulls every task page from Core and replaces the projection. A task
    /// that is awaiting acceptance and was not announced before is raised once.
    /// </summary>
    public async Task ReconcileAsync(CoreLifecycleHost host, uint limit = 200)
    {
        ArgumentNullException.ThrowIfNull(host);
        var pageSize = limit == 0 ? DefaultPageSize : limit;
        var fetched = new Dictionary<string, NativeCore.TransferTask>(StringComparer.Ordinal);
        string? cursor = null;
        while (true)
        {
            var page = await host.ListTransferTasksAsync(new NativeCore.TransferTaskQuery(
                null,
                null,
                null,
                cursor,
                pageSize)).ConfigureAwait(false);
            foreach (var task in page.Tasks)
            {
                fetched[task.TaskId] = task;
            }

            if (string.IsNullOrEmpty(page.NextCursor)
                || string.Equals(page.NextCursor, cursor, StringComparison.Ordinal)
                || page.Tasks.Length == 0)
            {
                break;
            }

            cursor = page.NextCursor;
        }

        var approvals = new List<NativeCore.TransferTask>();
        lock (_gate)
        {
            _tasks.Clear();
            foreach (var pair in fetched)
            {
                _tasks[pair.Key] = pair.Value;
            }

            RebuildOrderedLocked();
            SyncApprovalMarkersLocked(approvals);
        }

        RaiseChanged();
        foreach (var task in approvals)
        {
            RaiseApprovalRequested(task);
        }
    }

    /// <summary>
    /// Merges a <c>TaskUpdated</c> event. State/progress fields are refreshed;
    /// <c>DestinationRoot</c>, <c>CreatedTsMs</c> and <c>LastError</c> are kept
    /// from the existing row because the event does not carry them.
    /// </summary>
    public void ApplyTaskUpdated(NativeCore.CoreEvent.TaskUpdated updated)
    {
        ArgumentNullException.ThrowIfNull(updated);
        var nowMs = NowMs();
        NativeCore.TransferTask merged;
        bool notifyApproval;
        lock (_gate)
        {
            if (_tasks.TryGetValue(updated.TaskId, out var existing))
            {
                merged = existing with
                {
                    EndpointId = updated.EndpointId,
                    Direction = updated.Direction,
                    State = updated.State,
                    Reason = updated.Reason,
                    FilesTotal = updated.FilesTotal,
                    FilesDone = updated.FilesDone,
                    FilesFailed = updated.FilesFailed,
                    BytesTotal = updated.BytesTotal,
                    BytesDone = updated.BytesDone,
                    RetryCount = updated.RetryCount,
                    CurrentTransferId = updated.CurrentTransferId,
                    LastErrorCode = updated.ErrorCode,
                    UpdatedTsMs = nowMs,
                };
            }
            else
            {
                merged = new NativeCore.TransferTask(
                    updated.TaskId,
                    updated.EndpointId,
                    updated.Direction,
                    updated.State,
                    updated.Reason,
                    updated.FilesTotal,
                    updated.FilesDone,
                    updated.FilesFailed,
                    updated.BytesTotal,
                    updated.BytesDone,
                    updated.RetryCount,
                    updated.CurrentTransferId,
                    null,
                    nowMs,
                    nowMs,
                    updated.ErrorCode,
                    null);
            }

            _tasks[merged.TaskId] = merged;
            RebuildOrderedLocked();
            notifyApproval = RegisterApprovalLocked(merged);
        }

        RaiseChanged();
        if (notifyApproval)
        {
            RaiseApprovalRequested(merged);
        }
    }

    /// <summary>Applies a transfer progress tick only for a known, identified task.</summary>
    public void ApplyTransferProgress(NativeCore.CoreEvent.TransferProgress progress)
    {
        ArgumentNullException.ThrowIfNull(progress);
        if (string.IsNullOrEmpty(progress.TaskId))
        {
            return;
        }

        var taskId = progress.TaskId!;
        var nowMs = NowMs();
        var updated = false;
        lock (_gate)
        {
            if (_tasks.TryGetValue(taskId, out var existing))
            {
                _tasks[taskId] = existing with
                {
                    BytesDone = progress.BytesDone,
                    BytesTotal = progress.TotalBytes,
                    UpdatedTsMs = nowMs,
                };
                RebuildOrderedLocked();
                updated = true;
            }
        }

        if (updated)
        {
            RaiseChanged();
        }
    }

    public void Upsert(NativeCore.TransferTask task)
    {
        ArgumentNullException.ThrowIfNull(task);
        bool notifyApproval;
        lock (_gate)
        {
            _tasks[task.TaskId] = task;
            RebuildOrderedLocked();
            notifyApproval = RegisterApprovalLocked(task);
        }

        RaiseChanged();
        if (notifyApproval)
        {
            RaiseApprovalRequested(task);
        }
    }

    public void Clear()
    {
        bool changed;
        lock (_gate)
        {
            changed = _tasks.Count > 0 || _announcedApprovals.Count > 0;
            _tasks.Clear();
            _announcedApprovals.Clear();
            _ordered = [];
        }

        if (changed)
        {
            RaiseChanged();
        }
    }

    private static bool IsAwaitingApproval(NativeCore.TransferTask task) =>
        task.Direction == NativeCore.TransferDirection.Incoming
        && task.State == NativeCore.TransferTaskState.Queued
        && string.Equals(task.Reason, AwaitingAcceptReason, StringComparison.Ordinal);

    private static long NowMs() => DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();

    /// <summary>
    /// Adds the marker for an awaiting task and reports whether this call is the
    /// first announcement; leaving the awaiting state clears the marker.
    /// </summary>
    private bool RegisterApprovalLocked(NativeCore.TransferTask task)
    {
        if (IsAwaitingApproval(task))
        {
            return _announcedApprovals.Add(task.TaskId);
        }

        _announcedApprovals.Remove(task.TaskId);
        return false;
    }

    private void SyncApprovalMarkersLocked(List<NativeCore.TransferTask> approvals)
    {
        if (_announcedApprovals.Count > 0)
        {
            var stale = new List<string>();
            foreach (var taskId in _announcedApprovals)
            {
                if (!_tasks.TryGetValue(taskId, out var task) || !IsAwaitingApproval(task))
                {
                    stale.Add(taskId);
                }
            }

            foreach (var taskId in stale)
            {
                _announcedApprovals.Remove(taskId);
            }
        }

        foreach (var task in _ordered)
        {
            if (IsAwaitingApproval(task) && _announcedApprovals.Add(task.TaskId))
            {
                approvals.Add(task);
            }
        }
    }

    private void RebuildOrderedLocked()
    {
        var ordered = _tasks.Values.ToArray();
        Array.Sort(ordered, CompareTasks);
        _ordered = ordered;
    }

    private static int CompareTasks(NativeCore.TransferTask left, NativeCore.TransferTask right)
    {
        var byGroup = GroupRank(left.State).CompareTo(GroupRank(right.State));
        if (byGroup != 0)
        {
            return byGroup;
        }

        var byUpdated = right.UpdatedTsMs.CompareTo(left.UpdatedTsMs);
        return byUpdated != 0
            ? byUpdated
            : string.CompareOrdinal(left.TaskId, right.TaskId);
    }

    private static int GroupRank(NativeCore.TransferTaskState state) => state switch
    {
        NativeCore.TransferTaskState.Running
            or NativeCore.TransferTaskState.Queued
            or NativeCore.TransferTaskState.Paused => 0,
        _ => 1,
    };

    private void RaiseChanged()
    {
        var handlers = Changed;
        if (handlers is null)
        {
            return;
        }

        foreach (var handler in handlers.GetInvocationList())
        {
            try
            {
                ((EventHandler)handler)(this, EventArgs.Empty);
            }
            catch (Exception)
            {
                // A subscriber failure must not corrupt the projection.
            }
        }
    }

    private void RaiseApprovalRequested(NativeCore.TransferTask task)
    {
        var handlers = IncomingApprovalRequested;
        if (handlers is null)
        {
            return;
        }

        foreach (var handler in handlers.GetInvocationList())
        {
            try
            {
                ((EventHandler<NativeCore.TransferTask>)handler)(this, task);
            }
            catch (Exception)
            {
                // A subscriber failure must not corrupt the projection.
            }
        }
    }
}
