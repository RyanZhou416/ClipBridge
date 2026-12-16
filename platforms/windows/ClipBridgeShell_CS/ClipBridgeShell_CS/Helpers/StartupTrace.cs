using System.Diagnostics;

namespace ClipBridgeShell_CS.Helpers;

// Opt-in startup marks (CB_STARTUP_TRACE=1); keeps the local DragPerfProbe.cs compiling.
internal static class StartupTrace
{
    private static readonly bool Enabled = string.Equals(
        Environment.GetEnvironmentVariable("CB_STARTUP_TRACE"),
        "1",
        StringComparison.Ordinal);

    internal static void Mark(string message)
    {
        if (Enabled)
        {
            Debug.WriteLine($"[startup] {message}");
        }
    }
}
