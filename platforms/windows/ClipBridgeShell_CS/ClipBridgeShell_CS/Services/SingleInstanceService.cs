using System.IO.Pipes;
using System.Security.Cryptography;
using System.Text;

namespace ClipBridgeShell_CS.Services;

public enum ActivationCommand
{
    ActivateMainWindow,
    ToggleQuickPaste,
}

/// <summary>
/// Single-instance gate for the WinUI shell: a per-user named <see cref="Mutex"/>
/// plus a same-user named pipe that forwards activation commands to the primary
/// instance. An isolated <c>sessionKey</c> keeps MSTest completely off the real names.
/// </summary>
public sealed class SingleInstanceService : IDisposable
{
    private const string MutexPrefix = @"Local\ClipBridgeShell_CS_Instance_";
    private const string PipePrefix = "ClipBridgeShell_CS_Pipe_";
    private readonly string _mutexName;
    private readonly string _pipeName;
    private Mutex? _mutex;
    private CancellationTokenSource? _listening;
    private Task? _listenerTask;
    private int _acquired;
    private int _disposed;

    public SingleInstanceService(string? sessionKey = null)
    {
        var key = string.IsNullOrWhiteSpace(sessionKey) ? CreateDefaultKey() : sessionKey.Trim();
        _mutexName = MutexPrefix + key;
        _pipeName = PipePrefix + key;
    }

    public event EventHandler<ActivationCommand>? ActivationReceived;

    public bool TryAcquirePrimary()
    {
        if (Volatile.Read(ref _disposed) != 0) return false;
        if (Interlocked.CompareExchange(ref _acquired, 1, 0) != 0) return true;
        try
        {
            var mutex = new Mutex(initiallyOwned: true, _mutexName, out var createdNew);
            if (!createdNew)
            {
                mutex.Dispose();
                Volatile.Write(ref _acquired, 0);
                return false;
            }
            _mutex = mutex;
            var listening = new CancellationTokenSource();
            _listening = listening;
            _listenerTask = Task.Run(() => ListenAsync(listening.Token));
            return true;
        }
        catch (Exception)
        {
            _listening?.Dispose();
            _listening = null;
            _listenerTask = null;
            _mutex?.Dispose();
            _mutex = null;
            Volatile.Write(ref _acquired, 0);
            return false;
        }
    }

    /// <summary>
    /// Connects to the primary instance's pipe and sends one command line
    /// (<c>activate</c> or <c>quickpaste</c>). Returns false when no primary answers.
    /// </summary>
    public bool TrySignalPrimary(ActivationCommand command, int timeoutMs = 1500)
    {
        if (Volatile.Read(ref _disposed) != 0) return false;
        var payload = Encoding.UTF8.GetBytes(
            (command == ActivationCommand.ToggleQuickPaste ? "quickpaste" : "activate") + "\n");
        try
        {
            using var client = new NamedPipeClientStream(".", _pipeName, PipeDirection.Out, PipeOptions.Asynchronous);
            client.Connect(Math.Max(1, timeoutMs));
            client.Write(payload, 0, payload.Length);
            client.Flush();
            return true;
        }
        catch (Exception)
        {
            return false;
        }
    }

    public void Dispose()
    {
        if (Interlocked.Exchange(ref _disposed, 1) != 0) return;
        try { _listening?.Cancel(); } catch (ObjectDisposedException) { }
        try { _listenerTask?.Wait(TimeSpan.FromMilliseconds(500)); } catch (Exception) { }
        _listening?.Dispose();
        _listening = null;
        _listenerTask = null;
        var mutex = Interlocked.Exchange(ref _mutex, null);
        if (mutex is not null)
        {
            if (Interlocked.Exchange(ref _acquired, 0) != 0)
            {
                try { mutex.ReleaseMutex(); } catch (Exception) { }
            }
            mutex.Dispose();
        }
        GC.SuppressFinalize(this);
    }

    private async Task ListenAsync(CancellationToken cancellationToken)
    {
        while (!cancellationToken.IsCancellationRequested)
        {
            NamedPipeServerStream? server = null;
            try
            {
                server = new NamedPipeServerStream(
                    _pipeName,
                    PipeDirection.In,
                    1,
                    PipeTransmissionMode.Byte,
                    PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
                await server.WaitForConnectionAsync(cancellationToken).ConfigureAwait(false);
                using var reader = new StreamReader(
                    server,
                    Encoding.UTF8,
                    detectEncodingFromByteOrderMarks: false,
                    bufferSize: 128,
                    leaveOpen: true);
                var line = await reader.ReadLineAsync(cancellationToken).ConfigureAwait(false);
                if (Volatile.Read(ref _disposed) == 0 && TryParse(line, out var command))
                {
                    try { ActivationReceived?.Invoke(this, command); }
                    catch (Exception) { }
                }
            }
            catch (OperationCanceledException)
            {
                break;
            }
            catch (Exception)
            {
                if (cancellationToken.IsCancellationRequested) break;
                await Task.Delay(50).ConfigureAwait(false);
            }
            finally
            {
                server?.Dispose();
            }
        }
    }

    private static bool TryParse(string? line, out ActivationCommand command)
    {
        command = ActivationCommand.ActivateMainWindow;
        var text = line?.Trim();
        if (string.Equals(text, "quickpaste", StringComparison.OrdinalIgnoreCase))
        {
            command = ActivationCommand.ToggleQuickPaste;
            return true;
        }
        return string.Equals(text, "activate", StringComparison.OrdinalIgnoreCase);
    }

    private static string CreateDefaultKey()
    {
        var sid = string.Empty;
        try
        {
            using var windowsIdentity = System.Security.Principal.WindowsIdentity.GetCurrent();
            sid = windowsIdentity.User?.Value ?? string.Empty;
        }
        catch (Exception) { }
        var seed = Environment.UserName + "|" + sid;
        return Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(seed)), 0, 8).ToLowerInvariant();
    }
}
