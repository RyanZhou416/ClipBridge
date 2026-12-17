using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Services;

// M5.6 directed transfer task control-plane forwarding. Commands are forwarded
// lock-free to the live client through the shared error-recording path; the
// lifecycle gate is never taken here.
public sealed partial class CoreLifecycleHost
{
    /// <summary>Creates an outgoing transfer task and returns the new task id.</summary>
    public Task<string> CreateTransferTaskAsync(NativeCore.CreateTransferTaskRequest request)
    {
        ArgumentNullException.ThrowIfNull(request);
        return ForwardAsync(client => client.CreateTransferTask(request));
    }

    /// <summary>Keyset-paginated task list projection for reconciliation.</summary>
    public Task<NativeCore.TransferTaskPage> ListTransferTasksAsync(NativeCore.TransferTaskQuery query)
    {
        ArgumentNullException.ThrowIfNull(query);
        return ForwardAsync(client => client.ListTransferTasks(query));
    }

    /// <summary>Applies Accept/Reject/Pause/Resume/Cancel/Retry to a task.</summary>
    public Task<NativeCore.TransferTask> ControlTransferTaskAsync(
        string taskId,
        NativeCore.TransferControlAction action)
    {
        ArgumentException.ThrowIfNullOrEmpty(taskId);
        return ForwardAsync(client => client.ControlTransferTask(taskId, action));
    }
}
