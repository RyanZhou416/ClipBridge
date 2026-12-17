using System.Collections.Concurrent;
using System.Diagnostics;
using System.Runtime.CompilerServices;
using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;

using NativeCore = global::ClipBridge.Native.Core;

namespace ClipBridgeShell_CS.Tests.MSTest;

internal static class TestProcessEnvironment
{
    [ModuleInitializer]
    internal static void Initialize()
    {
        if (string.IsNullOrEmpty(Environment.GetEnvironmentVariable("CB_TEST_LOOPBACK_ONLY")))
        {
            Environment.SetEnvironmentVariable("CB_TEST_LOOPBACK_ONLY", "1");
        }
    }
}

internal static class TestData
{
    public const string AccountPassword = "correct-horse-battery-staple";

    public const string RecoveryKey = "0123456789ABCDEFGHJKMNPQRSTVWXYZ";

    public const string DeviceName = "mstest-device";

    public const string AccountUid = "mstest-account";
}

internal sealed class TempDirectory : IDisposable
{
    public TempDirectory()
    {
        Root = Path.Combine(
            Path.GetTempPath(),
            "ClipBridgeTests",
            Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(Root);
    }

    public string Root
    {
        get;
    }

    public void Dispose()
    {
        try
        {
            if (Directory.Exists(Root))
            {
                Directory.Delete(Root, recursive: true);
            }
        }
        catch (IOException)
        {
            // Best-effort cleanup; a failed delete must not fail the test result.
        }
        catch (UnauthorizedAccessException)
        {
            // Best-effort cleanup; a failed delete must not fail the test result.
        }
    }
}

/// <summary>
/// In-memory implementation of the generated UniFFI <c>KeyStoreProvider</c>.
/// </summary>
internal sealed class InMemoryHostKeyStore : NativeCore.KeyStoreProvider
{
    private readonly ConcurrentDictionary<string, byte[]> _keys = new(StringComparer.Ordinal);

    public byte[]? LoadDeviceKey(string profileId) =>
        _keys.TryGetValue(profileId, out var key) ? key.ToArray() : null;

    public void StoreDeviceKey(string profileId, byte[] key) =>
        _keys[profileId] = key.ToArray();

    public void DeleteDeviceKey(string profileId) => _keys.TryRemove(profileId, out _);
}

internal sealed class CoreCallbackRecorder
{
    private int _events;
    private int _logs;
    private int _runningPhases;
    private int _coreLogs;

    public int EventCount => Volatile.Read(ref _events);

    public int LogCount => Volatile.Read(ref _logs);

    public int RunningPhaseCount => Volatile.Read(ref _runningPhases);

    public int CoreLogCount => Volatile.Read(ref _coreLogs);

    public void OnEvent(NativeCore.CoreEventEnvelope envelope)
    {
        Interlocked.Increment(ref _events);
        if (envelope.Event is NativeCore.CoreEvent.PhaseChanged { Phase: NativeCore.CorePhase.Running })
        {
            Interlocked.Increment(ref _runningPhases);
        }
    }

    public void OnLogBatch(NativeCore.LogRecord[] records)
    {
        foreach (var record in records)
        {
            Interlocked.Increment(ref _logs);
            if (record.Source == NativeCore.LogSource.Core)
            {
                Interlocked.Increment(ref _coreLogs);
            }
        }
    }
}

internal static class ProbeHost
{
    public static CoreLifecycleHost Create(
        TempDirectory temp,
        NativeCore.KeyStoreProvider keyStore,
        CoreCallbackRecorder? recorder = null)
    {
        var dataRoot = Path.Combine(temp.Root, "data");
        var logDir = Path.Combine(temp.Root, "app_data", "logs");
        Action<NativeCore.CoreEventEnvelope>? onEvent = null;
        Action<NativeCore.LogRecord[]>? onLogBatch = null;
        if (recorder is not null)
        {
            onEvent = recorder.OnEvent;
            onLogBatch = recorder.OnLogBatch;
        }

        return new CoreLifecycleHost(dataRoot, logDir, keyStore, onEvent, onLogBatch, () => true);
    }

    public static string NewProfileId() => "probe-" + Guid.NewGuid().ToString("N")[..16];

    public static CoreProfileOpenRequest CreateProfile(string profileId) => new(
        profileId,
        TestData.DeviceName,
        TestData.AccountUid,
        new NativeCore.CoreAuthMode.CreateProfile(TestData.AccountPassword, TestData.RecoveryKey));

    public static CoreProfileOpenRequest Unlock(string profileId, string? password = null) => new(
        profileId,
        TestData.DeviceName,
        TestData.AccountUid,
        new NativeCore.CoreAuthMode.Unlock(password ?? TestData.AccountPassword));
}

internal static class TestWait
{
    public static void Until(Func<bool> condition, string description, int timeoutMs = 10_000)
    {
        var stopwatch = Stopwatch.StartNew();
        while (!condition())
        {
            if (stopwatch.ElapsedMilliseconds >= timeoutMs)
            {
                Assert.Fail($"Timed out after {timeoutMs} ms waiting for {description}.");
            }

            Thread.Sleep(10);
        }
    }
}
