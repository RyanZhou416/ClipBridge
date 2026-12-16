#!/usr/bin/env pwsh
#requires -version 7.0
<#
.SYNOPSIS
    生成并校验 UniFFI C# 绑定（cb_core + cb_log_store 双 namespace）。

.DESCRIPTION
    只调用锁定版本的 NordSecurity/uniffi-bindgen-cs 生成器：

        uniffi-bindgen-cs --no-format --library <BinaryPath> --out-dir <targetDir>

    固化规则（核心文档 §4.11.5 G17 / docs/engineering-plan.md）：
      - 生成器版本必须包含 `0.11.0+v0.31.0`；未安装、无法读取版本或版本不符时
        明确失败，不静默使用系统上的任意版本；
      - 一次生成必须恰好产出 `cb_core.cs` 与 `cb_log_store.cs`；
      - 先写入独占临时目录，校验后再复制或比对，避免半成品污染生成目录；
      - -Check 时与 -OutDir 逐文件逐字节比对；有新增、缺失或内容差异时返回 1。

    本脚本不编译 Rust、不运行 C#；BinaryPath 必须由调用方先行构建（CI 中由
    scripts/ci/windows.ps1 构建 cb_core_ffi.dll 后传入）。

.PARAMETER BinaryPath
    已构建的 cb_core_ffi.dll。相对路径按仓库根目录解析。
    默认 target/x86_64-pc-windows-msvc/release/cb_core_ffi.dll。

.PARAMETER OutDir
    生成目录。相对路径按仓库根目录解析。
    默认 platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS.Core/Native/Generated。

.PARAMETER Check
    零 diff 门禁：生成到临时目录并与 -OutDir 逐文件逐字节比较，不写仓库。
    有差异时返回非零退出码并报告差异文件。

.PARAMETER BindgenPath
    可选：uniffi-bindgen-cs 可执行文件或命令名。默认从 PATH 查找。

.EXAMPLE
    pwsh -NoProfile -File scripts/generate-bindings.ps1
    pwsh -NoProfile -File scripts/generate-bindings.ps1 -Check -BinaryPath target/x86_64-pc-windows-msvc/release/cb_core_ffi.dll
#>
[CmdletBinding()]
param(
    [string]$BinaryPath = 'target/x86_64-pc-windows-msvc/release/cb_core_ffi.dll',
    [string]$OutDir = 'platforms/windows/ClipBridgeShell_CS/ClipBridgeShell_CS.Core/Native/Generated',
    [switch]$Check,
    [string]$BindgenPath = 'uniffi-bindgen-cs'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
# 原生命令的非零退出码由本脚本显式检查，不交给 $ErrorActionPreference。
$PSNativeCommandUseErrorActionPreference = $false

$repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$expectedGeneratorVersion = '0.11.0+v0.31.0'
# 生成器当前只产出这两个 namespace；任何多出/缺失都视为生成契约破坏。
$expectedFiles = @('cb_core.cs', 'cb_log_store.cs')

function Resolve-RepoPath {
    param([Parameter(Mandatory = $true)][string]$Path)
    if ([IO.Path]::IsPathRooted($Path)) { return [IO.Path]::GetFullPath($Path) }
    return [IO.Path]::GetFullPath((Join-Path $repo $Path))
}

function Test-FileBytesEqual {
    param(
        [Parameter(Mandatory = $true)][byte[]]$Left,
        [Parameter(Mandatory = $true)][byte[]]$Right
    )
    if ($Left.Length -ne $Right.Length) { return $false }
    for ($index = 0; $index -lt $Left.Length; $index++) {
        if ($Left[$index] -ne $Right[$index]) { return $false }
    }
    return $true
}

function Get-FileNameSet {
    param([Parameter(Mandatory = $true)][string]$Directory)
    if (-not (Test-Path -LiteralPath $Directory -PathType Container)) { return @() }
    return @(Get-ChildItem -LiteralPath $Directory -File | ForEach-Object { $_.Name } | Sort-Object)
}

function Compare-GeneratedBindings {
    <# 生成目录与目标目录逐文件逐字节比较；返回差异描述数组（空表示一致）。 #>
    param(
        [Parameter(Mandatory = $true)][string]$GeneratedDir,
        [Parameter(Mandatory = $true)][string]$TargetDir
    )
    $differences = [System.Collections.Generic.List[string]]::new()
    $targetNames = @(Get-FileNameSet -Directory $TargetDir)
    $generatedNames = @(Get-FileNameSet -Directory $GeneratedDir)

    $toAdd = @($generatedNames | Where-Object { $_ -cnotin $targetNames })
    $toRemove = @($targetNames | Where-Object { $_ -cnotin $generatedNames })
    $different = [System.Collections.Generic.List[string]]::new()

    foreach ($name in @($generatedNames | Where-Object { $_ -cin $targetNames })) {
        $generatedBytes = [IO.File]::ReadAllBytes((Join-Path $GeneratedDir $name))
        $targetBytes = [IO.File]::ReadAllBytes((Join-Path $TargetDir $name))
        if (-not (Test-FileBytesEqual -Left $generatedBytes -Right $targetBytes)) { $different.Add($name) }
    }

    if ($toAdd.Count -gt 0) { $differences.Add("需新增（生成物有、目标目录无）：$($toAdd -join ', ')") }
    if ($toRemove.Count -gt 0) { $differences.Add("需删除（目标目录有、生成物无）：$($toRemove -join ', ')") }
    if ($different.Count -gt 0) { $differences.Add("内容差异：$($different -join ', ')") }
    return @($differences)
}

$binary = Resolve-RepoPath -Path $BinaryPath
$targetDirectory = Resolve-RepoPath -Path $OutDir

$exitCode = 1
$tempDirectory = Join-Path ([IO.Path]::GetTempPath()) ('clipbridge-bindings-' + [guid]::NewGuid().ToString('N'))
try {
    # ---- 1) 解析并校验生成器版本 ------------------------------------------
    $generator = $null
    if (Test-Path -LiteralPath $BindgenPath -PathType Leaf) {
        $generator = (Resolve-Path -LiteralPath $BindgenPath).Path
    } else {
        $command = Get-Command -Name $BindgenPath -ErrorAction SilentlyContinue
        if ($null -ne $command) { $generator = [string]$command.Source }
    }
    if ([string]::IsNullOrWhiteSpace($generator)) {
        throw "找不到 uniffi-bindgen-cs（期望版本 $expectedGeneratorVersion）。请按 docs/engineering-plan.md 安装锁定版本，或用 -BindgenPath 指定。"
    }

    $versionLines = & $generator --version 2>&1
    $versionExitCode = $LASTEXITCODE
    $versionText = (@($versionLines) | ForEach-Object { [string]$_ }) -join ' '
    if ($versionExitCode -ne 0) {
        throw "无法读取 uniffi-bindgen-cs 版本（exit $versionExitCode）：$($versionText.Trim())"
    }
    if ($versionText -notmatch [regex]::Escape($expectedGeneratorVersion)) {
        throw "uniffi-bindgen-cs 版本不匹配：需要包含 $expectedGeneratorVersion，实际 '$($versionText.Trim())'。拒绝使用未锁定版本生成绑定。"
    }
    Write-Host "generator: $($versionText.Trim())"

    # ---- 2) 输入二进制与输出目录 ------------------------------------------
    if (-not (Test-Path -LiteralPath $binary -PathType Leaf)) {
        throw "找不到已构建的 cb_core_ffi 库：$binary。请先构建 cb_core_ffi（--locked），再生成绑定。"
    }
    if (-not $Check -and -not (Test-Path -LiteralPath $targetDirectory -PathType Container)) {
        $null = New-Item -ItemType Directory -Force -Path $targetDirectory
    }

    # ---- 3) 生成到独占临时目录 --------------------------------------------
    $null = New-Item -ItemType Directory -Force -Path $tempDirectory
    $generatorOutput = & $generator --no-format --library $binary --out-dir $tempDirectory 2>&1
    $generateExitCode = $LASTEXITCODE
    foreach ($line in @($generatorOutput)) {
        if ($null -ne $line) { Write-Host ([string]$line) }
    }
    if ($generateExitCode -ne 0) {
        throw "uniffi-bindgen-cs 生成失败（exit $generateExitCode）。"
    }

    # ---- 4) 恰好两个文件，且非空 ------------------------------------------
    $producedNames = @(Get-FileNameSet -Directory $tempDirectory)
    $missingProduced = @($expectedFiles | Where-Object { $_ -cnotin $producedNames })
    $unexpectedProduced = @($producedNames | Where-Object { $_ -cnotin $expectedFiles })
    if ($missingProduced.Count -gt 0 -or $unexpectedProduced.Count -gt 0) {
        throw ("生成结果必须恰好是 {0}；实际产出 [{1}]；缺少 [{2}]；多出 [{3}]" -f `
                ($expectedFiles -join ', '), ($producedNames -join ', '), ($missingProduced -join ', '), ($unexpectedProduced -join ', '))
    }
    foreach ($name in $expectedFiles) {
        $generatedFile = Get-Item -LiteralPath (Join-Path $tempDirectory $name)
        if ($generatedFile.Length -le 0) { throw "生成的绑定为空文件：$name" }
    }

    # ---- 5) 写入或零 diff 门禁 --------------------------------------------
    if (-not $Check) {
        foreach ($name in $expectedFiles) {
            [IO.File]::Copy((Join-Path $tempDirectory $name), (Join-Path $targetDirectory $name), $true)
        }
    }

    $differences = @(Compare-GeneratedBindings -GeneratedDir $tempDirectory -TargetDir $targetDirectory)
    if ($differences.Count -gt 0) {
        throw ("uniffi-bindgen-cs 输出与 `"$targetDirectory`" 不一致：`n  - {0}" -f ($differences -join "`n  - "))
    }

    if ($Check) {
        Write-Host ("PASS: 绑定零 diff（{0} 个文件与 {1} 逐字节一致）" -f $expectedFiles.Count, $targetDirectory)
    } else {
        Write-Host ("PASS: 已生成绑定到 {0}（{1} 个文件，cb_core.cs + cb_log_store.cs）" -f $targetDirectory, $expectedFiles.Count)
    }
    $exitCode = 0
} catch {
    Write-Host "FAIL: $($_.Exception.Message)"
    $exitCode = 1
} finally {
    if (Test-Path -LiteralPath $tempDirectory) {
        Remove-Item -LiteralPath $tempDirectory -Recurse -Force -ErrorAction SilentlyContinue
    }
}

exit $exitCode
