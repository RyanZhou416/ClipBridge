using ClipBridgeShell_CS.Core.Models;
using ClipBridgeShell_CS.Core.Services;

using Microsoft.UI.Xaml;

namespace ClipBridgeShell_CS.ViewModels;

/// <summary>
/// Shell chrome state: the top Core status strip plus the auth-gate/workspace
/// visibility switch. Navigation stays in <see cref="Views.ShellPage"/>.
/// </summary>
public sealed class ShellViewModel : CoreAwareViewModel
{
    public ShellViewModel(CoreLifecycleHost core)
        : base(core)
    {
        core.StateChanged += OnCoreStateChanged;
    }

    public string WindowTitle => "ClipBridge";

    public string ShellStageText => "M5.1 lifecycle and secure storage";

    public Visibility WorkspaceVisibility =>
        Core.State is CoreState.Ready or CoreState.Degraded
            ? Visibility.Visible
            : Visibility.Collapsed;

    public Visibility AuthGateVisibility =>
        Core.State is CoreState.SetupRequired or CoreState.Locked
            ? Visibility.Visible
            : Visibility.Collapsed;

    protected override void DisposeCore()
    {
        Core.StateChanged -= OnCoreStateChanged;
        base.DisposeCore();
    }

    private void OnCoreStateChanged(CoreState state)
    {
        RunOnUi(() =>
        {
            OnPropertyChanged(nameof(WorkspaceVisibility));
            OnPropertyChanged(nameof(AuthGateVisibility));
        });
    }
}
