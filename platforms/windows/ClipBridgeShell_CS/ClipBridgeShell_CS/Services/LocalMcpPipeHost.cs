using System.IO.Pipes;
using System.Text;
using System.Text.Json.Nodes;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.Stores;
using ClipBridgeShell_CS.Models;

namespace ClipBridgeShell_CS.Services;

/// <summary>
/// Local CurrentUserOnly named-pipe host (<c>ClipBridge.LocalMcp</c>) exposing
/// ClipBridge's prompt-injection-hardened <see cref="LocalMcpDispatcher"/>.
/// Dormant by default; starts only when the user explicitly toggles
/// <see cref="HostPreferences.EnableLocalMcp"/> and never listens in <c>--test-mode</c>.
/// </summary>
public sealed class LocalMcpPipeHost : ILocalMcpBackend, IDisposable
{
    public const string DefaultPipeName = "ClipBridge.LocalMcp";

    private readonly LocalSettingsService _settings;
    private readonly CoreLifecycleHost _core;
    private readonly HistoryStore _history;
    private readonly PeerStore _peers;
    private readonly ClipboardAdapter _clipboard;
    private readonly LaunchOptions _launchOptions;
    private readonly LocalMcpDispatcher _dispatcher;
    private readonly object _gate = new();
    private CancellationTokenSource? _cts;
    private bool _disposed;

    public LocalMcpPipeHost(
        LocalSettingsService settings,
        CoreLifecycleHost core,
        HistoryStore history,
        PeerStore peers,
        ClipboardAdapter clipboard,
        LaunchOptions launchOptions)
    {
        _settings = settings;
        _core = core;
        _history = history;
        _peers = peers;
        _clipboard = clipboard;
        _launchOptions = launchOptions;
        var version = typeof(LocalMcpPipeHost).Assembly.GetName().Version?.ToString() ?? "0.1.0";
        _dispatcher = new LocalMcpDispatcher(this, version);
        _settings.Changed += OnSettingsChanged;
    }

    public bool IsEnabled => !_launchOptions.TestMode && _settings.Current.EnableLocalMcp;

    public bool AllowWrite => IsEnabled && _settings.Current.LocalMcpAllowWrite;

    public bool IsUnlocked => _core.State == CoreState.Ready;

    public void SyncState()
    {
        lock (_gate)
        {
            if (_disposed)
            {
                return;
            }

            if (IsEnabled)
            {
                if (_cts is null)
                {
                    _cts = new CancellationTokenSource();
                    var token = _cts.Token;
                    _ = Task.Run(() => AcceptLoopAsync(token), CancellationToken.None);
                }
            }
            else
            {
                StopLocked();
            }
        }
    }

    public JsonObject GetStatus() => new()
    {
        ["enabled"] = IsEnabled,
        ["allowWrite"] = AllowWrite,
        ["unlocked"] = IsUnlocked,
        ["coreState"] = _core.State.ToString(),
        ["coreDiagnostics"] = DiagnosticsLedgerService.TryBuildCoreJson(_core),
    };

    public JsonArray ListRecentClipboard(int limit)
    {
        var arr = new JsonArray();
        foreach (var item in _history.GetSnapshot().Take(Math.Clamp(limit, 1, LocalMcpDispatcher.MaxQueryLimit)))
        {
            arr.Add(new JsonObject
            {
                ["itemId"] = item.ItemId,
                ["kind"] = item.Kind.ToString(),
                ["previewText"] = item.PreviewText ?? string.Empty,
                ["totalBytes"] = (long)item.TotalBytes,
                ["pinned"] = item.Pinned,
                ["createdMs"] = item.CreatedMs,
            });
        }

        return arr;
    }

    public JsonArray SearchClipboard(string query, int limit)
    {
        var arr = new JsonArray();
        var q = query.Trim();
        var matches = _history.GetSnapshot()
            .Where(i => string.IsNullOrEmpty(q)
                || (i.PreviewText?.Contains(q, StringComparison.OrdinalIgnoreCase) ?? false))
            .Take(Math.Clamp(limit, 1, LocalMcpDispatcher.MaxQueryLimit));
        foreach (var item in matches)
        {
            arr.Add(new JsonObject
            {
                ["itemId"] = item.ItemId,
                ["kind"] = item.Kind.ToString(),
                ["previewText"] = item.PreviewText ?? string.Empty,
                ["totalBytes"] = (long)item.TotalBytes,
                ["pinned"] = item.Pinned,
                ["createdMs"] = item.CreatedMs,
            });
        }

        return arr;
    }

    public JsonArray ListPeers()
    {
        var arr = new JsonArray();
        foreach (var peer in _peers.GetSnapshot())
        {
            arr.Add(new JsonObject
            {
                ["endpointId"] = peer.EndpointId,
                ["deviceName"] = peer.DeviceName,
                ["trusted"] = peer.TrustState == global::ClipBridge.Native.Core.TrustState.Trusted,
                ["online"] = peer.Online,
            });
        }

        return arr;
    }

    public async Task<JsonObject> WriteClipboardTextAsync(string text, CancellationToken cancellationToken)
    {
        var result = await _clipboard.WriteInternalTextAsync(text).ConfigureAwait(false);
        return new JsonObject
        {
            ["ok"] = result.Succeeded,
            ["error"] = result.ErrorMessage ?? string.Empty,
        };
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
            _settings.Changed -= OnSettingsChanged;
            StopLocked();
        }
    }

    private void OnSettingsChanged(object? sender, HostPreferences e) => SyncState();

    private void StopLocked()
    {
        if (_cts is null)
        {
            return;
        }

        try { _cts.Cancel(); } catch (ObjectDisposedException) { }
        _cts.Dispose();
        _cts = null;
    }

    private async Task AcceptLoopAsync(CancellationToken ct)
    {
        while (!ct.IsCancellationRequested)
        {
            try
            {
                using var server = new NamedPipeServerStream(
                    DefaultPipeName,
                    PipeDirection.InOut,
                    maxNumberOfServerInstances: 2,
                    PipeTransmissionMode.Byte,
                    PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);

                await server.WaitForConnectionAsync(ct).ConfigureAwait(false);
                using var reader = new StreamReader(server, new UTF8Encoding(false), leaveOpen: true);
                using var writer = new StreamWriter(server, new UTF8Encoding(false), leaveOpen: true) { AutoFlush = true };

                while (!ct.IsCancellationRequested && server.IsConnected)
                {
                    var line = await reader.ReadLineAsync(ct).ConfigureAwait(false);
                    if (line is null)
                    {
                        break;
                    }

                    var response = await _dispatcher.HandleLineAsync(line, ct).ConfigureAwait(false);
                    if (response is not null)
                    {
                        await writer.WriteLineAsync(response.AsMemory(), ct).ConfigureAwait(false);
                    }
                }
            }
            catch (OperationCanceledException)
            {
                break;
            }
            catch (Exception)
            {
                try { await Task.Delay(250, ct).ConfigureAwait(false); }
                catch (OperationCanceledException) { break; }
            }
        }
    }
}
