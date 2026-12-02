#requires -version 7.0
<#
.SYNOPSIS
    架构门禁（§4.11.4 G1–G10）的一体化入口，由 CI 的 ci-config 作业内联调用。

.DESCRIPTION
    一次变更内把三类门禁全部跑掉（§4.11.4 的落地顺序要求：不许拆成多轮，
    否则中间状态会长期红）：

    G1–G7 / G10  clippy.toml 的能力唯一性
                 `cargo clippy -p cb_core --all-targets -- -D warnings
                  -D clippy::disallowed_methods -D clippy::disallowed_types`
                 白名单模块用 `#![allow(..., reason = "...")]` 精确豁免，
                 命令行的 `-D` 管不到它们（属性优先于命令行级别）。

    G8 / G9 / G10 / G6  `cargo test -p cb_core --test arch`
                 分层方向、crate 依赖方向、rusqlite 归属、api 不阻塞、
                 无 Mutex<Store>、文件/目录预算、事件类型字面量、三平台头文件一致。

    G6（独立脚本）`scripts/verify-headers.ps1`
                 三份头文件逐字一致 + 声明集 == 导出集 + 34 符号。

    只跑检查，不改代码。发现业务代码违规时**不要在这里修**：把 文件:行 清单
    报给对应 owner（§4.11.4 的“存量违规用豁免清单 + 到期日，不放宽规则”）。

.PARAMETER RepoRoot
    仓库根目录。默认由脚本位置推导。

.PARAMETER OutDir
    日志目录。空则不落盘（CI 传 $RUNNER_TEMP 下的目录）。

.PARAMETER SkipRust
    只跑不依赖 Rust 工具链的检查（头文件一致性）。供本地快速自查使用。

.EXAMPLE
    pwsh -NoProfile -File scripts/ci/arch-gates.ps1 -OutDir "$env:RUNNER_TEMP/ci-logs/arch"
#>
[CmdletBinding()]
param(
    [string]$RepoRoot = (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)),
    [string]$OutDir = '',
    [switch]$SkipRust
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
# 原生命令（cargo/pwsh）的非零退出码由本脚本显式检查，不交给 $ErrorActionPreference。
$PSNativeCommandUseErrorActionPreference = $false

$root = [IO.Path]::GetFullPath($RepoRoot).TrimEnd('\', '/')
$env:CARGO_TERM_COLOR = 'never'
$results = [System.Collections.Generic.List[object]]::new()

if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $logDir = $null
} else {
    $logDir = [IO.Path]::GetFullPath($(if ([IO.Path]::IsPathRooted($OutDir)) { $OutDir } else { Join-Path $root $OutDir }))
    $null = New-Item -ItemType Directory -Force -Path $logDir
}

function Invoke-Gate {
    param([string]$Name, [string]$Executable, [string[]]$Arguments)

    Write-Host "==> [$Name] $Executable $($Arguments -join ' ')"
    if ($null -eq $logDir) {
        & $Executable @Arguments
    } else {
        $log = Join-Path $logDir "$Name.log"
        & $Executable @Arguments 2>&1 | Tee-Object -FilePath $log | Out-Host
    }
    $code = $LASTEXITCODE
    $results.Add([pscustomobject]@{ name = $Name; exitCode = $code })
    if ($code -ne 0) { throw "[$Name] 门禁失败（exit $code）" }
}

Push-Location $root
try {
    # G6：三份头文件逐字一致 + 声明集 == 导出集 + 34 符号（不依赖 Rust 工具链）。
    Invoke-Gate 'headers' 'pwsh' @('-NoProfile', '-File', (Join-Path $root 'scripts/verify-headers.ps1'))

    if (-not $SkipRust) {
        # G8/G9/G10/G6：分层、预算、字面量、平台导出面。
        Invoke-Gate 'arch-test' 'cargo' @('test', '-p', 'cb_core', '--test', 'arch', '--locked', '--', '--nocapture')

        # G1–G7/G10：能力唯一性（clippy.toml 的 disallowed-*，restriction 组默认 allow，
        # 必须显式 -D 才生效）。
        Invoke-Gate 'capability-lints' 'cargo' @(
            'clippy', '-p', 'cb_core', '--all-targets', '--locked', '--',
            '-D', 'warnings',
            '-D', 'clippy::disallowed_methods',
            '-D', 'clippy::disallowed_types'
        )
    } else {
        Write-Host 'SkipRust: 跳过 cargo 门禁（仅本机快速自查时使用）'
    }

    Write-Host ''
    Write-Host 'OK: 架构门禁通过（§4.11.4 G1–G10）'
    exit 0
} catch {
    Write-Host ''
    Write-Host "FAIL: $($_.Exception.Message)" -ForegroundColor Red
    Write-Host '存量违规处理方式：在 cb_core/tests/arch.rs 的豁免清单登记（实测值 + 到期日 + owner），不要放宽规则。'
    exit 1
} finally {
    if ($results.Count -gt 0) {
        $summary = $results | ForEach-Object { "{0}={1}" -f $_.name, $_.exitCode }
        Write-Host ("gates: " + ($summary -join ' '))
    }
    Pop-Location
}
