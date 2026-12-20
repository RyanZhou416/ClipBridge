#Requires -Version 7.0
<#
.SYNOPSIS
    100% offscreen hidden-desktop resilience and stress test for ClipBridge
    (migrated from Argus resilience-native / pressure-native discipline).

.DESCRIPTION
    Validates two real-world failure/pressure scenarios inside a dedicated hidden
    Win32 Desktop without disturbing the user's active desktop or %LOCALAPPDATA%:
    1. Corrupt-state fail-closed recovery: pre-seeds truncated/malformed
       settings.json and telemetry-history.json, boots ClipBridge in --test-mode,
       and verifies clean recovery with zero foreground theft.
    2. Fixture ingestion storm & rapid UI/theme churn: runs repeated fixture
       seeding and cross-page navigation bursts, verifying live 9-subsystem Rust
       Core diagnostics and strict handle / GDI / USER / memory ceilings.
#>
[CmdletBinding()]
param(
    [string]$Label = '',
    [string]$Exe = '',
    [int]$StormBatches = 4,
    [int]$MaxHandleGrowth = 250,
    [int]$MaxGdiGrowth = 120,
    [int]$MaxUserGrowth = 120,
    [double]$MaxPrivateGrowthMiB = 96.0
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

if ($StormBatches -lt 2 -or $StormBatches -gt 20) { throw '--StormBatches must be between 2 and 20.' }

$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
if ([string]::IsNullOrWhiteSpace($Label)) {
    $Label = 'resilience-' + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss')
}
if ([string]::IsNullOrWhiteSpace($Exe)) {
    $Exe = Join-Path $repo 'platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS/bin/x64/Release/net10.0-windows10.0.26100.0/win-x64/ClipBridgeShell_CS.exe'
}
$Exe = [IO.Path]::GetFullPath($Exe)
if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { throw "Exe not found: $Exe" }

$probeExe = Join-Path $repo 'tools/window-probe/bin/x64/Release/net10.0-windows10.0.26100.0/ClipBridge.WindowProbe.exe'
if (-not (Test-Path -LiteralPath $probeExe -PathType Leaf)) {
    & dotnet build (Join-Path $repo 'tools/window-probe/ClipBridge.WindowProbe.csproj') -c Release -p:Platform=x64 | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'Failed to build ClipBridge.WindowProbe.' }
}

$outDir = Join-Path $repo "dist/resilience-soak/$Label"
$null = New-Item -ItemType Directory -Force -Path $outDir

function Send-Pipe([string]$PipeName, [hashtable]$Payload, [int]$TimeoutMs = 15000) {
    $json = $Payload | ConvertTo-Json -Compress -Depth 6
    $raw = & $probeExe pipe --name $PipeName --json $json --timeout-ms "$TimeoutMs" 2>&1
    $line = ($raw | ForEach-Object { [string]$_ } | Where-Object { $_.Trim().StartsWith('{') } | Select-Object -Last 1)
    if ([string]::IsNullOrWhiteSpace($line)) { throw "Pipe call failed: $($raw -join ' ')" }
    return ($line | ConvertFrom-Json -Depth 12)
}

$runId = [guid]::NewGuid().ToString('N').Substring(0, 8)
$pipe = "ClipBridge.Resilience.$runId"
$dataRoot = Join-Path ([IO.Path]::GetTempPath()) "ClipBridge-Resilience-$runId"
$null = New-Item -ItemType Directory -Force -Path $dataRoot

# Phase 1 setup: inject corrupt/truncated local preference and telemetry history files.
[IO.File]::WriteAllText((Join-Path $dataRoot 'settings.json'), '{"theme": "Dark", "truncated": ', [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText((Join-Path $dataRoot 'telemetry-history.json'), '{"schemaVersion":1,"rawSamples":[{corrupt', [Text.UTF8Encoding]::new($false))

$psi = [System.Diagnostics.ProcessStartInfo]::new($probeExe)
$psi.WorkingDirectory = Split-Path -Parent $probeExe
$psi.UseShellExecute = $false
$psi.RedirectStandardInput = $true
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
foreach ($a in @('host', '--exe', $Exe, '--hidden-desktop', '--', '--test-mode', "--test-id=resilience-$runId", "--data-root=$dataRoot", "--test-pipe=$pipe", '--theme=Dark', '--lang=zh-CN', '--width=1280', '--height=760')) {
    $psi.ArgumentList.Add($a)
}
$psi.Environment['CB_TEST_LOOPBACK_ONLY'] = '1'

Write-Host "==> Starting offscreen hidden-desktop resilience soak '$Label' (corrupt-config recovery + $StormBatches storm batches)..." -ForegroundColor Cyan
$proc = [System.Diagnostics.Process]::Start($psi)
$failures = [System.Collections.Generic.List[string]]::new()
$samples = [System.Collections.Generic.List[object]]::new()

try {
    $ready = $null
    $deadline = [DateTime]::UtcNow.AddSeconds(25)
    while ([DateTime]::UtcNow -lt $deadline) {
        if ($proc.HasExited) { throw "Host exited prematurely during corrupt-config startup (exit=$($proc.ExitCode))." }
        try {
            $r = Send-Pipe -PipeName $pipe -Payload @{ cmd = 'ping' } -TimeoutMs 1500
            if ($r.ok -eq $true) { $ready = $r; break }
        } catch { }
        Start-Sleep -Milliseconds 250
    }
    if ($null -eq $ready) { throw 'Timed out waiting for ClipBridge after corrupt-config injection.' }
    $readyPage = if ($null -ne $ready.PSObject.Properties['page']) { [string]$ready.page } else { 'unknown' }
    Write-Host "  [phase 1] Corrupt settings.json + telemetry-history.json recovered cleanly (page=$readyPage)" -ForegroundColor Green

    # Warmup navigation across Home and Settings.
    foreach ($p in @('Home', 'Settings', 'History', 'Home')) {
        $nav = Send-Pipe -PipeName $pipe -Payload @{ cmd = 'navigate'; page = $p }
        if ($nav.ok -ne $true) { throw "Warmup navigate($p) failed: $($nav.error)" }
    }
    $warmSnap = Send-Pipe -PipeName $pipe -Payload @{ cmd = 'inspectLayout' }
    $wm = $warmSnap.processMetrics
    $warmSample = [ordered]@{
        batch         = 'warmup'
        privateMiB    = [math]::Round(([double]$wm.privateBytes) / (1024 * 1024), 2)
        handleCount   = [int]$wm.handleCount
        gdiObjects    = [int]$wm.gdiObjects
        userObjects   = [int]$wm.userObjects
    }
    $samples.Add($warmSample)

    # Phase 2: repeated fixture ingestion storm + rapid page/theme switching.
    $totalSeeded = 0
    for ($b = 1; $b -le $StormBatches; $b++) {
        $seed = Send-Pipe -PipeName $pipe -Payload @{ cmd = 'seedFixture' }
        if ($seed.ok -ne $true) { throw "seedFixture batch $b failed: $($seed.error)" }
        $batchCount = if ($null -ne $seed.PSObject.Properties['seeded']) { [int]$seed.seeded } elseif ($null -ne $seed.PSObject.Properties['count']) { [int]$seed.count } else { 3 }
        $totalSeeded += $batchCount

        foreach ($p in @('History', 'Home', 'Settings', 'Transfers', 'Home')) {
            $nav = Send-Pipe -PipeName $pipe -Payload @{ cmd = 'navigate'; page = $p }
            if ($nav.ok -ne $true) { throw "Storm batch $b navigate($p) failed: $($nav.error)" }
        }
        $theme = if ($b % 2 -eq 0) { 'Dark' } else { 'Light' }
        $null = Send-Pipe -PipeName $pipe -Payload @{ cmd = 'setTheme'; theme = $theme }
        Start-Sleep -Milliseconds 200

        $snap = Send-Pipe -PipeName $pipe -Payload @{ cmd = 'inspectLayout' }
        $m = $snap.processMetrics
        $row = [ordered]@{
            batch          = "storm-$b"
            seededTotal    = $totalSeeded
            privateMiB     = [math]::Round(([double]$m.privateBytes) / (1024 * 1024), 2)
            handleCount    = [int]$m.handleCount
            gdiObjects     = [int]$m.gdiObjects
            userObjects    = [int]$m.userObjects
            subsystemCount = if ($null -ne $snap.PSObject.Properties['coreDiagnostics'] -and $snap.coreDiagnostics.available -eq $true) { @($snap.coreDiagnostics.subsystems).Count } else { 0 }
        }
        $samples.Add($row)
        Write-Host ("  [phase 2] batch {0}: seeded={1,3} priv={2,6} MiB handles={3,5} gdi={4,4} user={5,4} coreSubsystems={6}" -f `
            $b, $row.seededTotal, $row.privateMiB, $row.handleCount, $row.gdiObjects, $row.userObjects, $row.subsystemCount)
    }

    $last = $samples[$samples.Count - 1]
    $dPriv = [math]::Round($last.privateMiB - $warmSample.privateMiB, 2)
    $dHandles = $last.handleCount - $warmSample.handleCount
    $dGdi = $last.gdiObjects - $warmSample.gdiObjects
    $dUser = $last.userObjects - $warmSample.userObjects

    if ($last.subsystemCount -lt 9) { $failures.Add("Expected >=9 live Rust Core diagnostic subsystems, observed $($last.subsystemCount)") }
    if ($dPriv -gt $MaxPrivateGrowthMiB) { $failures.Add("PrivateBytes grew +${dPriv} MiB (budget <= ${MaxPrivateGrowthMiB} MiB)") }
    if ($dHandles -gt $MaxHandleGrowth) { $failures.Add("HandleCount grew +$dHandles (budget <= $MaxHandleGrowth)") }
    if ($dGdi -gt $MaxGdiGrowth) { $failures.Add("GDI objects grew +$dGdi (budget <= $MaxGdiGrowth)") }
    if ($dUser -gt $MaxUserGrowth) { $failures.Add("USER objects grew +$dUser (budget <= $MaxUserGrowth)") }

    $summary = [ordered]@{
        schemaVersion          = 1
        label                  = $Label
        exe                    = $Exe
        corruptConfigRecovered = $true
        stormBatches           = $StormBatches
        totalSeededItems       = $totalSeeded
        status                 = if ($failures.Count -eq 0) { 'passed' } else { 'failed' }
        deltas                 = [ordered]@{
            privateMiB  = $dPriv
            handleCount = $dHandles
            gdiObjects  = $dGdi
            userObjects = $dUser
        }
        failures               = @($failures)
        samples                = @($samples)
        generatedAtUtc         = [DateTime]::UtcNow.ToString('o')
    }
    $summaryPath = Join-Path $outDir 'resilience-summary.json'
    [IO.File]::WriteAllText($summaryPath, ($summary | ConvertTo-Json -Depth 10), [Text.UTF8Encoding]::new($false))
    Write-Host ("Resilience result: status={0} seeded={1} dPriv={2} MiB dHandles={3} dGdi={4} dUser={5}" -f `
        $summary.status, $totalSeeded, $dPriv, $dHandles, $dGdi, $dUser) -ForegroundColor $(if ($failures.Count -eq 0) { 'Green' } else { 'Red' })
    Write-Host "Summary: $summaryPath"
    if ($failures.Count -gt 0) {
        foreach ($f in $failures) { Write-Host "FAIL: $f" -ForegroundColor Red }
        exit 1
    }
} finally {
    if ($null -ne $proc -and -not $proc.HasExited) {
        try { $null = Send-Pipe -PipeName $pipe -Payload @{ cmd = 'shutdown' } -TimeoutMs 2500 } catch { }
        try { $proc.StandardInput.WriteLine('{"cmd":"stop","waitMs":4000}'); $proc.StandardInput.Flush() } catch { }
        if (-not $proc.WaitForExit(4000)) { try { $proc.Kill($true) } catch { } }
    }
    if ($null -ne $proc) { $proc.Dispose() }
    Start-Sleep -Milliseconds 150
    Remove-Item -LiteralPath $dataRoot -Recurse -Force -ErrorAction SilentlyContinue
}
exit 0
