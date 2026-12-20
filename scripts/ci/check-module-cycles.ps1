#Requires -Version 7.0
<#
.SYNOPSIS
    Static module/layer dependency & cycle gate for ClipBridge (migrated from Argus module-cycles discipline).

.DESCRIPTION
    Verifies clean architectural layer boundaries and prevents forbidden reverse
    dependencies or cycles across:
    1. ClipBridgeShell_CS.Core (zero-UI, pure Models and pure ViewLogic)
    2. ClipBridgeShell_CS Shell (leaf Models/Helpers, reusable Controls, MVVM ViewModels)
    3. crates/cb_core/src Rust leaf modules (util, identity, policy, runtime)
#>
[CmdletBinding()]
param()

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
$violations = [System.Collections.Generic.List[string]]::new()
$checkedFiles = 0

function Get-CSharpUsings([string]$FilePath) {
    $txt = [IO.File]::ReadAllText($FilePath)
    $ns = ''
    if ($txt -match '(?m)^namespace\s+([A-Za-z0-9_.]+)\b') {
        $ns = $Matches[1]
    }
    $usings = [System.Collections.Generic.List[string]]::new()
    foreach ($m in [regex]::Matches($txt, '(?m)^using\s+(?:[A-Za-z0-9_]+\s*=\s*)?(?:global::)?([A-Za-z0-9_.]+)\s*;')) {
        $usings.Add($m.Groups[1].Value)
    }
    return [pscustomobject]@{ Namespace = $ns; Usings = $usings }
}

# 1. ClipBridgeShell_CS.Core boundaries (zero UI, pure leaf Models, pure ViewLogic)
$coreRoot = Join-Path $repo 'platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS.Core'
$coreFiles = Get-ChildItem -LiteralPath $coreRoot -Recurse -Filter '*.cs' -File |
    Where-Object { $_.FullName -notmatch '\\(bin|obj|Generated)\\' }

foreach ($f in $coreFiles) {
    $checkedFiles++
    $rel = $f.FullName.Substring($repo.Length + 1).Replace('\', '/')
    $info = Get-CSharpUsings $f.FullName
    foreach ($u in $info.Usings) {
        if ($u -like 'Microsoft.UI*' -or $u -like 'Windows.UI*' -or
            $u -in @('ClipBridgeShell_CS.Views', 'ClipBridgeShell_CS.ViewModels', 'ClipBridgeShell_CS.Controls', 'ClipBridgeShell_CS.Services', 'ClipBridgeShell_CS.Models', 'ClipBridgeShell_CS.Helpers')) {
            $violations.Add("[Core->UI/Shell] $rel ($($info.Namespace)) imports forbidden '$u'")
        }
        if ($info.Namespace -eq 'ClipBridgeShell_CS.Core.Models' -and
            $u -in @('ClipBridgeShell_CS.Core.Services', 'ClipBridgeShell_CS.Core.Stores', 'ClipBridgeShell_CS.Core.ViewLogic')) {
            $violations.Add("[Core.Models leaf] $rel imports '$u'")
        }
        if ($info.Namespace -eq 'ClipBridgeShell_CS.Core.ViewLogic' -and
            $u -in @('ClipBridgeShell_CS.Core.Services', 'ClipBridgeShell_CS.Core.Stores')) {
            $violations.Add("[Core.ViewLogic purity] $rel imports '$u' (causes Core.Services <-> Core.ViewLogic cycle)")
        }
    }
}

# 2. ClipBridgeShell_CS Shell layer boundaries
$shellRoot = Join-Path $repo 'platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS'
$shellFiles = Get-ChildItem -LiteralPath $shellRoot -Recurse -Filter '*.cs' -File |
    Where-Object { $_.FullName -notmatch '\\(bin|obj|Generated)\\' -and $_.Name -ne 'DragPerfProbe.cs' }

foreach ($f in $shellFiles) {
    $checkedFiles++
    $rel = $f.FullName.Substring($repo.Length + 1).Replace('\', '/')
    $info = Get-CSharpUsings $f.FullName
    foreach ($u in $info.Usings) {
        if ($info.Namespace -eq 'ClipBridgeShell_CS.Models' -and
            $u -in @('ClipBridgeShell_CS.Services', 'ClipBridgeShell_CS.ViewModels', 'ClipBridgeShell_CS.Controls', 'ClipBridgeShell_CS.Views')) {
            $violations.Add("[Shell.Models leaf] $rel imports '$u'")
        }
        if ($info.Namespace -eq 'ClipBridgeShell_CS.Controls' -and
            $u -in @('ClipBridgeShell_CS.Views', 'ClipBridgeShell_CS.ViewModels')) {
            $violations.Add("[Shell.Controls isolation] $rel imports '$u'")
        }
        if ($info.Namespace -eq 'ClipBridgeShell_CS.ViewModels' -and
            $u -in @('ClipBridgeShell_CS.Views', 'ClipBridgeShell_CS.Controls')) {
            $violations.Add("[Shell.ViewModels MVVM] $rel imports '$u'")
        }
        if ($info.Namespace -eq 'ClipBridgeShell_CS.Helpers' -and
            $u -in @('ClipBridgeShell_CS.Views', 'ClipBridgeShell_CS.ViewModels')) {
            $violations.Add("[Shell.Helpers leaf] $rel imports '$u'")
        }
    }
}

# 3. Rust cb_core leaf invariants
$rustSrc = Join-Path $repo 'crates/cb_core/src'
$rustForbidden = @{
    'util'     = @('domain', 'net', 'store', 'sync', 'runtime', 'policy', 'identity')
    'identity' = @('domain', 'net', 'store', 'sync')
    'policy'   = @('domain', 'net', 'store', 'sync')
    'runtime'  = @('domain', 'net', 'store', 'sync')
}
$rustFiles = Get-ChildItem -LiteralPath $rustSrc -Recurse -Filter '*.rs' -File
foreach ($f in $rustFiles) {
    $checkedFiles++
    $rel = $f.FullName.Substring($rustSrc.Length + 1).Replace('\', '/')
    $parts = $rel -split '/'
    if ($parts.Count -lt 2) { continue }
    $mod = $parts[0]
    if (-not $rustForbidden.ContainsKey($mod)) { continue }
    $txt = [IO.File]::ReadAllText($f.FullName)
    foreach ($m in [regex]::Matches($txt, '\bcrate::([a-z0-9_]+)\b')) {
        $dst = $m.Groups[1].Value
        if ($dst -in $rustForbidden[$mod]) {
            $violations.Add("[cb_core::$mod] crates/cb_core/src/$rel references forbidden 'crate::$dst'")
        }
    }
}

if ($violations.Count -gt 0) {
    Write-Host "FAIL: Module boundary / cycle check found $($violations.Count) violation(s):" -ForegroundColor Red
    foreach ($v in $violations) {
        Write-Host "  - $v" -ForegroundColor Red
    }
    exit 1
}

Write-Host "OK: module-cycles & layer boundary check passed (files=$checkedFiles, violations=0)" -ForegroundColor Green
exit 0
