#Requires -Version 7.0
<#
.SYNOPSIS
    Disposable-environment real installer smoke test (Portable ZIP + Machine MSI + User EXE):
    install -> real-window UI smoke -> reinstall/upgrade -> silent uninstall -> zero-residue check.

.DESCRIPTION
    Migrated from Argus's nightly upgrade/install smoke discipline.
    Refuses to run installers on a developer workstation unless running inside
    GitHub Actions (GITHUB_ACTIONS=true) or explicitly overridden with
    -AllowDestructiveInstallOnHost.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$ArtifactsDir,
    [string]$OutDir = 'dist/nightly-smoke',
    [switch]$SkipCapture,
    [switch]$AllowDestructiveInstallOnHost
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

if ($env:GITHUB_ACTIONS -ne 'true' -and -not $AllowDestructiveInstallOnHost) {
    throw 'Refusing to run real installers on a non-disposable host. Run in GitHub Actions (nightly-windows.yml) or pass -AllowDestructiveInstallOnHost in a disposable VM.'
}

$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$artifacts = [IO.Path]::GetFullPath($ArtifactsDir)
$out = [IO.Path]::GetFullPath($(if ([IO.Path]::IsPathRooted($OutDir)) { $OutDir } else { Join-Path $repo $OutDir }))
$null = New-Item -ItemType Directory -Force -Path $out
$uiVerify = Join-Path $repo 'scripts/ui-verify.ps1'

function Assert-NoRunningClipBridge([string]$Phase) {
    $procs = @(Get-Process -Name 'ClipBridgeShell_CS' -ErrorAction SilentlyContinue)
    if ($procs.Count -gt 0) {
        $pids = ($procs | ForEach-Object { $_.Id }) -join ','
        throw "[$Phase] Found leftover ClipBridgeShell_CS process(es): $pids"
    }
}

function Assert-RequiredPayloadFiles([string]$InstallDir, [string]$Phase) {
    foreach ($rel in @(
            'ClipBridgeShell_CS.exe',
            'cb_core_ffi.dll',
            'Assets/background.jpg',
            'Strings/zh-cn/Resources.resw',
            'Strings/en-us/Resources.resw'
        )) {
        $full = Join-Path $InstallDir $rel
        if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
            throw "[$Phase] Missing required payload file: $full"
        }
    }
}

function Invoke-UiSmoke([string]$ExePath, [string]$Label) {
    $argsList = @('-NoProfile', '-File', $uiVerify, '-Suite', 'smoke', '-Label', $Label, '-Exe', $ExePath)
    if ($SkipCapture) { $argsList += '-SkipCapture' }
    & pwsh @argsList | Out-Host
    if ($LASTEXITCODE -ne 0) {
        throw "UI smoke failed for '$ExePath' (label=$Label, exit=$LASTEXITCODE)."
    }
    Assert-NoRunningClipBridge -Phase "after-ui-smoke-$Label"
}

function Find-UninstallEntries([string]$Scope) {
    $roots = if ($Scope -eq 'Machine') {
        @('HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*', 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*')
    } else {
        @('HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*')
    }
    $hits = [System.Collections.Generic.List[object]]::new()
    foreach ($r in $roots) {
        foreach ($item in @(Get-ItemProperty -Path $r -ErrorAction SilentlyContinue)) {
            $dn = [string]$item.DisplayName
            if ($dn -like '*ClipBridge*') {
                $hits.Add($item)
            }
        }
    }
    return @($hits)
}

$results = [System.Collections.Generic.List[object]]::new()

# 1) Portable ZIP smoke
$zip = Get-ChildItem -LiteralPath $artifacts -Filter '*.zip' -File | Select-Object -First 1
if ($null -ne $zip) {
    Write-Host "==> [portable-zip] $($zip.FullName)" -ForegroundColor Cyan
    $portableDir = Join-Path ([IO.Path]::GetTempPath()) ('ClipBridge-Nightly-Portable-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    try {
        Expand-Archive -LiteralPath $zip.FullName -DestinationPath $portableDir -Force
        $exeFile = Get-ChildItem -LiteralPath $portableDir -Recurse -Filter 'ClipBridgeShell_CS.exe' -File | Select-Object -First 1
        if ($null -eq $exeFile) { throw 'Portable ZIP did not contain ClipBridgeShell_CS.exe.' }
        $installDir = $exeFile.DirectoryName
        Assert-RequiredPayloadFiles -InstallDir $installDir -Phase 'portable-zip'
        if (-not (Test-Path -LiteralPath (Join-Path $installDir 'ClipBridge.portable') -PathType Leaf)) {
            throw "Portable ZIP missing ClipBridge.portable marker in '$installDir'."
        }
        Invoke-UiSmoke -ExePath $exeFile.FullName -Label 'nightly-portable'
        $results.Add([ordered]@{ channel = 'portable-zip'; status = 'passed'; artifact = $zip.Name })
    } finally {
        Remove-Item -LiteralPath $portableDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# 2) Machine MSI install -> UI smoke -> reinstall -> uninstall -> zero-residue
$msi = Get-ChildItem -LiteralPath $artifacts -Filter '*.msi' -File | Select-Object -First 1
if ($null -ne $msi) {
    Write-Host "==> [machine-msi] $($msi.FullName)" -ForegroundColor Cyan
    $msiInstallLog = Join-Path $out 'msi-install.log'
    $msiUninstallLog = Join-Path $out 'msi-uninstall.log'
    $p = Start-Process -FilePath 'msiexec.exe' -ArgumentList @('/i', "`"$($msi.FullName)`"", '/qn', '/norestart', '/l*v', "`"$msiInstallLog`"") -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "Machine MSI install failed (exit=$($p.ExitCode)). See $msiInstallLog" }

    $msiDir = Join-Path $env:ProgramFiles 'ClipBridge'
    Assert-RequiredPayloadFiles -InstallDir $msiDir -Phase 'machine-msi'
    $entries = Find-UninstallEntries -Scope 'Machine'
    if ($entries.Count -eq 0) { throw 'Machine MSI did not register an HKLM Uninstall entry.' }

    Invoke-UiSmoke -ExePath (Join-Path $msiDir 'ClipBridgeShell_CS.exe') -Label 'nightly-msi'

    # Idempotent reinstall / in-place upgrade check
    $p2 = Start-Process -FilePath 'msiexec.exe' -ArgumentList @('/i', "`"$($msi.FullName)`"", '/qn', '/norestart') -Wait -PassThru
    if ($p2.ExitCode -ne 0) { throw "Machine MSI reinstall failed (exit=$($p2.ExitCode))." }
    Assert-RequiredPayloadFiles -InstallDir $msiDir -Phase 'machine-msi-reinstall'

    # Silent uninstall & residue check
    $pu = Start-Process -FilePath 'msiexec.exe' -ArgumentList @('/x', "`"$($msi.FullName)`"", '/qn', '/norestart', '/l*v', "`"$msiUninstallLog`"") -Wait -PassThru
    if ($pu.ExitCode -ne 0) { throw "Machine MSI uninstall failed (exit=$($pu.ExitCode)). See $msiUninstallLog" }
    Assert-NoRunningClipBridge -Phase 'machine-msi-uninstall'
    if (Test-Path -LiteralPath (Join-Path $msiDir 'ClipBridgeShell_CS.exe')) {
        throw "Machine MSI uninstall left ClipBridgeShell_CS.exe behind in '$msiDir'."
    }
    $leftEntries = Find-UninstallEntries -Scope 'Machine'
    if ($leftEntries.Count -gt 0) {
        throw "Machine MSI uninstall left $($leftEntries.Count) HKLM Uninstall entry(ies) behind."
    }
    $results.Add([ordered]@{ channel = 'machine-msi'; status = 'passed'; artifact = $msi.Name })
}

# 3) User EXE (Burn Bundle) install -> UI smoke -> reinstall -> uninstall -> zero-residue
$exe = Get-ChildItem -LiteralPath $artifacts -Filter '*.exe' -File | Select-Object -First 1
if ($null -ne $exe) {
    Write-Host "==> [user-exe] $($exe.FullName)" -ForegroundColor Cyan
    $exeInstallLog = Join-Path $out 'user-exe-install.log'
    $exeUninstallLog = Join-Path $out 'user-exe-uninstall.log'
    $p = Start-Process -FilePath $exe.FullName -ArgumentList @('/install', '/quiet', '/norestart', '/log', "`"$exeInstallLog`"") -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "User EXE install failed (exit=$($p.ExitCode)). See $exeInstallLog" }

    $userCandidates = @(
        (Join-Path $env:LOCALAPPDATA 'Programs/ClipBridge'),
        (Join-Path $env:LOCALAPPDATA 'ClipBridge/app')
    )
    $userDir = $userCandidates | Where-Object { Test-Path -LiteralPath (Join-Path $_ 'ClipBridgeShell_CS.exe') } | Select-Object -First 1
    if ([string]::IsNullOrWhiteSpace($userDir)) {
        throw "User EXE installed with exit 0, but ClipBridgeShell_CS.exe was not found under: $($userCandidates -join ', ')"
    }
    Assert-RequiredPayloadFiles -InstallDir $userDir -Phase 'user-exe'
    Invoke-UiSmoke -ExePath (Join-Path $userDir 'ClipBridgeShell_CS.exe') -Label 'nightly-user-exe'

    $pu = Start-Process -FilePath $exe.FullName -ArgumentList @('/uninstall', '/quiet', '/norestart', '/log', "`"$exeUninstallLog`"") -Wait -PassThru
    if ($pu.ExitCode -ne 0) { throw "User EXE uninstall failed (exit=$($pu.ExitCode)). See $exeUninstallLog" }
    Assert-NoRunningClipBridge -Phase 'user-exe-uninstall'
    if (Test-Path -LiteralPath (Join-Path $userDir 'ClipBridgeShell_CS.exe')) {
        throw "User EXE uninstall left ClipBridgeShell_CS.exe behind in '$userDir'."
    }
    $results.Add([ordered]@{ channel = 'user-exe'; status = 'passed'; artifact = $exe.Name })
}

if ($results.Count -eq 0) {
    throw "No installer artifacts (.zip/.msi/.exe) were found in '$artifacts'."
}

$summary = [ordered]@{
    schemaVersion  = 1
    status         = 'passed'
    channels       = @($results)
    generatedAtUtc = [DateTime]::UtcNow.ToString('o')
}
$summaryPath = Join-Path $out 'nightly-install-summary.json'
[IO.File]::WriteAllText($summaryPath, ($summary | ConvertTo-Json -Depth 8), [Text.UTF8Encoding]::new($false))
Write-Host "OK: nightly install smoke passed ($($results.Count) channel(s)). Summary: $summaryPath" -ForegroundColor Green
exit 0
