#requires -version 7.0
<#
.SYNOPSIS
    三平台 C ABI 头文件一致性校验（§4.8.7 / §4.11.4 G6）。

.DESCRIPTION
    断言三件事，任何一条不满足都以退出码 1 失败：

    1. platforms/{windows,android,macos}/include/clipbridge_core.h **逐字相同**
       （先比字节数，再比 SHA256，最后逐行定位第一个差异行——只报“不一致”不足以定位）。
    2. 头文件声明的函数集 == crates/cb_core_ffi/src/exports.rs 的导出集
       （头文件是导出表的投影，不是第二份定义）。
    3. 符号数 == §4.8.7 规定的 35（4 生命周期 + 10 命令 + 7 查询 + 9 日志 + 3 维护 + 2 废弃）。

    只读仓库文件，不编译、不执行被检查的代码、不下载任何工具。

    大小写陷阱（t9/t44，踩过一次）：PowerShell 的 `Select-String` / `-match` **默认忽略
    大小写**，于是 `#define CB_HANDLE_INVALID ((cb_handle)0)` 里的 `cb_handle` 会被当成
    函数声明（`CB_` vs `cb_`），把 35 个符号数成 36 个。本脚本因此一律用 .NET 正则
    （`[regex]::Match` / `[regex]::Matches`，**默认大小写敏感**），不用 `Select-String`
    的文字匹配；`scripts/verify-ffi-surface.ps1` 的 `Select-String` 调用则显式带
    `-CaseSensitive`。新增脚本请照此办理。

.PARAMETER RepoRoot
    仓库根目录。默认由脚本位置推导。

.PARAMETER ExpectedSymbols
    期望的导出符号数，默认 35（§4.8.7）。

.EXAMPLE
    pwsh -NoProfile -File scripts/verify-headers.ps1
#>
[CmdletBinding()]
param(
    [string]$RepoRoot = (Split-Path -Parent $PSScriptRoot),
    [int]$ExpectedSymbols = 35
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = [IO.Path]::GetFullPath($RepoRoot).TrimEnd('\', '/')
$platforms = @('windows', 'android', 'macos')
$failures = [System.Collections.Generic.List[string]]::new()

function Get-HeaderPath([string]$Platform) {
    return [IO.Path]::Combine($root, 'platforms', $Platform, 'include', 'clipbridge_core.h')
}

# ---- 1) 三份逐字一致 -------------------------------------------------------
$texts = [ordered]@{}
foreach ($platform in $platforms) {
    $path = Get-HeaderPath $platform
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        $failures.Add("[$platform] 缺少头文件：$path")
        continue
    }
    $bytes = [IO.File]::ReadAllBytes($path)
    $texts[$platform] = @{
        Path = $path
        Bytes = $bytes
        Length = $bytes.Length
        Hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
    }
}

if ($texts.Count -eq $platforms.Count) {
    $reference = $texts['windows']
    foreach ($platform in @('android', 'macos')) {
        $candidate = $texts[$platform]
        if ($candidate.Hash -ne $reference.Hash) {
            $failures.Add("[$platform] 头文件与 windows 不一致（bytes=$($candidate.Length) sha256=$($candidate.Hash) vs bytes=$($reference.Length) sha256=$($reference.Hash)）")
            $refLines = [IO.File]::ReadAllLines($reference.Path)
            $candLines = [IO.File]::ReadAllLines($candidate.Path)
            $max = [Math]::Min($refLines.Length, $candLines.Length)
            for ($i = 0; $i -lt $max; $i++) {
                if ($refLines[$i] -cne $candLines[$i]) {
                    $failures.Add("  [$platform] 首个差异在第 $($i + 1) 行：windows=<$($refLines[$i])> $platform=<$($candLines[$i])>")
                    break
                }
            }
            if ($refLines.Length -ne $candLines.Length) {
                $failures.Add("  [$platform] 行数不同：windows=$($refLines.Length) $platform=$($candLines.Length)")
            }
        }
    }
}

# ---- 2) 声明集 == 导出集 ---------------------------------------------------
# 跳过注释行，只解析真正的函数声明（`cb_xxx(` 形式）；typedef 的 `cb_handle`、
# `#define CB_HANDLE_INVALID` 后面都不是 `(`，不会被误判。
function Get-DeclaredSymbols([string]$Path) {
    $symbols = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($line in [IO.File]::ReadAllLines($Path)) {
        $trimmed = $line.TrimStart()
        if ($trimmed.StartsWith('//') -or $trimmed.StartsWith('*') -or $trimmed.StartsWith('/*')) { continue }
        $matches = [regex]::Matches($line, '\b(cb_[A-Za-z0-9_]+)\s*\(')
        foreach ($m in $matches) { $null = $symbols.Add($m.Groups[1].Value) }
    }
    return $symbols
}

$exportsPath = [IO.Path]::Combine($root, 'crates', 'cb_core_ffi', 'src', 'exports.rs')
if (-not (Test-Path -LiteralPath $exportsPath -PathType Leaf)) {
    $failures.Add("缺少共享导出表：$exportsPath")
} else {
    $exported = [System.Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    foreach ($line in [IO.File]::ReadAllLines($exportsPath)) {
        $m = [regex]::Match($line, 'pub\s+extern\s+"C"\s+fn\s+(cb_[A-Za-z0-9_]+)')
        if ($m.Success) { $null = $exported.Add($m.Groups[1].Value) }
    }

    if ($exported.Count -ne $ExpectedSymbols) {
        $failures.Add("exports.rs 导出 $($exported.Count) 个符号，§4.8.7 要求 $ExpectedSymbols 个")
    }

    foreach ($platform in $platforms) {
        if (-not $texts.Contains($platform)) { continue }
        $declared = Get-DeclaredSymbols $texts[$platform].Path
        $missing = @($exported | Where-Object { -not $declared.Contains($_) })
        $extra = @($declared | Where-Object { -not $exported.Contains($_) })
        if ($missing.Count -gt 0) {
            $failures.Add("[$platform] 头文件缺少（Rust 已导出）：$($missing -join ', ')")
        }
        if ($extra.Count -gt 0) {
            $failures.Add("[$platform] 头文件多出（Rust 未导出）：$($extra -join ', ')")
        }
        if ($declared.Count -ne $ExpectedSymbols) {
            $failures.Add("[$platform] 头文件声明 $($declared.Count) 个符号，§4.8.7 要求 $ExpectedSymbols 个")
        }
    }
}

# ---- 3) 汇总 ---------------------------------------------------------------
foreach ($platform in $platforms) {
    if ($texts.Contains($platform)) {
        Write-Host ("header[{0}] bytes={1} sha256={2}" -f $platform, $texts[$platform].Length, $texts[$platform].Hash)
    }
}

if ($failures.Count -gt 0) {
    Write-Host ''
    foreach ($failure in $failures) { Write-Host "FAIL: $failure" }
    Write-Host ''
    Write-Host '提示：头文件是 crates/cb_core_ffi/src/exports.rs 的投影（§4.8.7）。改 ABI 时先改 exports.rs，再同步三份头文件。'
    exit 1
}

Write-Host ("OK: 三份头文件逐字一致，声明集与导出集一致（{0} 个符号）" -f $ExpectedSymbols)
exit 0
