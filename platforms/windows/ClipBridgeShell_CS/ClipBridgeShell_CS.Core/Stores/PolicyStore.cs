using ClipBridgeShell_CS.Core.Services;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Core.Stores;

/// <summary>
/// Read-only projection of Core's <c>profile_policy</c>. It is only updated from
/// <c>get_policy</c> (<see cref="RefreshFromHost"/>) and <c>PolicyUpdated</c>
/// (<see cref="Apply"/>); the shell never writes a local policy copy.
/// </summary>
public sealed class PolicyStore
{
    private readonly object _gate = new();
    private NativeCore.ProfilePolicy? _current;

    public event EventHandler? Changed;

    public NativeCore.ProfilePolicy? Current
    {
        get
        {
            lock (_gate)
            {
                return _current;
            }
        }
    }

    /// <summary>Capture is enabled unless Core explicitly says otherwise.</summary>
    public bool CaptureEnabled
    {
        get
        {
            lock (_gate)
            {
                return _current?.Capture.Enabled ?? true;
            }
        }
    }

    public void Apply(NativeCore.ProfilePolicy policy)
    {
        ArgumentNullException.ThrowIfNull(policy);
        lock (_gate)
        {
            _current = policy;
        }

        RaiseChanged();
    }

    public void RefreshFromHost(CoreLifecycleHost host)
    {
        ArgumentNullException.ThrowIfNull(host);
        Apply(host.GetPolicy());
    }

    public void Clear()
    {
        var changed = false;
        lock (_gate)
        {
            changed = _current is not null;
            _current = null;
        }

        if (changed)
        {
            RaiseChanged();
        }
    }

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
}
