#Requires -Version 7.0
<#
.SYNOPSIS
    Changed-file minimal verification router for ClipBridge
    (migrated from Argus's scripts/verify.mjs + scripts/lib/verify.mjs).

.DESCRIPTION
    Inspects the provided -Files (or uncommitted git changes if omitted) and maps
    them to the smallest required verification set from the AGENTS.md
    Change-to-Evidence matrix. Runs UI verification 100% offscreen inside a
    hidden desktop by default (pass -VisibleWgc only when checking live wallpaper
    Mica sampling).
#>
[CmdletBinding()]
param(
    [string[]]$Files = @(),
    [switch]$DryRun,
    [switch]$AsJson,
    [switch]$VisibleWgc,
    [switch]$SkipUi
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))

function Normalize-RelPath([string]$Path) {
    $p = $Path.Trim().Replace('\', '/')
    while ($p.StartsWith('./')) { $p = $p.Substring(2) }
    return $p
}

if ($Files.Count -eq 0) {
    Push-Location $repo
    try {
        $statusLines = @(& git status --porcelain)
        $detected = [System.Collections.Generic.List[string]]::new()
        foreach ($line in $statusLines) {
            if ([string]::IsNullOrWhiteSpace($line) -or $line.Length -lt 4) { continue }
            $rel = $line.Substring(3).Trim()
            if ($rel -match ' -> (.+)$') { $rel = $Matches[1] }
            $rel = Normalize-RelPath ($rel.Trim('"'))
            if ($rel -match 'DragPerfProbe\.cs$') { continue }
            if (-not $detected.Contains($rel)) { $detected.Add($rel) }
        }
        $Files = @($detected)
    } finally {
        Pop-Location
    }
} else {
    $Files = @($Files | ForEach-Object { Normalize-RelPath $_ } | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
}

$needConfigQuick = $false
$needConfigFull = $false
$needPlanTests = $false
$needPackagingTests = $false
$needReleaseTests = $false
$needRust = $false
$needNotices = $false
$needI18n = $false
$needWindowsCi = $false
$needCoreAot = $false
$uiSuite = '' # '' | 'smoke' | 'full'

foreach ($f in $Files) {
    if ($f -match '^(docs/|[^/]+\.md$|(?:crates|platforms/windows|scripts|tools/window-probe)/AGENTS\.md$)') {
        $needConfigQuick = $true
    }
    if ($f -match '^(?:\.github/workflows/|scripts/ci/|scripts/[^/]+\.ps1$)') {
        $needConfigFull = $true
    }
    if ($f -match '^(?:scripts/ci/(?:plan\.psm1|get-plan\.ps1|assert-result\.ps1|check-config\.ps1|test-plan\.ps1)|\.github/workflows/)') {
        $needPlanTests = $true
    }
    if ($f -match '^(?:scripts/ci/(?:ClipBridge\.Packaging\.psm1|test-packaging\.ps1)|scripts/build-windows-|platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS\.(?:Installer|Bundle)/)') {
        $needPackagingTests = $true
    }
    if ($f -match '^(?:\.github/workflows/(?:release|nightly)-windows\.yml$|scripts/release/|scripts/ci/test-release-)') {
        $needReleaseTests = $true
    }
    if ($f -match '^(?:crates/|Cargo\.toml$|Cargo\.lock$|rustfmt\.toml$|deny\.toml$|scripts/verify-ffi-surface\.ps1$)') {
        $needRust = $true
    }
    if ($f -match '^(?:Cargo\.toml$|Cargo\.lock$|THIRD-PARTY-NOTICES\.txt$|scripts/ci/check-notices\.ps1$|platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS/ClipBridgeShell_CS\.csproj$)') {
        $needNotices = $true
    }
    if ($f -match '^(?:crates/cb_core_ffi/|scripts/generate-bindings\.ps1$)') {
        $needWindowsCi = $true
    }
    if ($f -match '^platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS\.Core/') {
        $needWindowsCi = $true
        $needCoreAot = $true
    }
    if ($f -match '^platforms/windows/ClipBridgeShell_CS/(?:ClipBridgeShell_CS|ClipBridgeShell_CS\.Tests\.MSTest)/') {
        $needWindowsCi = $true
    }
    if ($f -match '^(?:platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS/(?:Strings/|Views/|Themes/|Styles/|MainWindow\.|App\.xaml)|scripts/ci/check-i18n\.ps1$)') {
        $needI18n = $true
    }
    if ($f -match '^(?:platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS/(?:Strings/|Views/|Themes/|Styles/|Controls/|MainWindow\.|App\.xaml|Services/Test)|tools/window-probe/|scripts/ui-verify\.ps1$)') {
        if ($f -match '(?:MainWindow\.|App\.xaml|Strings/|Styles/|Themes/|Controls/|SettingsPage|HomePage|HistoryPage|DevicesPage|tools/window-probe/|scripts/ui-verify\.ps1$)') {
            $uiSuite = 'full'
        } elseif ($uiSuite -ne 'full') {
            $uiSuite = 'smoke'
        }
    }
}

$steps = [System.Collections.Generic.List[object]]::new()
function Add-Step([string]$Id, [string]$Command) {
    $steps.Add([ordered]@{ id = $Id; command = $Command })
}

if ($needConfigFull) {
    Add-Step 'ci-config-full' 'pwsh -NoProfile -File scripts/ci/check-config.ps1 -Scope full -AllowMissingActionlint'
} elseif ($needConfigQuick) {
    Add-Step 'ci-config' 'pwsh -NoProfile -File scripts/ci/check-config.ps1 -AllowMissingActionlint'
}
if ($needPlanTests) { Add-Step 'test-plan' 'pwsh -NoProfile -File scripts/ci/test-plan.ps1' }
if ($needPackagingTests) { Add-Step 'test-packaging' 'pwsh -NoProfile -File scripts/ci/test-packaging.ps1' }
if ($needReleaseTests) { Add-Step 'test-release-workflow' 'pwsh -NoProfile -File scripts/ci/test-release-workflow.ps1' }
if ($needRust) {
    Add-Step 'arch-gates' 'pwsh -NoProfile -File scripts/ci/arch-gates.ps1'
    Add-Step 'cargo-fmt' 'cargo fmt --all -- --check'
    Add-Step 'cargo-clippy' 'cargo clippy --workspace --all-targets -- -D warnings'
    Add-Step 'cargo-test' 'cargo test --workspace'
    Add-Step 'verify-ffi-surface' 'pwsh -NoProfile -File scripts/verify-ffi-surface.ps1'
}
if ($needNotices) { Add-Step 'check-notices' 'pwsh -NoProfile -File scripts/ci/check-notices.ps1' }
if ($needI18n -and -not $needWindowsCi) { Add-Step 'check-i18n' 'pwsh -NoProfile -File scripts/ci/check-i18n.ps1' }
if ($needWindowsCi) { Add-Step 'windows-ci' 'pwsh -NoProfile -File scripts/ci/windows.ps1 -OutDir dist/ci/windows -CheckBindings' }
if ($needCoreAot) {
    Add-Step 'core-aot-trim' 'dotnet build platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS.Core/ClipBridgeShell_CS.Core.csproj --no-restore -c Release -p:Platform=x64 -p:EnableAotAnalyzer=true -p:EnableTrimAnalyzer=true'
}
if (-not $SkipUi -and -not [string]::IsNullOrWhiteSpace($uiSuite)) {
    $wgcFlag = if ($VisibleWgc) { ' -VisibleWgc' } else { '' }
    Add-Step "ui-verify-$uiSuite" "pwsh -NoProfile -File scripts/ui-verify.ps1 -Suite $uiSuite -Label verify-$uiSuite$wgcFlag"
}

$planObj = [ordered]@{
    schemaVersion = 1
    files         = @($Files)
    stepCount     = $steps.Count
    steps         = @($steps)
}

if ($AsJson) {
    $planObj | ConvertTo-Json -Depth 8
    if ($DryRun) { exit 0 }
}

if ($DryRun) {
    Write-Host ("Verify plan ({0} file(s) -> {1} step(s)):" -f $Files.Count, $steps.Count) -ForegroundColor Cyan
    foreach ($s in $steps) {
        Write-Host ("  [{0}] {1}" -f $s.id, $s.command)
    }
    exit 0
}

if ($steps.Count -eq 0) {
    Write-Host 'OK: no verification steps required for the specified files.' -ForegroundColor Green
    exit 0
}

Push-Location $repo
try {
    foreach ($s in $steps) {
        Write-Host "`n==> [$($s.id)] $($s.command)" -ForegroundColor Cyan
        & pwsh -NoProfile -Command $s.command
        if ($LASTEXITCODE -ne 0) {
            Write-Host "FAIL: step '$($s.id)' exited with code $LASTEXITCODE" -ForegroundColor Red
            exit $LASTEXITCODE
        }
    }
} finally {
    Pop-Location
}

Write-Host "`nOK: all $($steps.Count) verification step(s) passed." -ForegroundColor Green
exit 0
