using System.Globalization;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace ClipBridgeShell_CS.Core.Services;

public sealed record UpdateArtifact(
    string Format,
    string FileName,
    string Url,
    long SizeBytes,
    string Sha256Hex);

public sealed record UpdateManifestPayload(
    int SchemaVersion,
    string Channel,
    string Version,
    string PublishedAtUtc,
    string ReleaseNotesUrl,
    IReadOnlyList<UpdateArtifact> Artifacts);

public sealed record UpdateVerificationResult(
    bool Valid,
    bool IsNewerThanCurrent,
    UpdateManifestPayload? Payload,
    string? Error);

/// <summary>
/// Zero-NuGet, AOT/Trim-clean cryptographic verifier for signed ClipBridge
/// update manifests using native .NET ECDSA P-256 + SHA-256 (ES256).
/// Fails closed on signature mismatch, invalid HTTPS URLs, malformed SHA-256
/// digests, or unsupported schema versions, and prevents version downgrades.
/// </summary>
public static class UpdateManifestVerifier
{
    public const int SupportedSchemaVersion = 1;
    public const string ExpectedAlgorithm = "ES256";
    public const int MaxManifestBytes = 256 * 1024;

    public static byte[] CanonicalizePayload(UpdateManifestPayload payload)
    {
        ArgumentNullException.ThrowIfNull(payload);
        var artifacts = new JsonArray();
        foreach (var art in payload.Artifacts.OrderBy(a => a.Format, StringComparer.Ordinal).ThenBy(a => a.FileName, StringComparer.Ordinal))
        {
            artifacts.Add(new JsonObject
            {
                ["fileName"] = art.FileName,
                ["format"] = art.Format,
                ["sha256"] = art.Sha256Hex.ToLowerInvariant(),
                ["sizeBytes"] = art.SizeBytes,
                ["url"] = art.Url,
            });
        }

        var canonical = new JsonObject
        {
            ["artifacts"] = artifacts,
            ["channel"] = payload.Channel,
            ["publishedAtUtc"] = payload.PublishedAtUtc,
            ["releaseNotesUrl"] = payload.ReleaseNotesUrl,
            ["schemaVersion"] = payload.SchemaVersion,
            ["version"] = payload.Version,
        };

        return Encoding.UTF8.GetBytes(canonical.ToJsonString(new JsonSerializerOptions { WriteIndented = false }));
    }

    public static string SignManifestJson(UpdateManifestPayload payload, ECDsa privateKey, string keyId)
    {
        ArgumentNullException.ThrowIfNull(payload);
        ArgumentNullException.ThrowIfNull(privateKey);
        ArgumentException.ThrowIfNullOrWhiteSpace(keyId);

        var canonicalBytes = CanonicalizePayload(payload);
        var signature = privateKey.SignData(canonicalBytes, HashAlgorithmName.SHA256);

        var envelope = new JsonObject
        {
            ["algorithm"] = ExpectedAlgorithm,
            ["keyId"] = keyId,
            ["signature"] = Convert.ToBase64String(signature),
            ["payload"] = JsonNode.Parse(canonicalBytes),
        };

        return envelope.ToJsonString(new JsonSerializerOptions { WriteIndented = true });
    }

    public static UpdateVerificationResult VerifyManifestJson(
        string manifestJson,
        string publicKeyPem,
        string currentVersion)
    {
        if (string.IsNullOrWhiteSpace(manifestJson))
        {
            return Fail("Manifest JSON is empty.");
        }

        if (Encoding.UTF8.GetByteCount(manifestJson) > MaxManifestBytes)
        {
            return Fail($"Manifest exceeds maximum size ({MaxManifestBytes} bytes).");
        }

        if (string.IsNullOrWhiteSpace(publicKeyPem))
        {
            return Fail("Public key PEM is required.");
        }

        JsonObject? root;
        try
        {
            root = JsonNode.Parse(manifestJson) as JsonObject;
        }
        catch (JsonException ex)
        {
            return Fail($"Invalid manifest JSON: {ex.Message}");
        }

        if (root is null)
        {
            return Fail("Manifest root must be a JSON object.");
        }

        var algorithm = root["algorithm"]?.GetValue<string>();
        if (!string.Equals(algorithm, ExpectedAlgorithm, StringComparison.Ordinal))
        {
            return Fail($"Unsupported signature algorithm '{algorithm ?? "(null)"}'.");
        }

        var sigB64 = root["signature"]?.GetValue<string>();
        if (string.IsNullOrWhiteSpace(sigB64))
        {
            return Fail("Missing manifest signature.");
        }

        byte[] sigBytes;
        try
        {
            sigBytes = Convert.FromBase64String(sigB64);
        }
        catch (FormatException)
        {
            return Fail("Manifest signature is not valid Base64.");
        }

        if (root["payload"] is not JsonObject payloadObj)
        {
            return Fail("Manifest payload is missing.");
        }

        if (!TryParsePayload(payloadObj, out var payload, out var parseError) || payload is null)
        {
            return Fail(parseError ?? "Invalid manifest payload.");
        }

        var canonicalBytes = CanonicalizePayload(payload);
        try
        {
            using var ecdsa = ECDsa.Create();
            ecdsa.ImportFromPem(publicKeyPem);
            if (!ecdsa.VerifyData(canonicalBytes, sigBytes, HashAlgorithmName.SHA256))
            {
                return Fail("Cryptographic signature verification failed.");
            }
        }
        catch (Exception ex)
        {
            return Fail($"Signature verification error: {ex.Message}");
        }

        if (!TryParseThreePartVersion(payload.Version, out var targetVer)
            || !TryParseThreePartVersion(currentVersion, out var curVer))
        {
            return Fail("Version strings must use strict Major.Minor.Patch format.");
        }

        return new UpdateVerificationResult(
            Valid: true,
            IsNewerThanCurrent: targetVer > curVer,
            Payload: payload,
            Error: null);
    }

    public static bool VerifyArtifactSha256(string filePath, string expectedSha256Hex)
    {
        if (string.IsNullOrWhiteSpace(filePath) || !File.Exists(filePath) || !IsHex64(expectedSha256Hex))
        {
            return false;
        }

        using var stream = File.OpenRead(filePath);
        var actual = SHA256.HashData(stream);
        var expected = Convert.FromHexString(expectedSha256Hex);
        return CryptographicOperations.FixedTimeEquals(actual, expected);
    }

    private static bool TryParsePayload(JsonObject obj, out UpdateManifestPayload? payload, out string? error)
    {
        payload = null;
        var schemaVersion = obj["schemaVersion"]?.GetValue<int>() ?? 0;
        if (schemaVersion != SupportedSchemaVersion)
        {
            error = $"Unsupported manifest schemaVersion {schemaVersion}.";
            return false;
        }

        var channel = obj["channel"]?.GetValue<string>() ?? string.Empty;
        var version = obj["version"]?.GetValue<string>() ?? string.Empty;
        var published = obj["publishedAtUtc"]?.GetValue<string>() ?? string.Empty;
        var notesUrl = obj["releaseNotesUrl"]?.GetValue<string>() ?? string.Empty;
        if (string.IsNullOrWhiteSpace(channel) || !TryParseThreePartVersion(version, out _))
        {
            error = "Manifest channel or version is invalid.";
            return false;
        }

        if (!string.IsNullOrWhiteSpace(notesUrl) && !IsHttpsUrl(notesUrl))
        {
            error = "Release notes URL must use HTTPS.";
            return false;
        }

        if (obj["artifacts"] is not JsonArray artArr || artArr.Count == 0)
        {
            error = "Manifest must include at least one artifact.";
            return false;
        }

        var list = new List<UpdateArtifact>(artArr.Count);
        foreach (var node in artArr)
        {
            if (node is not JsonObject a)
            {
                error = "Artifact entry must be an object.";
                return false;
            }

            var format = a["format"]?.GetValue<string>() ?? string.Empty;
            var fileName = a["fileName"]?.GetValue<string>() ?? string.Empty;
            var url = a["url"]?.GetValue<string>() ?? string.Empty;
            var size = a["sizeBytes"]?.GetValue<long>() ?? -1;
            var sha = a["sha256"]?.GetValue<string>() ?? string.Empty;
            if (string.IsNullOrWhiteSpace(format) || string.IsNullOrWhiteSpace(fileName)
                || !IsHttpsUrl(url) || size <= 0 || !IsHex64(sha))
            {
                error = $"Artifact '{fileName}' failed schema/HTTPS/SHA-256 validation.";
                return false;
            }

            list.Add(new UpdateArtifact(format, fileName, url, size, sha.ToLowerInvariant()));
        }

        payload = new UpdateManifestPayload(schemaVersion, channel, version, published, notesUrl, list);
        error = null;
        return true;
    }

    private static bool TryParseThreePartVersion(string text, out Version version)
    {
        version = new Version(0, 0, 0);
        if (string.IsNullOrWhiteSpace(text))
        {
            return false;
        }

        var parts = text.Trim().Split('.');
        if (parts.Length != 3)
        {
            return false;
        }

        if (!int.TryParse(parts[0], NumberStyles.None, CultureInfo.InvariantCulture, out var major)
            || !int.TryParse(parts[1], NumberStyles.None, CultureInfo.InvariantCulture, out var minor)
            || !int.TryParse(parts[2], NumberStyles.None, CultureInfo.InvariantCulture, out var patch))
        {
            return false;
        }

        version = new Version(major, minor, patch);
        return true;
    }

    private static bool IsHttpsUrl(string url) =>
        Uri.TryCreate(url, UriKind.Absolute, out var uri)
        && string.Equals(uri.Scheme, Uri.UriSchemeHttps, StringComparison.OrdinalIgnoreCase);

    private static bool IsHex64(string text)
    {
        if (string.IsNullOrEmpty(text) || text.Length != 64)
        {
            return false;
        }

        foreach (var ch in text)
        {
            var isHex = (ch >= '0' && ch <= '9') || (ch >= 'a' && ch <= 'f') || (ch >= 'A' && ch <= 'F');
            if (!isHex)
            {
                return false;
            }
        }

        return true;
    }

    private static UpdateVerificationResult Fail(string message) => new(false, false, null, message);
}
