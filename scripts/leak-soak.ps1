#Requires -Version 7.0
<#
.SYNOPSIS
    Reproducible handle / GDI / USER / memory leak soak test for ClipBridge
    (migrated from Argus's scripts/leak-native.mjs discipline).

.DESCRIPTION
    Starts an isolated --test-mode instance, warms up every page once, and then
    executes N churn rounds (6-page navigation + Light/Dark theme switch +
    zh-CN/en-US live language switch + QuickPaste show/hide). Samples process
    PrivateBytes, HandleCount, GDI objects, and USER objects after each round
    and fails if post-warmup growth exceeds strict leak budgets.
#>
[CmdletBinding()]
param(
    [string]$Label = '',
    [string]$Exe = '',
    [int]$Rounds = 3,
    [int]$MaxHandleGrowth = 250,
    [int]$MaxGdiGrowth = 120,
    [int]$MaxUserGrowth = 120,
    [double]$MaxPrivateGrowthMiB = 96.0
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

if ($Rounds -lt 2 -or $Rounds -gt 20) { throw '--Rounds must be between 2 and 20.' }

$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
if ([string]::IsNullOrWhiteSpace($Label)) {
    $Label = 'soak-' + [DateTime]::UtcNow.ToString('yyyyMMdd-HHmmss')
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

$outDir = Join-Path $repo "dist/leak-soak/$Label"
$null = New-Item -ItemType Directory -Force -Path $outDir

function Send-Pipe([string]$PipeName, [hashtable]$Payload, [int]$TimeoutMs = 15000) {
    $json = $Payload | ConvertTo-Json -Compress -Depth 6
    $raw = & $probeExe pipe --name $PipeName --json $json --timeout-ms "$TimeoutMs" 2>&1
    $line = ($raw | ForEach-Object { [string]$_ } | Where-Object { $_.Trim().StartsWith('{') } | Select-Object -Last 1)
    if ([string]::IsNullOrWhiteSpace($line)) { throw "Pipe call failed: $($raw -join ' ')" }
    return ($line | ConvertFrom-Json -Depth 12)
}

function Invoke-ChurnCycle([string]$PipeName) {
    foreach ($page in @('Settings', 'Home', 'History', 'Transfers', 'Devices', 'Logs')) {
        $r = Send-Pipe -PipeName $PipeName -Payload @{ cmd = 'navigate'; page = $page }
        if ($r.ok -ne $true) { throw "navigate($page) failed: $($r.error)" }
    }
    $null = Send-Pipe -PipeName $PipeName -Payload @{ cmd = 'setTheme'; theme = 'Light' }
    $null = Send-Pipe -PipeName $PipeName -Payload @{ cmd = 'setLanguage'; language = 'en-US' }
    $null = Send-Pipe -PipeName $PipeName -Payload @{ cmd = 'showQuickPaste' }
    $null = Send-Pipe -PipeName $PipeName -Payload @{ cmd = 'hideQuickPaste' }
    $null = Send-Pipe -PipeName $PipeName -Payload @{ cmd = 'setTheme'; theme = 'Dark' }
    $null = Send-Pipe -PipeName $PipeName -Payload @{ cmd = 'setLanguage'; language = 'zh-CN' }
    $null = Send-Pipe -PipeName $PipeName -Payload @{ cmd = 'navigate'; page = 'Home' }
    Start-Sleep -Milliseconds 300
    return Send-Pipe -PipeName $PipeName -Payload @{ cmd = 'inspectLayout' }
}

$runId = [guid]::NewGuid().ToString('N').Substring(0, 8)
$pipe = "ClipBridge.LeakSoak.$runId"
$dataRoot = Join-Path ([IO.Path]::GetTempPath()) "ClipBridge-LeakSoak-$runId"
$null = New-Item -ItemType Directory -Force -Path $dataRoot

# Run 100% offscreen inside a hidden desktop via ClipBridge.WindowProbe host.
$psi = [System.Diagnostics.ProcessStartInfo]::new($probeExe)
$psi.WorkingDirectory = Split-Path -Parent $probeExe
$psi.UseShellExecute = $false
$psi.RedirectStandardInput = $true
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
foreach ($a in @('host', '--exe', $Exe, '--hidden-desktop', '--', '--test-mode', "--test-id=soak-$runId", "--data-root=$dataRoot", "--test-pipe=$pipe", '--theme=Dark', '--lang=zh-CN', '--width=1280', '--height=760')) {
    $psi.ArgumentList.Add($a)
}
$psi.Environment['CB_TEST_LOOPBACK_ONLY'] = '1'

$proc = $null
$samples = [System.Collections.Generic.List[object]]::new()
$failures = [System.Collections.Generic.List[string]]::new()

try {
    Write-Host "==> Starting offscreen hidden-desktop leak soak '$Label' ($Rounds post-warmup rounds)..." -ForegroundColor Cyan
    $proc = [System.Diagnostics.Process]::Start($psi)
    $startedLine = $proc.StandardOutput.ReadLine()
    if ([string]::IsNullOrWhiteSpace($startedLine)) { throw 'WindowProbe host failed to start.' }
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    $ready = $false
    while ([DateTime]::UtcNow -lt $deadline) {
        if ($proc.HasExited) { throw "ClipBridgeShell_CS exited early (code=$($proc.ExitCode))." }
        try {
            $p = Send-Pipe -PipeName $pipe -Payload @{ cmd = 'ping' } -TimeoutMs 1500
            if ($p.ok -eq $true -and $p.window.isUnlocked -eq $true) { $ready = $true; break }
        } catch { }
        Start-Sleep -Milliseconds 200
    }
    if (-not $ready) { throw 'Timed out waiting for soak target.' }

    $null = Send-Pipe -PipeName $pipe -Payload @{ cmd = 'seedFixture' }
    $null = Send-Pipe -PipeName $pipe -Payload @{ cmd = 'setLogsEnabled'; enabled = $true }

    # Warmup round initializes caches, WebView2, XAML templates, and QuickPaste window.
    $warm = Invoke-ChurnCycle -PipeName $pipe
    $wm = $warm.processMetrics
    $warmSample = [ordered]@{
        round         = 'warmup'
        privateMiB    = [math]::Round(([double]$wm.privateBytes) / (1024 * 1024), 2)
        workingSetMiB = [math]::Round(([double]$wm.workingSetBytes) / (1024 * 1024), 2)
        handleCount   = [int]$wm.handleCount
        gdiObjects    = [int]$wm.gdiObjects
        userObjects   = [int]$wm.userObjects
    }
    $samples.Add($warmSample)
    Write-Host ("  warmup : priv={0,6} MiB  handles={1,5}  gdi={2,4}  user={3,4}" -f `
        $warmSample.privateMiB, $warmSample.handleCount, $warmSample.gdiObjects, $warmSample.userObjects)

    for ($r = 1; $r -le $Rounds; $r++) {
        $snap = Invoke-ChurnCycle -PipeName $pipe
        $m = $snap.processMetrics
        $row = [ordered]@{
            round         = "round-$r"
            privateMiB    = [math]::Round(([double]$m.privateBytes) / (1024 * 1024), 2)
            workingSetMiB = [math]::Round(([double]$m.workingSetBytes) / (1024 * 1024), 2)
            handleCount   = [int]$m.handleCount
            gdiObjects    = [int]$m.gdiObjects
            userObjects   = [int]$m.userObjects
            coreSubsystems = if ($null -ne $snap.PSObject.Properties['coreDiagnostics'] -and $snap.coreDiagnostics.available -eq $true) { @($snap.coreDiagnostics.subsystems) } else { @() }
        }
        $samples.Add($row)
        Write-Host ("  round {0}: priv={1,6} MiB  handles={2,5}  gdi={3,4}  user={4,4}" -f `
            $r, $row.privateMiB, $row.handleCount, $row.gdiObjects, $row.userObjects)
    }

    $last = $samples[$samples.Count - 1]
    $dPriv = [math]::Round($last.privateMiB - $warmSample.privateMiB, 2)
    $dHandles = $last.handleCount - $warmSample.handleCount
    $dGdi = $last.gdiObjects - $warmSample.gdiObjects
    $dUser = $last.userObjects - $warmSample.userObjects

    if ($dPriv -gt $MaxPrivateGrowthMiB) { $failures.Add("PrivateBytes grew +${dPriv} MiB after warmup (budget <= ${MaxPrivateGrowthMiB} MiB)") }
    if ($dHandles -gt $MaxHandleGrowth) { $failures.Add("HandleCount grew +$dHandles after warmup (budget <= $MaxHandleGrowth)") }
    if ($dGdi -gt $MaxGdiGrowth) { $failures.Add("GDI objects grew +$dGdi after warmup (budget <= $MaxGdiGrowth)") }
    if ($dUser -gt $MaxUserGrowth) { $failures.Add("USER objects grew +$dUser after warmup (budget <= $MaxUserGrowth)") }

    $summary = [ordered]@{
        schemaVersion  = 1
        label          = $Label
        exe            = $Exe
        rounds         = $Rounds
        status         = if ($failures.Count -eq 0) { 'passed' } else { 'failed' }
        deltas         = [ordered]@{
            privateMiB  = $dPriv
            handleCount = $dHandles
            gdiObjects  = $dGdi
            userObjects = $dUser
        }
        budgets        = [ordered]@{
            maxPrivateGrowthMiB = $MaxPrivateGrowthMiB
            maxHandleGrowth     = $MaxHandleGrowth
            maxGdiGrowth        = $MaxGdiGrowth
            maxUserGrowth       = $MaxUserGrowth
        }
        failures       = @($failures)
        samples        = @($samples)
        generatedAtUtc = [DateTime]::UtcNow.ToString('o')
    }
    $summaryPath = Join-Path $outDir 'soak-summary.json'
    [IO.File]::WriteAllText($summaryPath, ($summary | ConvertTo-Json -Depth 10), [Text.UTF8Encoding]::new($false))
    Write-Host ("Soak result: status={0} dPriv={1} MiB dHandles={2} dGdi={3} dUser={4}" -f `
        $summary.status, $dPriv, $dHandles, $dGdi, $dUser) -ForegroundColor $(if ($failures.Count -eq 0) { 'Green' } else { 'Red' })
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
