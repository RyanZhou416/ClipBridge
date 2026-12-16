#!/usr/bin/env pwsh
#requires -version 7.0
<#
.SYNOPSIS
    校验 ClipBridge 唯一原生交付面（UniFFI 双 namespace + cb_data_* C 数据面）。

.DESCRIPTION
    按 docs/engineering-plan.md 与核心文档 §4.11.5（G8/G17）审计当前架构的交付面：

      1) platforms/{windows,android,macos}/{core-ffi,include} 均不存在
         （旧平台 FFI 实现与手写 clipbridge_core.h 已删除）；
      2) crates/cb_core_ffi/include/cb_data.h 存在，且声明的函数集恰好为 5 个
         cb_data_* 原语；
      3) crates/cb_core_ffi/src/data_plane.rs 中全部 #[no_mangle] 的
         `pub (unsafe)? extern "C" fn cb_data_*` 导出集 == 头文件声明集 == 5 个；
      4) crates/cb_core_ffi/src/lib.rs 声明 uniffi::setup_scaffolding!("cb_core")，
         crates/cb_log_store/src/lib.rs 声明 uniffi::setup_scaffolding!("cb_log_store")，
         且 crates/cb_core/Cargo.toml 不依赖 uniffi 或 cb_log_store；
      5) 若存在已构建的 cb_core_ffi.dll（默认目标目录或 -BinaryPath），其实际导出
         包含且仅包含这 5 个 cb_data_* 符号（直接解析 PE 导出表，不依赖 dumpbin）。

    只读仓库文件与可选二进制；不编译、不执行被测代码、不下载任何工具。
    所有规则匹配均使用大小写敏感的 .NET 正则，避免 PowerShell 默认忽略大小写
    把宏/C 类型当成函数符号。

.PARAMETER RepoRoot
    仓库根目录。默认由脚本位置推导。

.PARAMETER BinaryPath
    可选：已构建的 cb_core_ffi.dll。相对路径按仓库根目录解析。
    省略时探测 target/x86_64-pc-windows-msvc/release/cb_core_ffi.dll；不存在则跳过
    二进制导出检查（并明确打印 SKIP）。

.EXAMPLE
    pwsh -NoProfile -File scripts/verify-ffi-surface.ps1
    pwsh -NoProfile -File scripts/verify-ffi-surface.ps1 -BinaryPath target/x86_64-pc-windows-msvc/release/cb_core_ffi.dll
#>
[CmdletBinding()]
param(
    [string]$RepoRoot = (Split-Path -Parent $PSScriptRoot),
    [string]$BinaryPath = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$root = [IO.Path]::GetFullPath($RepoRoot).TrimEnd('\', '/')
$failures = [System.Collections.Generic.List[string]]::new()

function Add-Failure {
    param([Parameter(Mandatory = $true)][string]$Message)
    $failures.Add($Message)
    Write-Host "FAIL: $Message"
}

function Write-Pass {
    param([Parameter(Mandatory = $true)][string]$Message)
    Write-Host "PASS: $Message"
}

function Remove-CSourceComments {
    param([AllowNull()][string]$Text)
    if ($null -eq $Text) { return '' }
    $withoutBlock = [regex]::Replace($Text, '/\*.*?\*/', ' ', [System.Text.RegularExpressions.RegexOptions]::Singleline)
    return [regex]::Replace($withoutBlock, '(?m)//[^\r\n]*', ' ')
}

function Assert-CbDataSymbolSet {
    <# 断言 Actual 与 Expected 完全相等（大小写敏感），返回是否通过。 #>
    param(
        [AllowEmptyCollection()][string[]]$Actual,
        [Parameter(Mandatory = $true)][string[]]$Expected,
        [Parameter(Mandatory = $true)][string]$Label
    )
    $missing = @($Expected | Where-Object { $_ -cnotin $Actual })
    $extra = @($Actual | Where-Object { $_ -cnotin $Expected })
    if ($missing.Count -gt 0) { Add-Failure "$Label 缺少：$($missing -join ', ')" }
    if ($extra.Count -gt 0) { Add-Failure "$Label 多出：$($extra -join ', ')" }
    if ($missing.Count -eq 0 -and $extra.Count -eq 0) {
        Write-Pass ("{0} 与期望集一致（{1} 个）" -f $Label, $Expected.Count)
        return $true
    }
    return $false
}

function Resolve-PeRvaOffset {
    <# 把 PE 的 RVA 映射到文件偏移；只读取已映射的节数据。 #>
    param(
        [Parameter(Mandatory = $true)][byte[]]$Bytes,
        [Parameter(Mandatory = $true)]$Sections,
        [Parameter(Mandatory = $true)][uint32]$Rva
    )
    foreach ($section in @($Sections)) {
        $start = [uint64]$section.VirtualAddress
        $span = [uint64][Math]::Max([uint64]$section.VirtualSize, [uint64]$section.SizeOfRawData)
        if ($start -le [uint64]$Rva -and [uint64]$Rva -lt ($start + $span)) {
            $offset = [int64]$section.PointerToRawData + ([int64]$Rva - [int64]$start)
            if ($offset -lt 0 -or $offset -ge $Bytes.Length) { break }
            return [int]$offset
        }
    }
    throw ("RVA 0x{0:X8} 未映射到文件数据" -f $Rva)
}

function Get-PeExportNames {
    <#
        解析 PE32/PE32+ 的 IMAGE_EXPORT_DIRECTORY 名称表，返回去重排序后的导出名。
        不调用签名/加载器，也不执行二进制。 #>
    param([Parameter(Mandatory = $true)][string]$Path)

    $bytes = [IO.File]::ReadAllBytes($Path)
    if ($bytes.Length -lt 0x40) { throw "不是 PE 镜像（文件过小）：$Path" }
    $peOffset = [BitConverter]::ToInt32($bytes, 0x3C)
    if ($peOffset -lt 0 -or ($peOffset + 24) -gt $bytes.Length) { throw "不是 PE 镜像（e_lfanew 越界）：$Path" }
    if ([BitConverter]::ToUInt32($bytes, $peOffset) -ne 0x00004550) { throw "不是 PE 镜像（缺少 PE 签名）：$Path" }

    $numberOfSections = [int][BitConverter]::ToUInt16($bytes, $peOffset + 6)
    $sizeOfOptionalHeader = [int][BitConverter]::ToUInt16($bytes, $peOffset + 20)
    $optionalStart = $peOffset + 24
    if ($sizeOfOptionalHeader -lt 2 -or ($optionalStart + $sizeOfOptionalHeader) -gt $bytes.Length) {
        throw "PE 可选头损坏：$Path"
    }

    $magic = [BitConverter]::ToUInt16($bytes, $optionalStart)
    $dataDirectoryStart = switch ([int]$magic) {
        0x10B { $optionalStart + 96 }   # PE32
        0x20B { $optionalStart + 112 }  # PE32+
        default { throw ("不支持的 PE 可选头 magic 0x{0:X4}：{1}" -f $magic, $Path) }
    }
    if (($dataDirectoryStart + 8) -gt ($optionalStart + $sizeOfOptionalHeader)) {
        throw "PE 可选头缺少导出目录项：$Path"
    }

    $exportRva = [BitConverter]::ToUInt32($bytes, $dataDirectoryStart)
    $exportSize = [BitConverter]::ToUInt32($bytes, $dataDirectoryStart + 4)
    if ($exportRva -eq 0 -or $exportSize -eq 0) { return @() }

    $sectionTable = $optionalStart + $sizeOfOptionalHeader
    $sections = [System.Collections.Generic.List[object]]::new()
    for ($index = 0; $index -lt $numberOfSections; $index++) {
        $entryOffset = $sectionTable + ($index * 40)
        if (($entryOffset + 40) -gt $bytes.Length) { throw "PE 节表越界：$Path" }
        $sections.Add([pscustomobject]@{
                VirtualSize      = [uint32][BitConverter]::ToUInt32($bytes, $entryOffset + 8)
                VirtualAddress   = [uint32][BitConverter]::ToUInt32($bytes, $entryOffset + 12)
                SizeOfRawData    = [uint32][BitConverter]::ToUInt32($bytes, $entryOffset + 16)
                PointerToRawData = [uint32][BitConverter]::ToUInt32($bytes, $entryOffset + 20)
            })
    }

    $exportOffset = Resolve-PeRvaOffset -Bytes $bytes -Sections $sections -Rva $exportRva
    if (($exportOffset + 40) -gt $bytes.Length) { throw "PE 导出目录越界：$Path" }
    $numberOfNames = [BitConverter]::ToUInt32($bytes, $exportOffset + 24)
    $addressOfNames = [BitConverter]::ToUInt32($bytes, $exportOffset + 32)
    if ($numberOfNames -eq 0) { return @() }
    if ($addressOfNames -eq 0) { throw "PE 导出名称表地址为空：$Path" }

    $namesOffset = Resolve-PeRvaOffset -Bytes $bytes -Sections $sections -Rva $addressOfNames
    $names = [System.Collections.Generic.List[string]]::new()
    for ($index = 0; $index -lt $numberOfNames; $index++) {
        $entryOffset = $namesOffset + ($index * 4)
        if (($entryOffset + 4) -gt $bytes.Length) { throw "PE 导出名称表越界：$Path" }
        $nameRva = [BitConverter]::ToUInt32($bytes, $entryOffset)
        $nameOffset = Resolve-PeRvaOffset -Bytes $bytes -Sections $sections -Rva $nameRva
        $end = $nameOffset
        while ($end -lt $bytes.Length -and $bytes[$end] -ne 0) { $end++ }
        if ($end -ge $bytes.Length) { throw "PE 导出名称未终止：$Path" }
        if ($end -gt $nameOffset) {
            $names.Add([Text.Encoding]::ASCII.GetString($bytes, $nameOffset, $end - $nameOffset))
        }
    }
    return @($names | Sort-Object -Unique)
}

# 当前架构唯一允许的 C 数据面符号（核心文档 §4.6.2 / §4.11.5 G8）。
$expectedDataSymbols = @(
    'cb_data_ingest_bytes',
    'cb_data_ingest_file',
    'cb_data_open_blob_path',
    'cb_data_read_slice',
    'cb_data_release_lease'
)

# ---- 1) 旧平台 FFI 目录 / 头文件必须全部不存在 --------------------------------
$legacyPaths = [System.Collections.Generic.List[string]]::new()
foreach ($platform in @('windows', 'android', 'macos')) {
    foreach ($directory in @('core-ffi', 'include')) {
        $candidate = [IO.Path]::Combine($root, 'platforms', $platform, $directory)
        if (Test-Path -LiteralPath $candidate) { $legacyPaths.Add($candidate) }
    }
}
if ($legacyPaths.Count -gt 0) {
    foreach ($legacyPath in $legacyPaths) {
        Add-Failure "旧平台 FFI 目录/头文件仍存在（必须移除）：$legacyPath"
    }
} else {
    Write-Pass '旧平台 FFI 目录/头文件均不存在（platforms/{windows,android,macos}/{core-ffi,include}）'
}

# ---- 2) 唯一数据面头文件 cb_data.h --------------------------------------------
$headerPath = [IO.Path]::Combine($root, 'crates', 'cb_core_ffi', 'include', 'cb_data.h')
$hasHeader = Test-Path -LiteralPath $headerPath -PathType Leaf
$headerSymbols = @()
if (-not $hasHeader) {
    Add-Failure "缺少唯一数据面头文件：$headerPath"
} else {
    $headerClean = Remove-CSourceComments ([IO.File]::ReadAllText($headerPath))
    $headerSymbols = @(
        [regex]::Matches($headerClean, '\b(cb_data_[A-Za-z0-9_]+)\s*\(') |
            ForEach-Object { $_.Groups[1].Value } |
            Sort-Object -Unique
    )
    $null = Assert-CbDataSymbolSet -Actual $headerSymbols -Expected $expectedDataSymbols -Label 'cb_data.h 声明集'
}

# ---- 3) data_plane.rs 的 #[no_mangle] cb_data_* 导出集 ------------------------
$dataPlanePath = [IO.Path]::Combine($root, 'crates', 'cb_core_ffi', 'src', 'data_plane.rs')
$hasDataPlane = Test-Path -LiteralPath $dataPlanePath -PathType Leaf
$exportSymbols = @()
if (-not $hasDataPlane) {
    Add-Failure "缺少 C 数据面实现：$dataPlanePath"
} else {
    $dataPlaneText = [IO.File]::ReadAllText($dataPlanePath)
    $exportSymbols = @(
        [regex]::Matches(
            $dataPlaneText,
            '#\[no_mangle\]\s*pub\s+(?:unsafe\s+)?extern\s+"C"\s+fn\s+(cb_data_[A-Za-z0-9_]+)'
        ) |
            ForEach-Object { $_.Groups[1].Value } |
            Sort-Object -Unique
    )
    $null = Assert-CbDataSymbolSet -Actual $exportSymbols -Expected $expectedDataSymbols -Label 'data_plane.rs 的 #[no_mangle] cb_data_* 导出集'
}

# ---- 4) 头文件声明集 == data_plane.rs 导出集 ----------------------------------
if ($hasHeader -and $hasDataPlane) {
    $missingInHeader = @($exportSymbols | Where-Object { $_ -cnotin $headerSymbols })
    $extraInHeader = @($headerSymbols | Where-Object { $_ -cnotin $exportSymbols })
    if ($missingInHeader.Count -gt 0) {
        Add-Failure "cb_data.h 缺少 data_plane.rs 已导出的符号：$($missingInHeader -join ', ')"
    }
    if ($extraInHeader.Count -gt 0) {
        Add-Failure "cb_data.h 多出 data_plane.rs 未导出的符号：$($extraInHeader -join ', ')"
    }
    if ($missingInHeader.Count -eq 0 -and $extraInHeader.Count -eq 0) {
        Write-Pass ("头文件声明集与 data_plane.rs 导出集逐项一致（{0} 个）" -f $headerSymbols.Count)
    }
}

# ---- 5) UniFFI 双 namespace 脚手架与 crate 依赖方向 -------------------------
$coreFfiLib = [IO.Path]::Combine($root, 'crates', 'cb_core_ffi', 'src', 'lib.rs')
if (-not (Test-Path -LiteralPath $coreFfiLib -PathType Leaf)) {
    Add-Failure "缺少 cb_core_ffi crate 入口：$coreFfiLib"
} else {
    $coreFfiText = [IO.File]::ReadAllText($coreFfiLib)
    if ($coreFfiText -match 'uniffi::setup_scaffolding!\s*\(\s*"cb_core"\s*\)') {
        Write-Pass 'crates/cb_core_ffi/src/lib.rs 声明 uniffi::setup_scaffolding!("cb_core")'
    } else {
        Add-Failure 'crates/cb_core_ffi/src/lib.rs 缺少 uniffi::setup_scaffolding!("cb_core")'
    }
}

$logStoreLib = [IO.Path]::Combine($root, 'crates', 'cb_log_store', 'src', 'lib.rs')
if (-not (Test-Path -LiteralPath $logStoreLib -PathType Leaf)) {
    Add-Failure "缺少 cb_log_store crate 入口：$logStoreLib"
} else {
    $logStoreText = [IO.File]::ReadAllText($logStoreLib)
    if ($logStoreText -match 'uniffi::setup_scaffolding!\s*\(\s*"cb_log_store"\s*\)') {
        Write-Pass 'crates/cb_log_store/src/lib.rs 声明 uniffi::setup_scaffolding!("cb_log_store")'
    } else {
        Add-Failure 'crates/cb_log_store/src/lib.rs 缺少 uniffi::setup_scaffolding!("cb_log_store")'
    }
}

$coreCargoPath = [IO.Path]::Combine($root, 'crates', 'cb_core', 'Cargo.toml')
if (-not (Test-Path -LiteralPath $coreCargoPath -PathType Leaf)) {
    Add-Failure "缺少 cb_core 清单：$coreCargoPath"
} else {
    $coreCargoText = [regex]::Replace([IO.File]::ReadAllText($coreCargoPath), '(?m)#[^\r\n]*', '')
    $uniffiRefs = $coreCargoText -match '(?i)\buniffi\b'
    $logStoreRefs = $coreCargoText -match '\bcb_log_store\b'
    if ($uniffiRefs) { Add-Failure 'crates/cb_core/Cargo.toml 不得依赖 uniffi（控制面只能由 cb_core_ffi 承接）' }
    if ($logStoreRefs) { Add-Failure 'crates/cb_core/Cargo.toml 不得依赖 cb_log_store（日志层与 Core 零 Cargo 耦合）' }
    if (-not $uniffiRefs -and -not $logStoreRefs) {
        Write-Pass 'crates/cb_core/Cargo.toml 不依赖 uniffi 与 cb_log_store'
    }
}

# ---- 6) 已构建 DLL 的实际导出（可选） ----------------------------------------
$binary = $null
if (-not [string]::IsNullOrWhiteSpace($BinaryPath)) {
    $binary = if ([IO.Path]::IsPathRooted($BinaryPath)) {
        [IO.Path]::GetFullPath($BinaryPath)
    } else {
        [IO.Path]::GetFullPath((Join-Path $root $BinaryPath))
    }
} else {
    $defaultBinary = [IO.Path]::Combine($root, 'target', 'x86_64-pc-windows-msvc', 'release', 'cb_core_ffi.dll')
    if (Test-Path -LiteralPath $defaultBinary -PathType Leaf) { $binary = $defaultBinary }
}

if ($null -eq $binary) {
    Write-Host 'SKIP: 未找到已构建的 cb_core_ffi.dll，跳过二进制导出检查（可用 -BinaryPath 指定）。'
} elseif (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
    Add-Failure "指定的二进制不存在：$binary"
} else {
    try {
        $exportedNames = @(Get-PeExportNames -Path $binary)
        $dataExports = @($exportedNames | Where-Object { $_ -cmatch '^cb_data_' } | Sort-Object -Unique)
        $matched = Assert-CbDataSymbolSet -Actual $dataExports -Expected $expectedDataSymbols -Label 'cb_core_ffi.dll 的 cb_data_* 实际导出集'
        if ($matched) {
            Write-Pass ("cb_core_ffi.dll 实际导出包含全部 5 个 cb_data_* 符号（总导出 {0} 个）" -f $exportedNames.Count)
        }
    } catch {
        Add-Failure "无法解析 $binary 的 PE 导出表：$($_.Exception.Message)"
    }
}

# ---- 汇总与退出码 -------------------------------------------------------------
Write-Host ''
if ($failures.Count -gt 0) {
    Write-Host ("FAIL: FFI 交付面校验失败（{0} 项）" -f $failures.Count)
    exit 1
}
Write-Host 'OK: FFI 交付面校验通过（双 UniFFI namespace + 恰好 5 个 cb_data_* 数据面原语）'
exit 0
