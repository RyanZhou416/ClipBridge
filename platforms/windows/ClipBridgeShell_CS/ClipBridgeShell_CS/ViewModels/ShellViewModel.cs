using ClipBridgeShell_CS.Core.Services;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Shell chrome state: the top Core status strip. Navigation is handled by
/// <see cref="Views.ShellPage"/> through <see cref="Services.NavigationService"/>.
/// </summary>
public sealed class ShellViewModel : CoreAwareViewModel
{
    public ShellViewModel(CoreLifecycleHost core)
        : base(core)
    {
    }

    public string WindowTitle => "ClipBridge";

    public string ShellStageText => "M5.0 shell skeleton";
}
