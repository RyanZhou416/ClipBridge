using Microsoft.Windows.ApplicationModel.DynamicDependency;

[assembly: WinUITestTarget(typeof(ClipBridgeShell_CS.App))]

namespace ClipBridgeShell_CS.Tests.MSTest;

/// <summary>
/// Keeps the WinUI test host bootstrapped the same way as the pre-reset suite.
/// The M5.0 probes are plain <c>[TestMethod]</c>s and never touch App UI paths.
/// </summary>
[TestClass]
public sealed class Initialize
{
    [AssemblyInitialize]
    public static void AssemblyInitialize(TestContext context)
    {
        Bootstrap.TryInitialize(0x00010001, out _);
    }

    [AssemblyCleanup]
    public static void AssemblyCleanup()
    {
        Bootstrap.Shutdown();
    }
}
