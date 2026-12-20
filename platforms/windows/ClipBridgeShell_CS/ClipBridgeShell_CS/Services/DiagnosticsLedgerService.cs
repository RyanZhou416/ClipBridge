using System.Diagnostics;
using System.Text;
using System.Text.Json.Nodes;

using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;
using ClipBridgeShell_CS.Core.ViewLogic;

namespace ClipBridgeShell_CS.Services;

public readonly record struct LiveHealthSample(
    long TimestampMs,
    long ProcessPrivateBytes,
    int HandleCount,
    bool CoreAvailable,
    long CoreSubsystemsBytes,
    int CoreSubsystemCount,
    long CoreUptimeMs,
    BoundedRunnerSnapshot BoundedOps);

/// <summary>
/// Aggregates Zero-PII numeric diagnostics from Rust Core (via lock-free
/// <c>diagnostics_snapshot</c>), Shell <see cref="BoundedOperationRunner"/>,
/// and Windows process memory/handle counters. Never emits keys, paths, or
/// clipboard payloads.
/// </summary>
public sealed class DiagnosticsLedgerService
{
    private readonly CoreLifecycleHost _core;
    private readonly BoundedOperationRunner _boundedRunner;

    public DiagnosticsLedgerService(CoreLifecycleHost core, BoundedOperationRunner boundedRunner)
    {
        _core = core;
        _boundedRunner = boundedRunner;
    }

    public LiveHealthSample CaptureLiveSample()
    {
        var nowMs = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        long privateBytes = 0;
        var handleCount = 0;
        try
        {
            using var proc = Process.GetCurrentProcess();
            proc.Refresh();
            privateBytes = Math.Max(0, proc.PrivateMemorySize64);
            handleCount = Math.Max(0, proc.HandleCount);
        }
        catch (Exception)
        {
        }

        var bounded = _boundedRunner.GetSnapshot();
        var coreAvailable = false;
        long coreBytes = 0;
        var coreSubCount = 0;
        long coreUptimeMs = 0;
        if (_core.State == CoreState.Ready)
        {
            try
            {
                var diag = _core.GetDiagnosticsSnapshot();
                coreAvailable = true;
                coreUptimeMs = (long)diag.UptimeMs;
                foreach (var sub in diag.Subsystems)
                {
                    coreSubCount++;
                    coreBytes += (long)sub.Bytes;
                }
            }
            catch (Exception)
            {
            }
        }

        return new LiveHealthSample(
            nowMs,
            privateBytes,
            handleCount,
            coreAvailable,
            coreBytes,
            coreSubCount,
            coreUptimeMs,
            bounded);
    }

    public string BuildHumanSummarySection()
    {
        var sb = new StringBuilder();
        sb.AppendLine();
        sb.AppendLine("[Zero-PII Resource Ledger]");
        try
        {
            using var proc = Process.GetCurrentProcess();
            proc.Refresh();
            var priv = DisplayFormatters.FormatBytes((ulong)Math.Max(0, proc.PrivateMemorySize64));
            var ws = DisplayFormatters.FormatBytes((ulong)Math.Max(0, proc.WorkingSet64));
            sb.AppendLine($"Process: private={priv}, workingSet={ws}, handles={proc.HandleCount}");
        }
        catch (Exception)
        {
        }

        var runner = _boundedRunner.GetSnapshot();
        sb.AppendLine(
            $"BoundedOps: calls={runner.TotalCalls}, slow={runner.SlowCalls}, "
            + $"timeouts={runner.Timeouts}, failures={runner.Failures}, staleDrops={runner.StaleDrops}, maxMs={runner.MaxElapsedMs}");

        if (_core.State == CoreState.Ready)
        {
            try
            {
                var diag = _core.GetDiagnosticsSnapshot();
                sb.AppendLine($"CoreSubsystems (uptime={diag.UptimeMs}ms):");
                foreach (var sub in diag.Subsystems)
                {
                    sb.AppendLine($"  - {sub.Name}: count={sub.Count}, estBytes={DisplayFormatters.FormatBytes(sub.Bytes)}");
                }
            }
            catch (Exception)
            {
                sb.AppendLine("CoreSubsystems: unavailable");
            }
        }
        else
        {
            sb.AppendLine($"CoreSubsystems: core state is {_core.State}");
        }

        return sb.ToString();
    }

    internal static JsonObject TryBuildCoreJson(CoreLifecycleHost core)
    {
        var obj = new JsonObject { ["available"] = false };
        if (core.State != CoreState.Ready)
        {
            obj["state"] = core.State.ToString();
            return obj;
        }

        try
        {
            var snap = core.GetDiagnosticsSnapshot();
            var subs = new JsonArray();
            foreach (var s in snap.Subsystems)
            {
                subs.Add(new JsonObject
                {
                    ["name"] = s.Name,
                    ["count"] = (long)s.Count,
                    ["bytes"] = (long)s.Bytes,
                });
            }

            obj["available"] = true;
            obj["uptimeMs"] = (long)snap.UptimeMs;
            obj["subsystems"] = subs;
        }
        catch (Exception ex)
        {
            obj["error"] = ex.GetType().Name;
        }

        return obj;
    }
}
