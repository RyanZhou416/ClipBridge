#Requires -Version 7.0
<#
.SYNOPSIS
    Compares two ui-verify screenshot directories pixel-by-pixel (migrated from Argus compare-shots.mjs).
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$BaseDir,
    [Parameter(Mandatory = $true)][string]$NewDir,
    [string]$OutDir = '',
    [int]$Tolerance = 2,
    [double]$MaxChangedPercent = 100.0
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$probeExe = Join-Path $repo 'tools/window-probe/bin/x64/Release/net10.0-windows10.0.26100.0/ClipBridge.WindowProbe.exe'
if (-not (Test-Path -LiteralPath $probeExe -PathType Leaf)) {
    & dotnet build (Join-Path $repo 'tools/window-probe/ClipBridge.WindowProbe.csproj') -c Release -p:Platform=x64 | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'Failed to build ClipBridge.WindowProbe.' }
}

$baseShots = if (Test-Path -LiteralPath (Join-Path $BaseDir 'shots')) { Join-Path $BaseDir 'shots' } else { $BaseDir }
$newShots = if (Test-Path -LiteralPath (Join-Path $NewDir 'shots')) { Join-Path $NewDir 'shots' } else { $NewDir }

$baseFiles = @(Get-ChildItem -LiteralPath $baseShots -Filter '*.png' -File | Sort-Object Name)
if ($baseFiles.Count -eq 0) { throw "No PNG files found in '$baseShots'." }

$results = [System.Collections.Generic.List[object]]::new()
$exceeded = 0

foreach ($file in $baseFiles) {
    $candidate = Join-Path $newShots $file.Name
    if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) {
        Write-Host "MISSING in new: $($file.Name)" -ForegroundColor Yellow
        $exceeded++
        continue
    }

    $argsList = @('diff', '--base', $file.FullName, '--new', $candidate, '--tolerance', "$Tolerance")
    if (-not [string]::IsNullOrWhiteSpace($OutDir)) {
        $null = New-Item -ItemType Directory -Force -Path $OutDir
        $argsList += @('--out-diff', (Join-Path $OutDir $file.Name))
    }

    $raw = & $probeExe @argsList
    $json = ($raw | Where-Object { $_.Trim().StartsWith('{') } | Select-Object -Last 1) | ConvertFrom-Json -Depth 8
    $results.Add([ordered]@{ name = $file.Name; diff = $json })
    if (-not $json.ok) {
        Write-Host ("FAIL {0}: {1}" -f $file.Name, $json.error) -ForegroundColor Red
        $exceeded++
    } else {
        $flag = if ([double]$json.changedPercent -gt $MaxChangedPercent) { 'EXCEEDED' } else { 'OK' }
        if ($flag -eq 'EXCEEDED') { $exceeded++ }
        Write-Host ("{0,-8} {1,-30} changed={2,7}%  maxDelta={3,3}  meanDelta={4}" -f `
            $flag, $file.Name, $json.changedPercent, $json.maxChannelDelta, $json.meanDelta)
    }
}

if (-not [string]::IsNullOrWhiteSpace($OutDir)) {
    [IO.File]::WriteAllText(
        (Join-Path $OutDir 'compare-summary.json'),
        ($results | ConvertTo-Json -Depth 10),
        [Text.UTF8Encoding]::new($false))
}

if ($exceeded -gt 0) { exit 1 }
exit 0
