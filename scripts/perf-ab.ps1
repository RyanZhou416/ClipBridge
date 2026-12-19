#Requires -Version 7.0
<#
.SYNOPSIS
    Alternating A/B startup & page-navigation performance comparison for ClipBridge
    (migrated from Argus's scripts/perf-ab.mjs methodology).

.DESCRIPTION
    Runs alternating pairs (AB, BA, AB, ...) of isolated --test-mode instances
    to eliminate thermal/background drift. Measures:
      - startupToReadyMs : process start -> Core Ready + first responsive test pipe
      - pageCycleMs      : full 6-page navigation cycle (Settings -> Home -> History -> Transfers -> Devices -> Logs)
      - privateMiB / handleCount / gdiObjects / userObjects after cycle
    Reports median delta (new/base - 1) and whether every pair moved in the same direction.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Label,
    [Parameter(Mandatory = $true)][string]$BaseExe,
    [Parameter(Mandatory = $true)][string]$NewExe,
    [int]$Pairs = 3,
    [string[]]$BaseEnv = @(),
    [string[]]$NewEnv = @()
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

if ($Label -notmatch '^[a-zA-Z0-9._-]+$') { throw "Invalid label '$Label'." }
if ($Pairs -lt 1 -or $Pairs -gt 20) { throw '--Pairs must be between 1 and 20.' }

$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$basePath = [IO.Path]::GetFullPath($BaseExe)
$newPath = [IO.Path]::GetFullPath($NewExe)
if (-not (Test-Path -LiteralPath $basePath -PathType Leaf)) { throw "BaseExe not found: $basePath" }
if (-not (Test-Path -LiteralPath $newPath -PathType Leaf)) { throw "NewExe not found: $newPath" }

$probeExe = Join-Path $repo 'tools/window-probe/bin/x64/Release/net10.0-windows10.0.26100.0/ClipBridge.WindowProbe.exe'
if (-not (Test-Path -LiteralPath $probeExe -PathType Leaf)) {
    & dotnet build (Join-Path $repo 'tools/window-probe/ClipBridge.WindowProbe.csproj') -c Release -p:Platform=x64 | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'Failed to build ClipBridge.WindowProbe.' }
}

$outDir = Join-Path $repo "dist/perf-ab/$Label"
$null = New-Item -ItemType Directory -Force -Path $outDir

function Send-Pipe([string]$PipeName, [hashtable]$Payload, [int]$TimeoutMs = 10000) {
    $json = $Payload | ConvertTo-Json -Compress -Depth 6
    $raw = & $probeExe pipe --name $PipeName --json $json --timeout-ms "$TimeoutMs" 2>&1
    $line = ($raw | ForEach-Object { [string]$_ } | Where-Object { $_.Trim().StartsWith('{') } | Select-Object -Last 1)
    if ([string]::IsNullOrWhiteSpace($line)) { throw "Pipe call failed: $($raw -join ' ')" }
    return ($line | ConvertFrom-Json -Depth 12)
}

function Measure-SingleRun([string]$Side, [int]$PairIndex, [string]$ExePath, [hashtable]$ExtraEnv) {
    $id = "$Label-$Side-p$PairIndex-" + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $pipe = "ClipBridge.PerfAb.$id"
    $dataRoot = Join-Path ([IO.Path]::GetTempPath()) "ClipBridge-PerfAb-$id"
    $null = New-Item -ItemType Directory -Force -Path $dataRoot

    # Run 100% offscreen inside a hidden desktop via ClipBridge.WindowProbe host
    # so A/B benchmarking never touches the user's screen, taskbar, or focus.
    $psi = [System.Diagnostics.ProcessStartInfo]::new($probeExe)
    $psi.WorkingDirectory = Split-Path -Parent $probeExe
    $psi.UseShellExecute = $false
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    foreach ($a in @(
            'host',
            '--exe', $ExePath,
            '--hidden-desktop',
            '--',
            '--test-mode',
            "--test-id=$id",
            "--data-root=$dataRoot",
            "--test-pipe=$pipe",
            '--theme=Dark',
            '--lang=zh-CN',
            '--width=1280',
            '--height=760'
        )) {
        $psi.ArgumentList.Add($a)
    }
    $psi.Environment['CB_TEST_LOOPBACK_ONLY'] = '1'
    foreach ($k in $ExtraEnv.Keys) { $psi.Environment[[string]$k] = [string]$ExtraEnv[$k] }

    $proc = $null
    try {
        $swStart = [System.Diagnostics.Stopwatch]::StartNew()
        $proc = [System.Diagnostics.Process]::Start($psi)
        $startedLine = $proc.StandardOutput.ReadLine()
        if ([string]::IsNullOrWhiteSpace($startedLine)) { throw "$Side p$PairIndex host failed to start." }
        $deadline = [DateTime]::UtcNow.AddSeconds(30)
        $readyResp = $null
        while ([DateTime]::UtcNow -lt $deadline) {
            if ($proc.HasExited) { throw "$Side p$PairIndex exited early (code=$($proc.ExitCode))" }
            try {
                $r = Send-Pipe -PipeName $pipe -Payload @{ cmd = 'ping' } -TimeoutMs 1500
                if ($r.ok -eq $true -and $r.window.isUnlocked -eq $true) {
                    $readyResp = $r
                    break
                }
            } catch { }
            Start-Sleep -Milliseconds 100
        }
        $swStart.Stop()
        if ($null -eq $readyResp) { throw "$Side p$PairIndex timed out waiting for Core Ready." }

        $swCycle = [System.Diagnostics.Stopwatch]::StartNew()
        $last = $readyResp
        foreach ($page in @('Settings', 'Home', 'History', 'Transfers', 'Devices', 'Logs')) {
            $last = Send-Pipe -PipeName $pipe -Payload @{ cmd = 'navigate'; page = $page }
            if ($last.ok -ne $true) { throw "$Side p$PairIndex navigate($page) failed: $($last.error)" }
        }
        $swCycle.Stop()

        $m = $last.processMetrics
        $sample = [ordered]@{
            side             = $Side
            pair             = $PairIndex
            startupToReadyMs = [math]::Round($swStart.Elapsed.TotalMilliseconds, 1)
            pageCycleMs      = [math]::Round($swCycle.Elapsed.TotalMilliseconds, 1)
            privateMiB       = [math]::Round(([double]$m.privateBytes) / (1024 * 1024), 2)
            workingSetMiB    = [math]::Round(([double]$m.workingSetBytes) / (1024 * 1024), 2)
            handleCount      = [int]$m.handleCount
            gdiObjects       = [int]$m.gdiObjects
            userObjects      = [int]$m.userObjects
        }
        Write-Host ("  pair {0} {1,-4}: startup={2,6} ms  6-page-cycle={3,6} ms  priv={4,6} MiB  handles={5}" -f `
            $PairIndex, $Side, $sample.startupToReadyMs, $sample.pageCycleMs, $sample.privateMiB, $sample.handleCount)
        return $sample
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
}

function Get-Median([double[]]$Values) {
    $sorted = @($Values | Sort-Object)
    $mid = [int][math]::Floor($sorted.Count / 2)
    if (($sorted.Count % 2) -eq 1) { return $sorted[$mid] }
    return ($sorted[$mid - 1] + $sorted[$mid]) / 2.0
}

function ConvertTo-EnvMap([string[]]$Entries) {
    $map = @{}
    foreach ($entry in @($Entries)) {
        if ([string]::IsNullOrWhiteSpace($entry)) { continue }
        $eq = $entry.IndexOf('=')
        if ($eq -le 0) { throw "Invalid env assignment '$entry': expected NAME=VALUE." }
        $map[$entry.Substring(0, $eq)] = $entry.Substring($eq + 1)
    }
    return $map
}

$baseEnvMap = ConvertTo-EnvMap $BaseEnv
$newEnvMap = ConvertTo-EnvMap $NewEnv

Write-Host "==> Alternating A/B perf run '$Label' ($Pairs pair(s))..." -ForegroundColor Cyan
$pairRecords = [System.Collections.Generic.List[object]]::new()
for ($p = 1; $p -le $Pairs; $p++) {
    $order = if (($p % 2) -eq 1) { @('base', 'new') } else { @('new', 'base') }
    $entry = [ordered]@{ pair = $p; order = ($order -join '->') }
    foreach ($side in $order) {
        $exe = if ($side -eq 'base') { $basePath } else { $newPath }
        $envMap = if ($side -eq 'base') { $baseEnvMap } else { $newEnvMap }
        $entry[$side] = Measure-SingleRun -Side $side -PairIndex $p -ExePath $exe -ExtraEnv $envMap
    }
    $pairRecords.Add($entry)
}

$metrics = @('startupToReadyMs', 'pageCycleMs', 'privateMiB', 'handleCount')
$comparison = [ordered]@{}
foreach ($metric in $metrics) {
    $baseVals = @($pairRecords | ForEach-Object { [double]$_.base[$metric] })
    $newVals = @($pairRecords | ForEach-Object { [double]$_.new[$metric] })
    $ratios = @()
    $signs = [System.Collections.Generic.HashSet[int]]::new()
    for ($i = 0; $i -lt $pairRecords.Count; $i++) {
        $b = $baseVals[$i]
        $n = $newVals[$i]
        $r = if ($b -gt 0) { ($n / $b) - 1.0 } else { 0.0 }
        $ratios += $r
        $null = $signs.Add([math]::Sign($n - $b))
    }
    $medBase = [math]::Round((Get-Median $baseVals), 2)
    $medNew = [math]::Round((Get-Median $newVals), 2)
    $medPct = [math]::Round((Get-Median $ratios) * 100.0, 2)
    $consistent = ($signs.Count -eq 1 -and -not $signs.Contains(0))
    $comparison[$metric] = [ordered]@{
        baseMedian          = $medBase
        newMedian           = $medNew
        medianChangePercent = $medPct
        consistentDirection = $consistent
    }
    Write-Host ("  {0,-18} base={1,8}  new={2,8}  delta={3,6}%  consistent={4}" -f `
        $metric, $medBase, $medNew, $medPct, $consistent)
}

$summary = [ordered]@{
    schemaVersion  = 1
    label          = $Label
    baseExe        = $basePath
    newExe         = $newPath
    pairs          = $Pairs
    runs           = @($pairRecords)
    comparison     = $comparison
    generatedAtUtc = [DateTime]::UtcNow.ToString('o')
}
$summaryPath = Join-Path $outDir 'summary.json'
[IO.File]::WriteAllText($summaryPath, ($summary | ConvertTo-Json -Depth 12), [Text.UTF8Encoding]::new($false))
Write-Host "OK: perf-ab summary written to $summaryPath" -ForegroundColor Green
exit 0
