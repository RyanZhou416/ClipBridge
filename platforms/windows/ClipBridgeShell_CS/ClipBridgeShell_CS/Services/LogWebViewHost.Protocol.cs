using System.Text.Json;
using System.Text.Json.Nodes;

namespace ClipBridgeShell_CS.Services;

/// <summary>Protocol v1 page-to-host intent (the page never returns log body text).</summary>
public sealed record LogHostIntent(string Action, int Start, int End, int Caret, int? PointerOffset);

/// <summary>Protocol v1 interaction snapshot using UTF-16 half-open offsets.</summary>
public sealed record LogHostInteraction(
    int Version, int Start, int End, int Caret, bool Held, bool Following, int AnchorLine, double AnchorOffset);

/// <summary>Protocol v1 rejection (stable reason + target version).</summary>
public sealed record LogHostRejection(string Reason, int Version);

// Protocol v1 JSON construction/parsing for the bundled offline editor. Everything
// is built with System.Text.Json.Nodes (AOT-safe; no reflection serialization)
// and parsed with JsonDocument. The editor's exact virtual URL and field names
// are part of its protocol checks.
public sealed partial class LogWebViewHost
{
    private void HandleMessage(JsonElement root)
    {
        if (root.ValueKind != JsonValueKind.Object) return;
        switch (Str(root, "type"))
        {
            case "ready":
                if (Int(root, "protocol", -1) == 1) HandleReady();
                break;
            case "applied":
                HandleApplied(Int(root, "version", -1));
                break;
            case "rejected":
                HandleRejected(Str(root, "reason") ?? "bad-message", Int(root, "version", -1));
                break;
            case "interaction":
                HandleInteraction(root);
                break;
            case "intent":
                HandleIntent(root);
                break;
        }
    }

    private void HandleReady()
    {
        _pageReady = true;
        _initialized = false;
        _inFlight = false;
        _version = 0;
        _held = false;
        _following = true;
        _session = NewSessionId();
        PageReady?.Invoke(this, EventArgs.Empty);
    }

    private void HandleApplied(int version)
    {
        if (version <= 0) return;
        _version = version;
        _inFlight = false;
        _initialized = true;
        Applied?.Invoke(this, version);
    }

    private void HandleRejected(string reason, int version)
    {
        _inFlight = false;
        if (reason is "not-initialized" or "bad-session" or "already-initialized") _initialized = false;
        if (reason is "bad-session" or "already-initialized")
        {
            _pageReady = false;
            try
            {
                _core?.Reload();
            }
            catch (Exception)
            {
                // Availability on the next activation surfaces a reload failure.
            }
        }

        Rejected?.Invoke(this, new LogHostRejection(reason, version));
    }

    private void HandleInteraction(JsonElement root)
    {
        var interaction = new LogHostInteraction(
            Int(root, "version"),
            Int(root, "start"),
            Int(root, "end"),
            Int(root, "caret"),
            Bool(root, "held"),
            Bool(root, "following"),
            Int(root, "anchorLine"),
            Double(root, "anchorOffset"));
        _held = interaction.Held;
        _following = interaction.Following;
        Interaction?.Invoke(this, interaction);
    }

    private void HandleIntent(JsonElement root)
    {
        int? pointerOffset = null;
        if (root.TryGetProperty("pointerOffset", out var pointer)
            && pointer.ValueKind == JsonValueKind.Number
            && pointer.TryGetInt32(out var value))
        {
            pointerOffset = value;
        }

        IntentReceived?.Invoke(this, new LogHostIntent(
            Str(root, "action") ?? string.Empty,
            Int(root, "start"),
            Int(root, "end"),
            Int(root, "caret"),
            pointerOffset));
    }

    private static string NewSessionId() => Guid.NewGuid().ToString("N");

    private static string? Str(JsonElement root, string name) =>
        root.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.String
            ? value.GetString()
            : null;

    private static int Int(JsonElement root, string name, int fallback = 0) =>
        root.TryGetProperty(name, out var value)
        && value.ValueKind == JsonValueKind.Number
        && value.TryGetInt32(out var result)
            ? result
            : fallback;

    private static bool Bool(JsonElement root, string name) =>
        root.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.True;

    private static double Double(JsonElement root, string name) =>
        root.TryGetProperty(name, out var value)
        && value.ValueKind == JsonValueKind.Number
        && value.TryGetDouble(out var result)
            ? result
            : 0;

    private static JsonArray Lines(string[] lines)
    {
        var array = new JsonArray();
        foreach (var line in lines) array.Add(line);
        return array;
    }

    private static string BuildInitJson(string session, string[] lines, bool follow, string locale, string theme) =>
        new JsonObject
        {
            ["type"] = "init",
            ["protocol"] = 1,
            ["session"] = session,
            ["version"] = 1,
            ["lines"] = Lines(lines),
            ["locale"] = locale,
            ["theme"] = theme,
            ["follow"] = follow,
        }.ToJsonString();

    private static string BuildReplaceJson(
        string session, int baseVersion, int version, string[] lines, bool follow,
        bool live, string locale, string theme) =>
        new JsonObject
        {
            ["type"] = "replace",
            ["session"] = session,
            ["baseVersion"] = baseVersion,
            ["version"] = version,
            ["lines"] = Lines(lines),
            ["follow"] = follow,
            ["live"] = live,
            ["locale"] = locale,
            ["theme"] = theme,
        }.ToJsonString();

    private static string BuildPatchJson(
        string session, int baseVersion, int version, int removeHead, string[] append, bool follow) =>
        new JsonObject
        {
            ["type"] = "patch",
            ["session"] = session,
            ["baseVersion"] = baseVersion,
            ["version"] = version,
            ["removeHead"] = removeHead,
            ["append"] = Lines(append),
            ["follow"] = follow,
            ["live"] = true,
        }.ToJsonString();

    private static string BuildViewJson(
        string session, int version, bool? follow, bool? clearSelection, string? locale, string? theme)
    {
        var message = new JsonObject
        {
            ["type"] = "view",
            ["session"] = session,
            ["version"] = version,
        };
        if (follow.HasValue) message["follow"] = follow.Value;
        if (clearSelection.HasValue) message["clearSelection"] = clearSelection.Value;
        if (locale is not null) message["locale"] = locale;
        if (theme is not null) message["theme"] = theme;
        return message.ToJsonString();
    }
}
