namespace ClipBridgeShell_CS.Services;

/// <summary>What the QuickPaste host should do after the content is on the clipboard.</summary>
public enum AutoPasteDecisionKind
{
    AutoPaste,
    CopyOnlyWithNotice,
}

/// <summary>
/// Decision for the post-copy auto-paste step. <see cref="Notice"/> is the
/// user-facing copy-only guidance shown when auto-paste is degraded.
/// </summary>
public readonly record struct AutoPasteDecision(AutoPasteDecisionKind Kind, string? Notice)
{
    public static AutoPasteDecision AutoPaste
    {
        get;
    } =
        new(AutoPasteDecisionKind.AutoPaste, null);

    public bool IsAutoPaste => Kind == AutoPasteDecisionKind.AutoPaste;

    public static AutoPasteDecision CopyOnly(string notice) =>
        new(AutoPasteDecisionKind.CopyOnlyWithNotice, notice);
}

/// <summary>
/// Pure, testable QuickPaste policy: hotkey parsing, multi-monitor work-area
/// clamping, and the auto-paste safety rules (800 ms, focus, UIPI, Shift).
/// </summary>
public static class QuickPastePlacement
{
    public const long AutoPasteSafetyThresholdMs = 800;
    public const uint ModAlt = 0x0001;
    public const uint ModControl = 0x0002;
    public const uint ModShift = 0x0004;
    public const uint ModWin = 0x0008;

    private const string NoticeAutoPasteOff =
        "Auto-paste is off. The item is on the clipboard — press Ctrl+V.";
    private const string NoticeShiftHeld = "Copied to the clipboard. Press Ctrl+V to paste.";
    private const string NoticeLatency = "Content is ready. Press Ctrl+V to paste.";
    private const string NoticeForegroundChanged =
        "The foreground window changed. Press Ctrl+V to paste.";
    private const string NoticeElevatedTarget =
        "The target window is elevated. Press Ctrl+V to paste.";

    /// <summary>
    /// Parses <c>Alt+V</c> / <c>Ctrl+Shift+V</c> into <c>RegisterHotKey</c>
    /// modifiers and a virtual key. Requires a modifier so a bare key is never hijacked.
    /// </summary>
    public static bool TryParseHotkey(string hotkeyText, out uint modifiers, out uint virtualKey)
    {
        modifiers = 0;
        virtualKey = 0;
        if (string.IsNullOrWhiteSpace(hotkeyText))
        {
            return false;
        }

        var tokens = hotkeyText.Split('+', StringSplitOptions.TrimEntries);
        if (tokens.Length < 2)
        {
            return false;
        }

        uint parsedModifiers = 0;
        for (var index = 0; index < tokens.Length - 1; index++)
        {
            var bit = tokens[index].ToUpperInvariant() switch
            {
                "CTRL" or "CONTROL" => ModControl,
                "ALT" => ModAlt,
                "SHIFT" => ModShift,
                "WIN" or "WINDOWS" or "META" => ModWin,
                _ => 0u,
            };
            if (bit == 0 || (parsedModifiers & bit) != 0)
            {
                return false;
            }

            parsedModifiers |= bit;
        }

        if (parsedModifiers == 0)
        {
            return false;
        }

        var keyToken = tokens[^1].ToUpperInvariant();
        uint parsedKey = 0;
        if (keyToken.Length == 1)
        {
            var character = keyToken[0];
            if (character is >= 'A' and <= 'Z' or >= '0' and <= '9')
            {
                parsedKey = character;
            }
        }
        else if (keyToken.Length is 2 or 3 && keyToken[0] == 'F'
            && int.TryParse(keyToken[1..], out var functionNumber)
            && functionNumber is >= 1 and <= 24)
        {
            parsedKey = (uint)(0x70 + functionNumber - 1);
        }

        if (parsedKey == 0)
        {
            return false;
        }

        modifiers = parsedModifiers;
        virtualKey = parsedKey;
        return true;
    }

    /// <summary>
    /// Clamps a desired window top-left (the anchor) inside the monitor work area.
    /// Multi-monitor coordinates may be negative; an oversized window pins to the
    /// work-area origin instead of being pushed off-screen.
    /// </summary>
    public static (int X, int Y) ComputeClampedPosition(
        int anchorX, int anchorY, int windowWidth, int windowHeight,
        int workLeft, int workTop, int workRight, int workBottom)
    {
        var left = Math.Min(workLeft, workRight);
        var top = Math.Min(workTop, workBottom);
        var right = Math.Max(workLeft, workRight);
        var bottom = Math.Max(workTop, workBottom);
        var maxX = right - Math.Max(0, windowWidth);
        var maxY = bottom - Math.Max(0, windowHeight);
        var x = maxX < left ? left : Math.Clamp(anchorX, left, maxX);
        var y = maxY < top ? top : Math.Clamp(anchorY, top, maxY);
        return (x, y);
    }

    /// <summary>
    /// Auto-paste only when enabled, Shift not held, elapsed ≤ 800 ms, the recorded
    /// foreground window is still in front, and the target is not a UIPI-elevated window.
    /// </summary>
    public static AutoPasteDecision EvaluateAutoPaste(
        long elapsedMs, bool sameForegroundWindow, bool isTargetElevated,
        bool autoPasteEnabled, bool shiftHeld)
    {
        if (!autoPasteEnabled)
        {
            return AutoPasteDecision.CopyOnly(NoticeAutoPasteOff);
        }

        if (shiftHeld)
        {
            return AutoPasteDecision.CopyOnly(NoticeShiftHeld);
        }

        if (elapsedMs > AutoPasteSafetyThresholdMs)
        {
            return AutoPasteDecision.CopyOnly(NoticeLatency);
        }

        if (!sameForegroundWindow)
        {
            return AutoPasteDecision.CopyOnly(NoticeForegroundChanged);
        }

        if (isTargetElevated)
        {
            return AutoPasteDecision.CopyOnly(NoticeElevatedTarget);
        }

        return AutoPasteDecision.AutoPaste;
    }
}
