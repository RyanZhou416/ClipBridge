#Requires -Version 7.0
<#
.SYNOPSIS
    Generates or verifies THIRD-PARTY-NOTICES.txt for ClipBridge's shipped
    Windows dependencies (migrated from Argus's scripts/notices.mjs).

.DESCRIPTION
    Collects:
    1. Runtime third-party Rust crates linked into cb_core_ffi for
       x86_64-pc-windows-msvc (excluding workspace crates and proc-macros)
       using `cargo metadata --format-version 1 --locked --offline`, including
       deduplicated license/notice texts from local cargo sources.
    2. Direct NuGet packages referenced by ClipBridgeShell_CS.csproj.

    Run with -Update to regenerate THIRD-PARTY-NOTICES.txt.
    Run without -Update (default) to fail if THIRD-PARTY-NOTICES.txt is missing
    or out of date.
#>
[CmdletBinding()]
param(
    [switch]$Update,
    [string]$OutFile = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
if ([string]::IsNullOrWhiteSpace($OutFile)) {
    $OutFile = Join-Path $repo 'THIRD-PARTY-NOTICES.txt'
}
$OutFile = [IO.Path]::GetFullPath($OutFile)

$licenseFileRegex = '^(licen[cs]e|copying|copyright|notice|unlicense)([-_.].*)?$'
$notTextRegex = '\.(rs|toml|json|js|ts|html|py|sh|yml|yaml|xml)$'

function Get-NormalizedText([string]$Path) {
    $raw = [IO.File]::ReadAllText($Path, [Text.Encoding]::UTF8)
    $raw = $raw -replace "^\uFEFF", ''
    $raw = $raw -replace "`r`n?", "`n"
    $lines = $raw -split "`n" | ForEach-Object { $_.TrimEnd(' ', "`t") }
    return (($lines -join "`n").Trim())
}

function Get-Sha256Hex([string]$Text) {
    $bytes = [Text.Encoding]::UTF8.GetBytes($Text)
    $hash = [Security.Cryptography.SHA256]::HashData($bytes)
    return ([Convert]::ToHexString($hash).ToLowerInvariant())
}

# 1. Collect runtime Rust crates linked into cb_core_ffi (x86_64-pc-windows-msvc).
Push-Location $repo
try {
    $metaRaw = & cargo metadata --format-version 1 --locked --offline --filter-platform x86_64-pc-windows-msvc 2>&1
    if ($LASTEXITCODE -ne 0) {
        throw "cargo metadata failed (ensure dependencies are fetched via 'cargo fetch --locked'): $($metaRaw -join "`n")"
    }
    $metaJson = ($metaRaw | Where-Object { $_ -is [string] }) -join "`n"
} finally {
    Pop-Location
}

$meta = $metaJson | ConvertFrom-Json -Depth 32
$pkgById = @{}
foreach ($pkg in @($meta.packages)) {
    $pkgById[[string]$pkg.id] = $pkg
}
$nodeById = @{}
foreach ($node in @($meta.resolve.nodes)) {
    $nodeById[[string]$node.id] = $node
}

$rootPkg = @($meta.packages | Where-Object { $_.name -eq 'cb_core_ffi' -and $null -eq $_.source }) | Select-Object -First 1
if ($null -eq $rootPkg) {
    throw "Workspace package 'cb_core_ffi' not found in cargo metadata."
}

function Test-IsProcMacro([object]$Pkg) {
    foreach ($t in @($Pkg.targets)) {
        if (@($t.kind) -contains 'proc-macro') { return $true }
    }
    return $false
}

$seen = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
$stack = [System.Collections.Generic.Stack[string]]::new()
$stack.Push([string]$rootPkg.id)
$thirdPartyCrates = [System.Collections.Generic.List[object]]::new()

while ($stack.Count -gt 0) {
    $id = $stack.Pop()
    if (-not $seen.Add($id)) { continue }
    $pkg = $pkgById[$id]
    if ($null -eq $pkg) { continue }
    if (Test-IsProcMacro $pkg) { continue }

    if ($null -ne $pkg.source) {
        $thirdPartyCrates.Add($pkg)
    }

    $node = $nodeById[$id]
    if ($null -eq $node) { continue }
    foreach ($dep in @($node.deps)) {
        $isNormal = $false
        if ($null -eq $dep.dep_kinds -or @($dep.dep_kinds).Count -eq 0) {
            $isNormal = $true
        } else {
            foreach ($dk in @($dep.dep_kinds)) {
                if ($null -eq $dk.kind -or [string]::IsNullOrEmpty([string]$dk.kind)) {
                    $isNormal = $true
                    break
                }
            }
        }
        if ($isNormal) {
            $stack.Push([string]$dep.pkg)
        }
    }
}

$sortedCrates = @($thirdPartyCrates | Sort-Object -CaseSensitive -Culture ([Globalization.CultureInfo]::InvariantCulture) -Property @{ Expression = { $_.name.ToLowerInvariant() } }, @{ Expression = { $_.version } })

# Deduplicate license texts by SHA-256 hash so shared boilerplate appears once.
$licenseTextsByHash = [ordered]@{}
$crateEntries = [System.Collections.Generic.List[object]]::new()

foreach ($pkg in $sortedCrates) {
    $dir = Split-Path -Parent ([string]$pkg.manifest_path)
    $hashes = [System.Collections.Generic.List[string]]::new()
    if (Test-Path -LiteralPath $dir -PathType Container) {
        $files = Get-ChildItem -LiteralPath $dir -File -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -match $licenseFileRegex -and $_.Name -notmatch $notTextRegex } |
            Sort-Object -CaseSensitive -Culture ([Globalization.CultureInfo]::InvariantCulture) -Property Name
        foreach ($f in $files) {
            $txt = Get-NormalizedText $f.FullName
            if ([string]::IsNullOrWhiteSpace($txt)) { continue }
            $h = (Get-Sha256Hex $txt).Substring(0, 12)
            if (-not $licenseTextsByHash.Contains($h)) {
                $licenseTextsByHash[$h] = $txt
            }
            if (-not $hashes.Contains($h)) {
                $hashes.Add($h)
            }
        }
    }
    $crateEntries.Add([pscustomobject]@{
        Name       = [string]$pkg.name
        Version    = [string]$pkg.version
        License    = if ($pkg.license) { [string]$pkg.license } else { 'UNKNOWN' }
        Repository = if ($pkg.repository) { [string]$pkg.repository } else { '' }
        TextIds    = @($hashes)
    })
}

# 2. Collect direct NuGet packages referenced by ClipBridgeShell_CS.csproj.
$shellCsproj = Join-Path $repo 'platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS/ClipBridgeShell_CS.csproj'
[xml]$csprojXml = [IO.File]::ReadAllText($shellCsproj, [Text.Encoding]::UTF8)
$nugetPkgs = [System.Collections.Generic.List[object]]::new()
foreach ($pr in @($csprojXml.SelectNodes('//PackageReference'))) {
    $inc = [string]$pr.GetAttribute('Include')
    $ver = [string]$pr.GetAttribute('Version')
    if (-not [string]::IsNullOrWhiteSpace($inc)) {
        $nugetPkgs.Add([pscustomobject]@{
            Name    = $inc
            Version = $ver
        })
    }
}
$sortedNuget = @($nugetPkgs | Sort-Object -CaseSensitive -Culture ([Globalization.CultureInfo]::InvariantCulture) -Property @{ Expression = { $_.Name.ToLowerInvariant() } }, @{ Expression = { $_.Version } })

# Assign deterministic short labels (L001, L002, ...) sorted by hash.
$sortedHashes = @($licenseTextsByHash.Keys | Sort-Object -CaseSensitive -Culture ([Globalization.CultureInfo]::InvariantCulture))
$labelByHash = @{}
for ($i = 0; $i -lt $sortedHashes.Count; $i++) {
    $labelByHash[$sortedHashes[$i]] = ('L{0:D3}' -f ($i + 1))
}

$sb = [Text.StringBuilder]::new()
$null = $sb.Append("ClipBridge Third-Party Software Notices`n")
$null = $sb.Append("=======================================`n`n")
$null = $sb.Append("This file is generated by scripts/ci/check-notices.ps1 from Cargo.lock`n")
$null = $sb.Append("(runtime dependencies linked into cb_core_ffi for x86_64-pc-windows-msvc)`n")
$null = $sb.Append("and platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS/ClipBridgeShell_CS.csproj.`n")
$null = $sb.Append("Do not edit manually; regenerate with:`n")
$null = $sb.Append("  pwsh -NoProfile -File scripts/ci/check-notices.ps1 -Update`n`n")

$null = $sb.Append("## 1. Windows Shell Direct NuGet Packages ($($sortedNuget.Count))`n`n")
foreach ($n in $sortedNuget) {
    $null = $sb.Append("- $($n.Name) $($n.Version)`n")
}
$null = $sb.Append("`n## 2. Rust Runtime Crates Linked into cb_core_ffi ($($crateEntries.Count))`n`n")
foreach ($c in $crateEntries) {
    $refs = if ($c.TextIds.Count -gt 0) {
        ' [' + ((@($c.TextIds | ForEach-Object { $labelByHash[$_] }) | Sort-Object -CaseSensitive -Culture ([Globalization.CultureInfo]::InvariantCulture)) -join ', ') + ']'
    } else {
        ''
    }
    $repoSuffix = if ($c.Repository) { " ($($c.Repository))" } else { '' }
    $null = $sb.Append("- $($c.Name) $($c.Version) — $($c.License)$refs$repoSuffix`n")
}

$null = $sb.Append("`n## 3. Deduplicated License and Notice Texts ($($sortedHashes.Count))`n")
foreach ($h in $sortedHashes) {
    $label = $labelByHash[$h]
    $null = $sb.Append("`n--------------------------------------------------------------------------------`n")
    $null = $sb.Append("[$label] sha256:$h`n")
    $null = $sb.Append("--------------------------------------------------------------------------------`n")
    $null = $sb.Append($licenseTextsByHash[$h])
    $null = $sb.Append("`n")
}

$generated = $sb.ToString()

if ($Update) {
    [IO.File]::WriteAllText($OutFile, $generated, [Text.UTF8Encoding]::new($false))
    Write-Host ("OK: updated {0} (nuget={1}, crates={2}, licenseTexts={3})" -f $OutFile, $sortedNuget.Count, $crateEntries.Count, $sortedHashes.Count) -ForegroundColor Green
    exit 0
}

if (-not (Test-Path -LiteralPath $OutFile -PathType Leaf)) {
    Write-Host "FAIL: $OutFile is missing. Regenerate with: pwsh -NoProfile -File scripts/ci/check-notices.ps1 -Update" -ForegroundColor Red
    exit 1
}

$existing = [IO.File]::ReadAllText($OutFile, [Text.Encoding]::UTF8) -replace "`r`n?", "`n"
if ($existing -cne $generated) {
    Write-Host "FAIL: $OutFile is out of date. Regenerate with: pwsh -NoProfile -File scripts/ci/check-notices.ps1 -Update" -ForegroundColor Red
    exit 1
}

Write-Host ("OK: THIRD-PARTY-NOTICES.txt is up to date (nuget={0}, crates={1}, licenseTexts={2})" -f $sortedNuget.Count, $crateEntries.Count, $sortedHashes.Count) -ForegroundColor Green
exit 0
