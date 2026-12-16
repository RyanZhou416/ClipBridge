using ClipBridgeShell_CS.Core.Services;

namespace ClipBridgeShell_CS.ViewModels;

public sealed class TransfersViewModel : CoreAwareViewModel
{
    public TransfersViewModel(CoreLifecycleHost core)
        : base(core)
    {
    }

    public string Title => "Transfers";

    public string StageText =>
        "M5.0 shell skeleton. Transfer task state and controls arrive in M5.6.";
}
