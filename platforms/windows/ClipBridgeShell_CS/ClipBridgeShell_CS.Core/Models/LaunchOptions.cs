namespace ClipBridgeShell_CS.Core.Models;

/// <summary>
/// Parsed command-line launch options for the Windows shell.
/// Test-mode flags isolate data, secrets, window activation, tray, and hotkeys
/// so automated UI verification never touches the user's real profile or focus.
/// </summary>
public sealed record LaunchOptions(
    bool Background,
    bool QuickPaste,
    bool DevMode,
    bool TestMode,
    bool AuthGate,
    string? TestId,
    string? DataRoot,
    string? TestPipe,
    string? ThemeOverride,
    string? LanguageOverride,
    int? WidthLogical,
    int? HeightLogical)
{
    public static LaunchOptions Parse(IReadOnlyList<string> args)
    {
        ArgumentNullException.ThrowIfNull(args);

        var background = false;
        var quickPaste = false;
        var devMode = false;
        var testMode = false;
        var authGate = false;
        string? testId = null;
        string? dataRoot = null;
        string? testPipe = null;
        string? themeOverride = null;
        string? languageOverride = null;
        int? widthLogical = null;
        int? heightLogical = null;

        for (var i = 0; i < args.Count; i++)
        {
            var arg = args[i];
            if (string.IsNullOrWhiteSpace(arg))
            {
                continue;
            }

            if (EqualsFlag(arg, "--background")) { background = true; }
            else if (EqualsFlag(arg, "--quickpaste")) { quickPaste = true; }
            else if (EqualsFlag(arg, "--dev")) { devMode = true; }
            else if (EqualsFlag(arg, "--test-mode")) { testMode = true; }
            else if (EqualsFlag(arg, "--auth-gate")) { authGate = true; }
            else if (TryReadValue(args, ref i, "--test-id", out var id)) { testId = id; }
            else if (TryReadValue(args, ref i, "--data-root", out var root)) { dataRoot = root; }
            else if (TryReadValue(args, ref i, "--test-pipe", out var pipe)) { testPipe = pipe; }
            else if (TryReadValue(args, ref i, "--theme", out var theme)) { themeOverride = theme; }
            else if (TryReadValue(args, ref i, "--lang", out var lang)) { languageOverride = lang; }
            else if (TryReadInt(args, ref i, "--width", 320, 4096, out var w)) { widthLogical = w; }
            else if (TryReadInt(args, ref i, "--height", 240, 2160, out var h)) { heightLogical = h; }
        }

        if (!testMode)
        {
            return new LaunchOptions(
                background,
                quickPaste,
                devMode,
                TestMode: false,
                AuthGate: false,
                TestId: null,
                DataRoot: null,
                TestPipe: null,
                ThemeOverride: null,
                LanguageOverride: null,
                WidthLogical: null,
                HeightLogical: null);
        }

        var normalizedId = SanitizeTestId(testId);
        var resolvedDataRoot = string.IsNullOrWhiteSpace(dataRoot)
            ? Path.Combine(Path.GetTempPath(), $"ClipBridge-Test-{normalizedId}")
            : Path.GetFullPath(dataRoot);

        return new LaunchOptions(
            background,
            quickPaste,
            devMode,
            TestMode: true,
            AuthGate: authGate,
            TestId: normalizedId,
            DataRoot: resolvedDataRoot,
            TestPipe: string.IsNullOrWhiteSpace(testPipe) ? null : testPipe.Trim(),
            ThemeOverride: string.IsNullOrWhiteSpace(themeOverride) ? null : themeOverride.Trim(),
            LanguageOverride: string.IsNullOrWhiteSpace(languageOverride) ? null : languageOverride.Trim(),
            WidthLogical: widthLogical,
            HeightLogical: heightLogical);
    }

    private static bool EqualsFlag(string candidate, string flag) =>
        string.Equals(candidate, flag, StringComparison.OrdinalIgnoreCase);

    private static bool TryReadValue(IReadOnlyList<string> args, ref int index, string flag, out string value)
    {
        var current = args[index];
        var prefix = flag + "=";
        if (current.StartsWith(prefix, StringComparison.OrdinalIgnoreCase))
        {
            value = current[prefix.Length..];
            return true;
        }

        if (EqualsFlag(current, flag) && index + 1 < args.Count)
        {
            index++;
            value = args[index];
            return true;
        }

        value = string.Empty;
        return false;
    }

    private static bool TryReadInt(
        IReadOnlyList<string> args,
        ref int index,
        string flag,
        int min,
        int max,
        out int value)
    {
        if (TryReadValue(args, ref index, flag, out var raw)
            && int.TryParse(raw, out var parsed)
            && parsed >= min
            && parsed <= max)
        {
            value = parsed;
            return true;
        }

        value = 0;
        return false;
    }

    private static string SanitizeTestId(string? raw)
    {
        if (string.IsNullOrWhiteSpace(raw))
        {
            return $"pid-{Environment.ProcessId}";
        }

        var chars = raw.Trim()
            .Select(ch => char.IsAsciiLetterOrDigit(ch) || ch is '-' or '_' ? ch : '-')
            .Take(48)
            .ToArray();
        return chars.Length == 0 ? $"pid-{Environment.ProcessId}" : new string(chars);
    }
}
