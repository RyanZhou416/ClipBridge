using ClipBridgeShell_CS.Core.Services;

namespace ClipBridgeShell_CS.ViewModels;

public sealed class LogsViewModel : CoreAwareViewModel
{
    public LogsViewModel(CoreLifecycleHost core)
        : base(core)
    {
    }

    public string Title => "Logs";

    public string StageText =>
        "M5.0 shell skeleton. The independent log store browser arrives in M5.7.";
}
