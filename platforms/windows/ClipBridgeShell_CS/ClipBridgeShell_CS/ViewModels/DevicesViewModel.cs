using ClipBridgeShell_CS.Core.Services;

namespace ClipBridgeShell_CS.ViewModels;

public sealed class DevicesViewModel : CoreAwareViewModel
{
    public DevicesViewModel(CoreLifecycleHost core)
        : base(core)
    {
    }

    public string Title => "Devices";

    public string StageText =>
        "M5.0 shell skeleton. Peer trust and pairing arrive in M5.5.";
}
