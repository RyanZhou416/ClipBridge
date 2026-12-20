namespace ClipBridgeShell_CS.Core.ViewLogic;

public sealed record HotkeyValidationResult(
    bool IsValid,
    string? NormalizedHotkey,
    string? ReasonCode,
    string? ErrorMessage);

/// <summary>
/// Centralized global-hotkey conflict table and virtual-key formatter.
/// Blocks OS-reserved and destructive editing shortcuts before RegisterHotKey.
/// </summary>
public static class HotkeyPolicy
{
    private static readonly Dictionary<string, string> ReservedCombos = new(StringComparer.OrdinalIgnoreCase)
    {
        ["Ctrl+C"] = "Conflicts with standard system Copy shortcut.",
        ["Ctrl+V"] = "Conflicts with standard system Paste shortcut.",
        ["Ctrl+X"] = "Conflicts with standard system Cut shortcut.",
        ["Ctrl+A"] = "Conflicts with standard Select All shortcut.",
        ["Ctrl+Z"] = "Conflicts with standard Undo shortcut.",
        ["Ctrl+Y"] = "Conflicts with standard Redo shortcut.",
        ["Alt+F4"] = "Reserved by Windows to close the active window.",
        ["Alt+Tab"] = "Reserved by Windows task switcher.",
        ["Win+L"] = "Reserved by Windows to lock the workstation.",
        ["Win+D"] = "Reserved by Windows to show desktop.",
        ["Win+E"] = "Reserved by Windows File Explorer.",
        ["Win+R"] = "Reserved by Windows Run dialog.",
        ["Win+V"] = "Reserved by Windows built-in Clipboard History.",
        ["Ctrl+Alt+Delete"] = "Reserved by Windows Secure Attention Sequence.",
        ["Ctrl+Shift+Escape"] = "Reserved by Windows Task Manager.",
    };

    public static HotkeyValidationResult Validate(string? rawHotkey)
    {
        if (string.IsNullOrWhiteSpace(rawHotkey))
        {
            return new HotkeyValidationResult(false, null, "empty", "Hotkey cannot be empty.");
        }

        var parts = rawHotkey.Split('+', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);
        if (parts.Length < 2)
        {
            return new HotkeyValidationResult(false, null, "no_modifier", "Global hotkeys must include at least one modifier (Ctrl, Alt, Shift, or Win).");
        }

        var ctrl = false;
        var alt = false;
        var shift = false;
        var win = false;
        string? keyToken = null;

        foreach (var rawPart in parts)
        {
            var p = rawPart.Trim();
            if (p.Equals("Ctrl", StringComparison.OrdinalIgnoreCase) || p.Equals("Control", StringComparison.OrdinalIgnoreCase))
            {
                ctrl = true;
            }
            else if (p.Equals("Alt", StringComparison.OrdinalIgnoreCase))
            {
                alt = true;
            }
            else if (p.Equals("Shift", StringComparison.OrdinalIgnoreCase))
            {
                shift = true;
            }
            else if (p.Equals("Win", StringComparison.OrdinalIgnoreCase) || p.Equals("Windows", StringComparison.OrdinalIgnoreCase))
            {
                win = true;
            }
            else if (keyToken is null)
            {
                keyToken = NormalizeKeyName(p);
            }
            else
            {
                return new HotkeyValidationResult(false, null, "multi_key", "Hotkey may only contain one non-modifier key.");
            }
        }

        if (!(ctrl || alt || shift || win))
        {
            return new HotkeyValidationResult(false, null, "no_modifier", "Global hotkeys must include at least one modifier (Ctrl, Alt, Shift, or Win).");
        }

        if (string.IsNullOrWhiteSpace(keyToken))
        {
            return new HotkeyValidationResult(false, null, "missing_key", "Press a letter, number, or function key alongside the modifier.");
        }

        var canonical = FormatCanonical(ctrl, alt, shift, win, keyToken);
        if (ReservedCombos.TryGetValue(canonical, out var reason))
        {
            return new HotkeyValidationResult(false, canonical, "reserved", $"{canonical}: {reason}");
        }

        if (!IsSupportedRegisterHotKeyToken(keyToken))
        {
            return new HotkeyValidationResult(false, canonical, "unsupported_key", $"Key '{keyToken}' is not supported. Use A-Z, 0-9, or F1-F24.");
        }

        return new HotkeyValidationResult(true, canonical, null, null);
    }

    public static string? TryFormatVirtualKey(bool ctrl, bool alt, bool shift, bool win, int virtualKey)
    {
        if (!(ctrl || alt || shift || win))
        {
            return null;
        }

        var key = virtualKey switch
        {
            >= 0x41 and <= 0x5A => ((char)virtualKey).ToString(),
            >= 0x30 and <= 0x39 => ((char)virtualKey).ToString(),
            >= 0x70 and <= 0x87 => $"F{virtualKey - 0x6F}",
            _ => null,
        };

        return key is null ? null : FormatCanonical(ctrl, alt, shift, win, key);
    }

    private static bool IsSupportedRegisterHotKeyToken(string token)
    {
        if (token.Length == 1)
        {
            var ch = token[0];
            return ch is >= 'A' and <= 'Z' or >= '0' and <= '9';
        }

        return token.Length is 2 or 3
            && (token[0] == 'F' || token[0] == 'f')
            && int.TryParse(token[1..], out var num)
            && num is >= 1 and <= 24;
    }
    private static string FormatCanonical(bool ctrl, bool alt, bool shift, bool win, string key)
    {
        var tokens = new List<string>(5);
        if (ctrl) tokens.Add("Ctrl");
        if (alt) tokens.Add("Alt");
        if (shift) tokens.Add("Shift");
        if (win) tokens.Add("Win");
        tokens.Add(key);
        return string.Join("+", tokens);
    }

    private static string NormalizeKeyName(string token)
    {
        if (token.Length == 1)
        {
            return token.ToUpperInvariant();
        }

        if (token.Equals("Esc", StringComparison.OrdinalIgnoreCase)) return "Escape";
        if (token.Equals("Del", StringComparison.OrdinalIgnoreCase)) return "Delete";
        return char.ToUpperInvariant(token[0]) + token[1..].ToLowerInvariant();
    }
}
