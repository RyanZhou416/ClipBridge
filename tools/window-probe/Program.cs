using System.IO.Pipes;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json.Nodes;

namespace ClipBridge.WindowProbe;

internal static class Program
{
    public static async Task<int> Main(string[] args)
    {
        Console.OutputEncoding = new UTF8Encoding(false);
        if (args.Length == 0)
        {
            PrintUsage();
            return 2;
        }

        try
        {
            var command = args[0].Trim().ToLowerInvariant();
            if (command == "host")
            {
                return await HiddenDesktopHost.RunAsync(args.Skip(1).ToArray());
            }

            var options = ParseOptions(args.Skip(1).ToArray());
            JsonObject result = command switch
            {
                "capture" => await RunCaptureAsync(options),
                "diff" => await RunDiffAsync(options),
                "pipe" => await RunPipeAsync(options),
                "check-foreground" => RunCheckForeground(options),
                _ => throw new ArgumentException($"Unknown command '{command}'."),
            };

            Console.WriteLine(result.ToJsonString());
            return result["ok"]?.GetValue<bool>() == true ? 0 : 1;
        }
        catch (Exception ex)
        {
            var err = new JsonObject
            {
                ["ok"] = false,
                ["error"] = $"{ex.GetType().Name}: {ex.Message}",
            };
            Console.WriteLine(err.ToJsonString());
            return 1;
        }
    }

    private static async Task<JsonObject> RunCaptureAsync(Dictionary<string, string> opts)
    {
        var hwndRaw = Require(opts, "hwnd");
        var outPath = Require(opts, "out");
        var timeoutMs = opts.TryGetValue("timeout-ms", out var t) && int.TryParse(t, out var parsed) ? parsed : 5000;
        var method = opts.TryGetValue("method", out var m) ? m.Trim().ToLowerInvariant() : "auto";
        var hwnd = hwndRaw.StartsWith("0x", StringComparison.OrdinalIgnoreCase)
            ? new IntPtr(Convert.ToInt64(hwndRaw[2..], 16))
            : new IntPtr(long.Parse(hwndRaw));
        if (method == "print")
        {
            return PrintWindowCapture.CaptureWindow(hwnd, outPath);
        }

        try
        {
            return await WgcCapture.CaptureWindowAsync(hwnd, outPath, timeoutMs);
        }
        catch (Exception) when (method == "auto")
        {
            return PrintWindowCapture.CaptureWindow(hwnd, outPath);
        }
    }

    private static async Task<JsonObject> RunDiffAsync(Dictionary<string, string> opts)
    {
        var basePath = Require(opts, "base");
        var newPath = Require(opts, "new");
        opts.TryGetValue("out-diff", out var diffOut);
        var tolerance = opts.TryGetValue("tolerance", out var tol) && int.TryParse(tol, out var parsed) ? parsed : 2;
        return await PixelDiff.CompareAsync(basePath, newPath, diffOut, tolerance);
    }

    private static async Task<JsonObject> RunPipeAsync(Dictionary<string, string> opts)
    {
        var pipeName = Require(opts, "name");
        var json = Require(opts, "json");
        var timeoutMs = opts.TryGetValue("timeout-ms", out var t) && int.TryParse(t, out var parsed) ? parsed : 10000;

        using var client = new NamedPipeClientStream(".", pipeName, PipeDirection.InOut, PipeOptions.Asynchronous);
        using var cts = new CancellationTokenSource(timeoutMs);
        await client.ConnectAsync(cts.Token);

        using var writer = new StreamWriter(client, new UTF8Encoding(false), 4096, leaveOpen: true) { AutoFlush = true };
        using var reader = new StreamReader(client, Encoding.UTF8, false, 4096, leaveOpen: true);
        await writer.WriteLineAsync(json.AsMemory(), cts.Token);
        var responseLine = await reader.ReadLineAsync(cts.Token);
        if (string.IsNullOrWhiteSpace(responseLine))
        {
            throw new IOException("Test control pipe returned empty response.");
        }

        return JsonNode.Parse(responseLine)?.AsObject()
            ?? throw new IOException("Test control pipe returned non-object JSON.");
    }

    private static JsonObject RunCheckForeground(Dictionary<string, string> opts)
    {
        var pid = uint.Parse(Require(opts, "pid"));
        var fg = GetForegroundWindow();
        uint fgPid = 0;
        if (fg != IntPtr.Zero)
        {
            _ = GetWindowThreadProcessId(fg, out fgPid);
        }

        return new JsonObject
        {
            ["ok"] = fgPid != pid,
            ["ownedBecameForeground"] = fgPid == pid,
            ["foregroundHwnd"] = fg.ToInt64(),
            ["foregroundPid"] = fgPid,
        };
    }

    private static Dictionary<string, string> ParseOptions(string[] args)
    {
        var map = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        for (var i = 0; i < args.Length; i++)
        {
            var arg = args[i];
            if (!arg.StartsWith("--", StringComparison.Ordinal))
            {
                continue;
            }

            var key = arg[2..];
            var eq = key.IndexOf('=');
            if (eq >= 0)
            {
                map[key[..eq]] = key[(eq + 1)..];
            }
            else if (i + 1 < args.Length && !args[i + 1].StartsWith("--", StringComparison.Ordinal))
            {
                map[key] = args[++i];
            }
            else
            {
                map[key] = "true";
            }
        }

        return map;
    }

    private static string Require(Dictionary<string, string> opts, string key) =>
        opts.TryGetValue(key, out var val) && !string.IsNullOrWhiteSpace(val)
            ? val
            : throw new ArgumentException($"Missing required option --{key}.");

    private static void PrintUsage()
    {
        Console.Error.WriteLine("Usage:");
        Console.Error.WriteLine("  ClipBridge.WindowProbe host --exe <path> [--hidden-desktop|--visible-bottom] [--cwd <dir>] -- <child args...>");
        Console.Error.WriteLine("  ClipBridge.WindowProbe capture --hwnd <dec|0xhex> --out <png> [--method auto|wgc|print] [--timeout-ms 5000]");
        Console.Error.WriteLine("  ClipBridge.WindowProbe diff --base <png> --new <png> [--out-diff <png>] [--tolerance 2]");
        Console.Error.WriteLine("  ClipBridge.WindowProbe pipe --name <pipe> --json <payload> [--timeout-ms 10000]");
        Console.Error.WriteLine("  ClipBridge.WindowProbe check-foreground --pid <pid>");
    }

    [DllImport("user32.dll")]
    private static extern IntPtr GetForegroundWindow();

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);
}
