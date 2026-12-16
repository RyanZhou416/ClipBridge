using System.Globalization;
using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;

using CommunityToolkit.Mvvm.ComponentModel;

using Microsoft.UI.Dispatching;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Shared read-only Core diagnostics projection. Core callbacks arrive on native
/// threads; property notifications are marshaled to the UI dispatcher.
/// </summary>
public abstract class CoreAwareViewModel : ObservableObject, IDisposable
{
    private readonly CoreLifecycleHost _core;
    private readonly DispatcherQueue? _dispatcher;
    private int _disposed;

    protected CoreAwareViewModel(CoreLifecycleHost core)
    {
        _core = core;
        _dispatcher = DispatcherQueue.GetForCurrentThread();
        _core.DiagnosticsChanged += OnCoreDiagnosticsChanged;
    }

    protected CoreLifecycleHost Core => _core;

    protected CoreDiagnostics Diagnostics => _core.Diagnostics;

    public string CoreStateText => _core.State.ToString();

    public string CoreStateDetail => Diagnostics.LastErrorMessage is { Length: > 0 } message
        ? message
        : "No active core error.";

    public string CoreVersionText => string.IsNullOrWhiteSpace(Diagnostics.CoreVersion)
        ? "(not loaded)"
        : Diagnostics.CoreVersion;

    public string CoreProfileText => Diagnostics.ProfileId ?? "(none)";

    public string CoreEndpointText => Diagnostics.EndpointId ?? "(none)";

    public string CoreInstanceText => Diagnostics.InstanceId == 0
        ? "(none)"
        : Diagnostics.InstanceId.ToString(CultureInfo.InvariantCulture);

    public string CoreDataRootText => Diagnostics.DataRoot;

    public string CoreLogDirText => Diagnostics.LogDir;

    public string CoreLastErrorText => Diagnostics.LastErrorCode is { } code
        ? $"{code}: {Diagnostics.LastErrorMessage}"
        : "(none)";

    public string LogStoreAvailabilityText => Diagnostics.LogStoreAvailable
        ? "Available"
        : "Unavailable";

    public string CoreStateLine => $"State: {CoreStateText}";

    public string CoreVersionLine => $"Core version: {CoreVersionText}";

    public string CoreProfileLine => $"Profile: {CoreProfileText}";

    public string CoreEndpointLine => $"Endpoint ID: {CoreEndpointText}";

    public string CoreInstanceLine => $"Instance: {CoreInstanceText}";

    public string CoreDataRootLine => $"Data root: {CoreDataRootText}";

    public string CoreLogDirLine => $"Log dir: {CoreLogDirText}";

    public string CoreLastErrorLine => $"Last error: {CoreLastErrorText}";

    public string LogStoreLine => $"Log store: {LogStoreAvailabilityText}";

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0)
        {
            return;
        }

        DisposeCore();
        GC.SuppressFinalize(this);
    }

    protected virtual void DisposeCore()
    {
        _core.DiagnosticsChanged -= OnCoreDiagnosticsChanged;
    }

    protected void RunOnUi(Action action)
    {
        if (_dispatcher is null || _dispatcher.HasThreadAccess)
        {
            action();
        }
        else
        {
            _ = _dispatcher.TryEnqueue(() => action());
        }
    }

    protected void RefreshCoreProperties()
    {
        OnPropertyChanged(nameof(CoreStateText));
        OnPropertyChanged(nameof(CoreStateDetail));
        OnPropertyChanged(nameof(CoreVersionText));
        OnPropertyChanged(nameof(CoreProfileText));
        OnPropertyChanged(nameof(CoreEndpointText));
        OnPropertyChanged(nameof(CoreInstanceText));
        OnPropertyChanged(nameof(CoreDataRootText));
        OnPropertyChanged(nameof(CoreLogDirText));
        OnPropertyChanged(nameof(CoreLastErrorText));
        OnPropertyChanged(nameof(LogStoreAvailabilityText));
        OnPropertyChanged(nameof(CoreStateLine));
        OnPropertyChanged(nameof(CoreVersionLine));
        OnPropertyChanged(nameof(CoreProfileLine));
        OnPropertyChanged(nameof(CoreEndpointLine));
        OnPropertyChanged(nameof(CoreInstanceLine));
        OnPropertyChanged(nameof(CoreDataRootLine));
        OnPropertyChanged(nameof(CoreLogDirLine));
        OnPropertyChanged(nameof(CoreLastErrorLine));
        OnPropertyChanged(nameof(LogStoreLine));
    }

    private void OnCoreDiagnosticsChanged(CoreDiagnostics diagnostics)
    {
        RunOnUi(RefreshCoreProperties);
    }
}
