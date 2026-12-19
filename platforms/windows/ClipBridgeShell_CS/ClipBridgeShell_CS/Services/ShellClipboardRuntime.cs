using System.Diagnostics;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Starts the Core event pump, policy/history reconcile, ClipboardAdapter listener,
/// system power signals and pre-warmed QuickPaste window once Core is Ready, and
/// stops them on exit in the required order (QuickPaste, adapter, power signals,
/// pump). The Monaco host recycle, Core host and log store are handled by App
/// afterwards.
/// </summary>
public sealed class ShellClipboardRuntime
{
    private readonly CoreLifecycleHost _host;
    private readonly CoreEventPump _pump;
    private readonly HistoryStore _history;
    private readonly PolicyStore _policy;
    private readonly PeerStore _peers;
    private readonly TransferStore _transfers;
    private readonly ClipboardAdapter _adapter;
    private readonly QuickPasteCoordinator _coordinator;
    private readonly SystemPowerSignalBridge _powerSignals;
    private readonly LogWebViewHost _logWebViewHost;
    private int _started;
    private int _stopped;

    public ShellClipboardRuntime(
        CoreLifecycleHost host,
        CoreEventPump pump,
        HistoryStore history,
        PolicyStore policy,
        PeerStore peers,
        TransferStore transfers,
        ClipboardAdapter adapter,
        QuickPasteCoordinator coordinator,
        SystemPowerSignalBridge powerSignals,
        LogWebViewHost logWebViewHost)
    {
        _host = host ?? throw new ArgumentNullException(nameof(host));
        _pump = pump ?? throw new ArgumentNullException(nameof(pump));
        _history = history ?? throw new ArgumentNullException(nameof(history));
        _policy = policy ?? throw new ArgumentNullException(nameof(policy));
        _peers = peers ?? throw new ArgumentNullException(nameof(peers));
        _transfers = transfers ?? throw new ArgumentNullException(nameof(transfers));
        _adapter = adapter ?? throw new ArgumentNullException(nameof(adapter));
        _coordinator = coordinator ?? throw new ArgumentNullException(nameof(coordinator));
        _powerSignals = powerSignals ?? throw new ArgumentNullException(nameof(powerSignals));
        _logWebViewHost = logWebViewHost ?? throw new ArgumentNullException(nameof(logWebViewHost));
        _pump.ReconcileRequired += OnReconcileRequired;
    }

    /// <summary>Runs on the UI thread; the window handle is used for clipboard/hotkey wiring.</summary>
    public async Task StartAsync(IntPtr mainWindowHwnd, bool isolatedTestMode = false)
    {
        if (mainWindowHwnd == IntPtr.Zero || _host.State != CoreState.Ready) return;
        if (Interlocked.Exchange(ref _started, 1) != 0) return;
        try
        {
            _pump.Start();
        }
        catch (Exception error)
        {
            Log("pump-start", error);
        }

        try
        {
            _policy.RefreshFromHost(_host);
        }
        catch (Exception error)
        {
            Log("policy", error);
        }

        if (!isolatedTestMode)
        {
            try
            {
                _adapter.Start(mainWindowHwnd);
            }
            catch (Exception error)
            {
                Log("adapter", error);
            }

            try
            {
                _powerSignals.Attach(mainWindowHwnd);
            }
            catch (Exception error)
            {
                Log("power-signals", error);
            }

            try
            {
                _coordinator.Initialize();
            }
            catch (Exception error)
            {
                Log("quickpaste", error);
            }
        }

        try
        {
            await _history.ReconcileAsync(_host).ConfigureAwait(false);
        }
        catch (Exception error)
        {
            Log("history", error);
        }

        try
        {
            await _peers.ReconcileAsync(_host).ConfigureAwait(false);
        }
        catch (Exception error)
        {
            Log("peers", error);
        }

        try
        {
            await _transfers.ReconcileAsync(_host).ConfigureAwait(false);
        }
        catch (Exception error)
        {
            Log("transfers", error);
        }
    }

    public async Task ShutdownAsync()
    {
        if (Interlocked.Exchange(ref _stopped, 1) != 0) return;
        _pump.ReconcileRequired -= OnReconcileRequired;
        try
        {
            _coordinator.Shutdown();
        }
        catch (Exception error)
        {
            Log("quickpaste-stop", error);
        }

        try
        {
            _adapter.Stop();
        }
        catch (Exception error)
        {
            Log("adapter-stop", error);
        }

        try
        {
            _powerSignals.Detach();
        }
        catch (Exception error)
        {
            Log("power-signals-stop", error);
        }

        try
        {
            _logWebViewHost.RecycleNow();
        }
        catch (Exception error)
        {
            Log("log-view-recycle", error);
        }

        try
        {
            await _pump.StopAndDrainAsync().ConfigureAwait(false);
        }
        catch (Exception error)
        {
            Log("pump-stop", error);
        }

        _transfers.Clear();
    }

    private async void OnReconcileRequired(object? sender, EventArgs e)
    {
        try
        {
            _policy.RefreshFromHost(_host);
            await _history.ReconcileAsync(_host).ConfigureAwait(false);
            await _peers.ReconcileAsync(_host).ConfigureAwait(false);
            await _transfers.ReconcileAsync(_host).ConfigureAwait(false);
        }
        catch (Exception error)
        {
            Log("reconcile", error);
        }
    }

    private static void Log(string stage, Exception error) =>
        Debug.WriteLine($"ShellClipboardRuntime: {stage} failed ({error.GetType().Name}).");
}
