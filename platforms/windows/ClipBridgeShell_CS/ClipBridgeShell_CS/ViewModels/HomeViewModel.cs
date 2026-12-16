using ClipBridgeShell_CS.Core.Services;

namespace ClipBridgeShell_CS.ViewModels;

public sealed class HomeViewModel : CoreAwareViewModel
{
    public HomeViewModel(CoreLifecycleHost core)
        : base(core)
    {
    }

    public string Title => "Home";

    public string StageText =>
        "M5.0 shell skeleton. The authoritative host dashboard and events arrive in M5.2.";
}
