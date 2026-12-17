namespace ClipBridgeShell_CS.Services;

public enum CloseWindowAction
{
    HideToTrayWithFirstHint,
    HideToTray,
    ExitApplication,
}

/// <summary>
/// Pure M5.9 close-window decision shared by the App closing handler and MSTest. Host
/// preferences own <c>CloseBehavior</c> (<c>MinimizeToTray</c>/<c>ExitApp</c>) and
/// <c>ShowFirstCloseHint</c>; frame the decision here so it is testable without WinUI.
/// </summary>
public static class CloseBehaviorPolicy
{
    public static CloseWindowAction Decide(
        string? closeBehavior,
        bool showFirstCloseHint,
        bool isExplicitExit)
    {
        if (isExplicitExit
            || string.Equals(closeBehavior, "ExitApp", StringComparison.OrdinalIgnoreCase))
        {
            return CloseWindowAction.ExitApplication;
        }

        return showFirstCloseHint
            ? CloseWindowAction.HideToTrayWithFirstHint
            : CloseWindowAction.HideToTray;
    }
}
