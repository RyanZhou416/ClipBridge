using ClipBridgeShell_CS.Core.Services;

namespace ClipBridgeShell_CS.ViewModels;

public sealed class HistoryViewModel : CoreAwareViewModel
{
    public HistoryViewModel(CoreLifecycleHost core)
        : base(core)
    {
    }

    public string Title => "History";

    public string StageText =>
        "M5.0 shell skeleton. The clipboard history projection arrives in M5.2.";
}
