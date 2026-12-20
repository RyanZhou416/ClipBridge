#Requires -Version 7.0
<#
.SYNOPSIS
    PE32+ import-table hygiene gate for ClipBridge Windows binaries
    (clean-room PowerShell parser; zero external tools required).

.DESCRIPTION
    Inspects the PE Import Directory of cb_core_ffi.dll and ClipBridgeShell_CS.exe
    and verifies that every imported DLL belongs to the approved Windows OS /
    API-set / UCRT / MSVC release runtime allowlist. Rejects debug CRTs
    (vcruntime140d/ucrtbased/msvcp140d), MinGW runtimes, and unexpected
    third-party native DLLs that could break startup on clean Windows 11 hosts.
#>
[CmdletBinding()]
param(
    [string]$CoreDll = '',
    [string]$ShellExe = '',
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$ExtraPaths = @()
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../..'))
$Paths = [System.Collections.Generic.List[string]]::new()
if (-not [string]::IsNullOrWhiteSpace($CoreDll)) { $Paths.Add($CoreDll) }
if (-not [string]::IsNullOrWhiteSpace($ShellExe)) { $Paths.Add($ShellExe) }
foreach ($p in @($ExtraPaths)) {
    if (-not [string]::IsNullOrWhiteSpace($p)) { $Paths.Add($p) }
}
if ($Paths.Count -eq 0) {
    $Paths.Add((Join-Path $repo 'target/x86_64-pc-windows-msvc/release/cb_core_ffi.dll'))
    $Paths.Add((Join-Path $repo 'platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS/bin/x64/Release/net10.0-windows10.0.26100.0/win-x64/ClipBridgeShell_CS.exe'))
}

$allowedExact = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
foreach ($dll in @(
    'advapi32.dll',
    'bcrypt.dll',
    'bcryptprimitives.dll',
    'combase.dll',
    'crypt32.dll',
    'dnsapi.dll',
    'dwmapi.dll',
    'gdi32.dll',
    'iphlpapi.dll',
    'kernel32.dll',
    'kernelbase.dll',
    'ncrypt.dll',
    'ntdll.dll',
    'ole32.dll',
    'oleaut32.dll',
    'powrprof.dll',
    'propsys.dll',
    'rpcrt4.dll',
    'sechost.dll',
    'secur32.dll',
    'shell32.dll',
    'shlwapi.dll',
    'ucrtbase.dll',
    'user32.dll',
    'userenv.dll',
    'vcruntime140.dll',
    'vcruntime140_1.dll',
    'ws2_32.dll'
)) {
    $null = $allowedExact.Add($dll)
}

function Test-AllowedImport([string]$DllName) {
    $lower = $DllName.ToLowerInvariant()
    if ($lower -match '(?:vcruntime|ucrtbase|msvcp)[^.]*d\.dll$' -or $lower -match '^(?:libgcc|libstdc\+\+|libwinpthread)') {
        return $false
    }
    if ($allowedExact.Contains($lower)) {
        return $true
    }
    if ($lower -match '^api-ms-win-(?:core|crt|security|downlevel)-.+\.dll$') {
        return $true
    }
    return $false
}

function Get-PeImportedDlls([string]$FilePath) {
    $bytes = [IO.File]::ReadAllBytes($FilePath)
    if ($bytes.Length -lt 0x40 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) {
        throw "Not a valid MZ/PE binary: $FilePath"
    }
    $peOff = [BitConverter]::ToInt32($bytes, 0x3C)
    if ($peOff -lt 0 -or ($peOff + 24) -gt $bytes.Length -or
        $bytes[$peOff] -ne 0x50 -or $bytes[$peOff + 1] -ne 0x45 -or
        $bytes[$peOff + 2] -ne 0 -or $bytes[$peOff + 3] -ne 0) {
        throw "Invalid PE signature: $FilePath"
    }

    $machine = [BitConverter]::ToUInt16($bytes, $peOff + 4)
    if ($machine -ne 0x8664) {
        throw ("Expected x64 PE (0x8664), got 0x{0:X4}: {1}" -f $machine, $FilePath)
    }

    $numSec = [BitConverter]::ToUInt16($bytes, $peOff + 6)
    $optSize = [BitConverter]::ToUInt16($bytes, $peOff + 20)
    $optOff = $peOff + 24
    $magic = [BitConverter]::ToUInt16($bytes, $optOff)
    if ($magic -ne 0x20B) {
        throw ("Expected PE32+ optional header (0x20B), got 0x{0:X4}: {1}" -f $magic, $FilePath)
    }

    $dataDirOff = $optOff + 112
    $impRva = [BitConverter]::ToUInt32($bytes, $dataDirOff + 8)
    if ($impRva -eq 0) {
        return @()
    }

    $secOff = $optOff + $optSize
    $sections = for ($i = 0; $i -lt $numSec; $i++) {
        $s = $secOff + ($i * 40)
        [pscustomobject]@{
            VSize = [BitConverter]::ToUInt32($bytes, $s + 8)
            VAddr = [BitConverter]::ToUInt32($bytes, $s + 12)
            RSize = [BitConverter]::ToUInt32($bytes, $s + 16)
            RPtr  = [BitConverter]::ToUInt32($bytes, $s + 20)
        }
    }

    $rvaToOff = {
        param([uint32]$Rva)
        foreach ($sec in $sections) {
            $span = [Math]::Max($sec.VSize, $sec.RSize)
            if ($Rva -ge $sec.VAddr -and $Rva -lt ($sec.VAddr + $span)) {
                return [int]($sec.RPtr + ($Rva - $sec.VAddr))
            }
        }
        return -1
    }

    $descOff = & $rvaToOff $impRva
    if ($descOff -lt 0) {
        throw "Could not map import directory RVA 0x$($impRva.ToString('X')) in $FilePath"
    }

    $dlls = [System.Collections.Generic.List[string]]::new()
    while (($descOff + 20) -le $bytes.Length) {
        $nameRva = [BitConverter]::ToUInt32($bytes, $descOff + 12)
        if ($nameRva -eq 0) { break }
        $nameOff = & $rvaToOff $nameRva
        if ($nameOff -lt 0) {
            throw "Could not map imported DLL name RVA 0x$($nameRva.ToString('X')) in $FilePath"
        }
        $end = $nameOff
        while ($end -lt $bytes.Length -and $bytes[$end] -ne 0) { $end++ }
        $dlls.Add([Text.Encoding]::ASCII.GetString($bytes, $nameOff, $end - $nameOff))
        $descOff += 20
    }

    return @($dlls | Sort-Object -Unique)
}

$failures = [System.Collections.Generic.List[string]]::new()
foreach ($rawPath in $Paths) {
    $full = [IO.Path]::GetFullPath($rawPath)
    if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
        $failures.Add("binary missing: $full")
        continue
    }
    $imports = @(Get-PeImportedDlls $full)
    $disallowed = @($imports | Where-Object { -not (Test-AllowedImport $_) })
    $name = Split-Path -Leaf $full
    if ($disallowed.Count -gt 0) {
        $failures.Add("$name imports disallowed DLL(s): $($disallowed -join ', ')")
    } else {
        Write-Host ("PASS: {0} PE imports clean ({1} DLLs)" -f $name, $imports.Count) -ForegroundColor Green
    }
}

if ($failures.Count -gt 0) {
    foreach ($f in $failures) { Write-Host "FAIL: $f" -ForegroundColor Red }
    exit 1
}

Write-Host 'OK: PE import-table hygiene gate passed.' -ForegroundColor Green
exit 0
