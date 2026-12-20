#Requires -Version 7.0
<#
.SYNOPSIS
    Signs or verifies a ClipBridge ES256 (ECDSA P-256 + SHA-256) update manifest.

.DESCRIPTION
    Pure PowerShell 7 + native .NET Cryptography tool (zero external binaries).
    Produces the exact canonical JSON envelope verified by
    ClipBridgeShell_CS.Core.Services.UpdateManifestVerifier.
#>
[CmdletBinding()]
param(
    [switch]$GenerateTestKeyPair,
    [string]$KeyOutDir = '',
    [switch]$Verify,
    [string]$ManifestPath = '',
    [string]$PublicKeyPem = '',
    [string]$PrivateKeyPem = '',
    [string]$Version = '',
    [string]$Channel = 'stable',
    [string]$ArtifactDir = '',
    [string]$BaseUrl = '',
    [string]$ReleaseNotesUrl = '',
    [string]$KeyId = 'clipbridge-release-1',
    [string]$OutFile = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-CanonicalPayloadBytes([object]$Payload) {
    $sortedArtifacts = @($Payload.artifacts | Sort-Object -CaseSensitive -Culture ([Globalization.CultureInfo]::InvariantCulture) -Property format, fileName)
    $artArr = [System.Text.Json.Nodes.JsonArray]::new()
    foreach ($a in $sortedArtifacts) {
        $obj = [System.Text.Json.Nodes.JsonObject]::new()
        $obj['fileName'] = [string]$a.fileName
        $obj['format'] = [string]$a.format
        $obj['sha256'] = ([string]$a.sha256).ToLowerInvariant()
        $obj['sizeBytes'] = [long]$a.sizeBytes
        $obj['url'] = [string]$a.url
        $artArr.Add($obj)
    }
    $root = [System.Text.Json.Nodes.JsonObject]::new()
    $root['artifacts'] = $artArr
    $root['channel'] = [string]$Payload.channel
    $root['publishedAtUtc'] = [string]$Payload.publishedAtUtc
    $root['releaseNotesUrl'] = [string]$Payload.releaseNotesUrl
    $root['schemaVersion'] = [int]$Payload.schemaVersion
    $root['version'] = [string]$Payload.version
    $opts = [System.Text.Json.JsonSerializerOptions]::new()
    $opts.WriteIndented = $false
    return [Text.Encoding]::UTF8.GetBytes($root.ToJsonString($opts))
}

if ($GenerateTestKeyPair) {
    if ([string]::IsNullOrWhiteSpace($KeyOutDir)) { throw '-KeyOutDir is required with -GenerateTestKeyPair.' }
    $null = New-Item -ItemType Directory -Force -Path $KeyOutDir
    $ecdsa = [Security.Cryptography.ECDsa]::Create([Security.Cryptography.ECCurve+NamedCurves]::nistP256)
    try {
        $privPem = $ecdsa.ExportPkcs8PrivateKeyPem()
        $pubPem = $ecdsa.ExportSubjectPublicKeyInfoPem()
        $privPath = Join-Path $KeyOutDir 'test-private.pem'
        $pubPath = Join-Path $KeyOutDir 'test-public.pem'
        [IO.File]::WriteAllText($privPath, $privPem, [Text.UTF8Encoding]::new($false))
        [IO.File]::WriteAllText($pubPath, $pubPem, [Text.UTF8Encoding]::new($false))
        Write-Host "OK: generated ephemeral P-256 test keypair in $KeyOutDir" -ForegroundColor Green
        exit 0
    } finally {
        $ecdsa.Dispose()
    }
}

if ($Verify) {
    if ([string]::IsNullOrWhiteSpace($ManifestPath) -or [string]::IsNullOrWhiteSpace($PublicKeyPem)) {
        throw '-Verify requires -ManifestPath and -PublicKeyPem.'
    }
    $doc = [System.Text.Json.Nodes.JsonNode]::Parse([IO.File]::ReadAllText($ManifestPath, [Text.Encoding]::UTF8)).AsObject()
    $algo = $doc['algorithm'].GetValue[string]()
    if ($algo -ne 'ES256') { throw "Unsupported algorithm: $algo" }
    $sigBytes = [Convert]::FromBase64String($doc['signature'].GetValue[string]())
    $p = $doc['payload'].AsObject()
    $arts = foreach ($node in $p['artifacts'].AsArray()) {
        $a = $node.AsObject()
        [pscustomobject]@{
            format    = $a['format'].GetValue[string]()
            fileName  = $a['fileName'].GetValue[string]()
            url       = $a['url'].GetValue[string]()
            sizeBytes = $a['sizeBytes'].GetValue[long]()
            sha256    = $a['sha256'].GetValue[string]()
        }
    }
    $payloadObj = [pscustomobject]@{
        schemaVersion   = $p['schemaVersion'].GetValue[int]()
        channel         = $p['channel'].GetValue[string]()
        version         = $p['version'].GetValue[string]()
        publishedAtUtc  = $p['publishedAtUtc'].GetValue[string]()
        releaseNotesUrl = $p['releaseNotesUrl'].GetValue[string]()
        artifacts       = @($arts)
    }
    $canonical = Get-CanonicalPayloadBytes $payloadObj
    $pubText = [IO.File]::ReadAllText($PublicKeyPem, [Text.Encoding]::UTF8)
    $ecdsa = [Security.Cryptography.ECDsa]::Create()
    try {
        $ecdsa.ImportFromPem($pubText)
        if (-not $ecdsa.VerifyData($canonical, $sigBytes, [Security.Cryptography.HashAlgorithmName]::SHA256)) {
            throw 'Signature verification FAILED.'
        }
    } finally {
        $ecdsa.Dispose()
    }
    Write-Host ("OK: verified ES256 update manifest v{0} ({1} artifact(s))" -f $payloadObj.version, @($payloadObj.artifacts).Count) -ForegroundColor Green
    exit 0
}

if ([string]::IsNullOrWhiteSpace($Version) -or [string]::IsNullOrWhiteSpace($ArtifactDir) -or [string]::IsNullOrWhiteSpace($BaseUrl) -or [string]::IsNullOrWhiteSpace($PrivateKeyPem) -or [string]::IsNullOrWhiteSpace($OutFile)) {
    throw 'Signing requires -Version, -ArtifactDir, -BaseUrl, -PrivateKeyPem, and -OutFile.'
}

$files = Get-ChildItem -LiteralPath $ArtifactDir -File | Where-Object { $_.Extension -in @('.msi', '.exe', '.zip') }
if (@($files).Count -eq 0) { throw "No .msi/.exe/.zip artifacts found in $ArtifactDir" }

$artifacts = foreach ($f in $files) {
    $fmt = switch ($f.Extension.ToLowerInvariant()) {
        '.msi' { 'msi' }
        '.exe' { 'user-exe' }
        '.zip' { 'portable-zip' }
    }
    $hash = (Get-FileHash -LiteralPath $f.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    [pscustomobject]@{
        format    = $fmt
        fileName  = $f.Name
        url       = ($BaseUrl.TrimEnd('/') + '/' + $f.Name)
        sizeBytes = [long]$f.Length
        sha256    = $hash
    }
}

$payload = [pscustomobject]@{
    schemaVersion   = 1
    channel         = $Channel
    version         = $Version
    publishedAtUtc  = [DateTime]::UtcNow.ToString('o')
    releaseNotesUrl = $ReleaseNotesUrl
    artifacts       = @($artifacts)
}
$canonical = Get-CanonicalPayloadBytes $payload
$privText = [IO.File]::ReadAllText($PrivateKeyPem, [Text.Encoding]::UTF8)
$ecdsa = [Security.Cryptography.ECDsa]::Create()
try {
    $ecdsa.ImportFromPem($privText)
    $sig = $ecdsa.SignData($canonical, [Security.Cryptography.HashAlgorithmName]::SHA256)
} finally {
    $ecdsa.Dispose()
}

$envelope = [System.Text.Json.Nodes.JsonObject]::new()
$envelope['algorithm'] = 'ES256'
$envelope['keyId'] = $KeyId
$envelope['signature'] = [Convert]::ToBase64String($sig)
$envelope['payload'] = [System.Text.Json.Nodes.JsonNode]::Parse([Text.Encoding]::UTF8.GetString($canonical))
$opts = [System.Text.Json.JsonSerializerOptions]::new()
$opts.WriteIndented = $true
$outDir = Split-Path -Parent ([IO.Path]::GetFullPath($OutFile))
if ($outDir) { $null = New-Item -ItemType Directory -Force -Path $outDir }
[IO.File]::WriteAllText($OutFile, $envelope.ToJsonString($opts), [Text.UTF8Encoding]::new($false))
Write-Host ("OK: signed ES256 update manifest -> {0} (v{1}, {2} artifact(s))" -f $OutFile, $Version, @($artifacts).Count) -ForegroundColor Green
exit 0
