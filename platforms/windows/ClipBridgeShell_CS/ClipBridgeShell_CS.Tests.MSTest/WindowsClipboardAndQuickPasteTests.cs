using ClipBridgeShell_CS.Services;

namespace ClipBridgeShell_CS.Tests.MSTest;

[TestClass]
public sealed class WindowsClipboardAndQuickPasteTests
{
    [TestMethod]
    public void PrivacyMarkers_AreDetectedAndSkipped()
    {
        Assert.IsTrue(
            ClipboardAdapter.HasPrivacyMarker(["ExcludeClipboardContentFromMonitorProcessing"], null),
            "ExcludeClipboardContentFromMonitorProcessing must be treated as private");
        Assert.IsTrue(
            ClipboardAdapter.HasPrivacyMarker(["excludeclipboardcontentfrommonitorprocessing"], null),
            "privacy marker names are case-insensitive");
        Assert.IsTrue(
            ClipboardAdapter.HasPrivacyMarker(["Clipboard Viewer Ignore"], null),
            "Clipboard Viewer Ignore must be treated as private");
        Assert.IsTrue(
            ClipboardAdapter.HasPrivacyMarker(["clipboard viewer ignore"], 1u),
            "Clipboard Viewer Ignore wins even when CanIncludeInClipboardHistory is 1");
        Assert.IsTrue(
            ClipboardAdapter.HasPrivacyMarker([], 0u),
            "CanIncludeInClipboardHistory = 0 must be treated as private");

        Assert.IsFalse(
            ClipboardAdapter.HasPrivacyMarker([], 1u),
            "CanIncludeInClipboardHistory = 1 is allowed");
        Assert.IsFalse(
            ClipboardAdapter.HasPrivacyMarker([], null),
            "an absent CanIncludeInClipboardHistory format is allowed");
        Assert.IsFalse(
            ClipboardAdapter.HasPrivacyMarker(["CF_UNICODETEXT", "HTML Format", "PNG"], 1u),
            "ordinary formats without privacy markers are allowed");
    }

    [TestMethod]
    public void QuickPastePlacement_ClampsInsideMultiMonitorWorkArea()
    {
        var primary = QuickPastePlacement.ComputeClampedPosition(1900, 1000, 420, 520, 0, 0, 1920, 1040);
        Assert.AreEqual(
            (1500, 520),
            primary,
            "primary monitor: bottom-right overflow clamps inside the work area");

        var left = QuickPastePlacement.ComputeClampedPosition(-1900, 500, 420, 520, -1920, 0, 0, 1040);
        Assert.AreEqual(
            (-1900, 500),
            left,
            "left secondary monitor: negative X stays on that monitor");

        var upper = QuickPastePlacement.ComputeClampedPosition(-500, -1000, 420, 520, -1920, -1080, 0, 0);
        Assert.AreEqual(
            (-500, -1000),
            upper,
            "upper secondary monitor: negative Y stays on that monitor");

        var originOverflow = QuickPastePlacement.ComputeClampedPosition(-2000, -2000, 420, 520, -1920, -1080, 0, 0);
        Assert.AreEqual(
            (-1920, -1080),
            originOverflow,
            "an anchor beyond the top-left clamps to the work-area origin");

        var farEdge = QuickPastePlacement.ComputeClampedPosition(-10, -10, 420, 520, -1920, -1080, 0, 0);
        Assert.AreEqual(
            (-420, -520),
            farEdge,
            "overflow on a negative-origin monitor clamps to its far edge");

        var oversized = QuickPastePlacement.ComputeClampedPosition(100, 100, 3000, 2000, 0, 0, 1920, 1040);
        Assert.AreEqual(
            (0, 0),
            oversized,
            "a window larger than the work area pins to the work-area origin");
    }

    [TestMethod]
    public void QuickPasteAutoPaste_Enforces800msFocusUipiAndShiftRules()
    {
        var allowed = QuickPastePlacement.EvaluateAutoPaste(800, true, false, true, false);
        Assert.IsTrue(allowed.IsAutoPaste, "800 ms exactly is still within the auto-paste threshold");
        Assert.IsNull(allowed.Notice, "the allowed path carries no notice");
        Assert.IsTrue(
            QuickPastePlacement.EvaluateAutoPaste(0, true, false, true, false).IsAutoPaste,
            "immediately-ready content auto-pastes");

        var slow = QuickPastePlacement.EvaluateAutoPaste(801, true, false, true, false);
        Assert.AreEqual(
            AutoPasteDecisionKind.CopyOnlyWithNotice,
            slow.Kind,
            "a fetch above 800 ms must not inject Ctrl+V");
        Assert.IsFalse(string.IsNullOrWhiteSpace(slow.Notice), "slow fallback must carry a notice");

        var focusChanged = QuickPastePlacement.EvaluateAutoPaste(200, false, false, true, false);
        Assert.AreEqual(
            AutoPasteDecisionKind.CopyOnlyWithNotice,
            focusChanged.Kind,
            "a changed foreground window must not receive Ctrl+V");
        Assert.IsFalse(string.IsNullOrWhiteSpace(focusChanged.Notice));

        var elevated = QuickPastePlacement.EvaluateAutoPaste(200, true, true, true, false);
        Assert.AreEqual(
            AutoPasteDecisionKind.CopyOnlyWithNotice,
            elevated.Kind,
            "a UIPI-elevated target must fall back to copy only");
        Assert.IsFalse(string.IsNullOrWhiteSpace(elevated.Notice));

        var shift = QuickPastePlacement.EvaluateAutoPaste(200, true, false, true, true);
        Assert.AreEqual(
            AutoPasteDecisionKind.CopyOnlyWithNotice,
            shift.Kind,
            "Shift+Enter must only copy");
        Assert.IsFalse(string.IsNullOrWhiteSpace(shift.Notice));

        var disabled = QuickPastePlacement.EvaluateAutoPaste(200, true, false, false, false);
        Assert.AreEqual(
            AutoPasteDecisionKind.CopyOnlyWithNotice,
            disabled.Kind,
            "with auto-paste disabled the shell must only copy");
        Assert.IsFalse(string.IsNullOrWhiteSpace(disabled.Notice));
    }

    [TestMethod]
    public void HotkeyParser_ParsesDefaultAltVAndModifiers()
    {
        Assert.IsTrue(QuickPastePlacement.TryParseHotkey("Alt+V", out var altModifiers, out var altKey));
        Assert.AreEqual(QuickPastePlacement.ModAlt, altModifiers, "Alt+V uses MOD_ALT");
        Assert.AreEqual((uint)'V', altKey, "Alt+V resolves to virtual key V");

        Assert.IsTrue(QuickPastePlacement.TryParseHotkey("Ctrl+Shift+V", out var comboModifiers, out var comboKey));
        Assert.AreEqual(
            QuickPastePlacement.ModControl | QuickPastePlacement.ModShift,
            comboModifiers,
            "Ctrl+Shift+V combines MOD_CONTROL and MOD_SHIFT");
        Assert.AreEqual((uint)'V', comboKey);

        Assert.IsTrue(QuickPastePlacement.TryParseHotkey("control+alt+win+F12", out var mixedModifiers, out var f12));
        Assert.AreEqual(
            QuickPastePlacement.ModControl | QuickPastePlacement.ModAlt | QuickPastePlacement.ModWin,
            mixedModifiers,
            "modifier names are case-insensitive and order-independent");
        Assert.AreEqual(0x7Bu, f12, "F12 maps to VK_F12");

        Assert.IsFalse(QuickPastePlacement.TryParseHotkey(string.Empty, out _, out _));
        Assert.IsFalse(QuickPastePlacement.TryParseHotkey("   ", out _, out _));
        Assert.IsFalse(QuickPastePlacement.TryParseHotkey("Alt+", out _, out _), "a missing key is rejected");
        Assert.IsFalse(QuickPastePlacement.TryParseHotkey("Ctrl+Shift", out _, out _), "modifiers alone are not a hotkey");
        Assert.IsFalse(QuickPastePlacement.TryParseHotkey("Ctrl+Alt+", out _, out _));
        Assert.IsFalse(QuickPastePlacement.TryParseHotkey("V", out _, out _), "a bare key is rejected");
        Assert.IsFalse(
            QuickPastePlacement.TryParseHotkey("Alt+Alt+V", out _, out _),
            "duplicate modifiers are rejected");
        Assert.IsFalse(
            QuickPastePlacement.TryParseHotkey("Alt+Shift+Space", out _, out _),
            "unsupported key names are rejected");
        Assert.IsFalse(
            QuickPastePlacement.TryParseHotkey("Hyper+V", out _, out _),
            "unknown modifiers are rejected");
    }
}
