#!/usr/bin/env pwsh
<#
.SYNOPSIS
    建 L0/目标目录骨架（t14）：util/ model/ runtime/ planes/ content/ session/transfer/ store/。

.DESCRIPTION
    纯结构性改动，0 行为变更：
      - util.rs   → util/mod.rs（内容原样搬入）+ util/{hash,path,time,id,size}.rs 空能力文件；
      - model.rs  → model/mod.rs（内容原样搬入）+ model/hash.rs；
      - runtime.rs（1 字节空文件）→ runtime/mod.rs；
      - 新建 planes/{net,store,event,log}/mod.rs、content/mod.rs、session/transfer/mod.rs；
      - 新建 store/ 目录（仅目录；store.rs 由 G? 任务再拆进来）。
    幂等：已存在且源文件已不存在时跳过。
#>
param(
	[switch]$WhatIfOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$srcDir = Join-Path $repoRoot 'cb_core/src'
$utf8 = [System.Text.UTF8Encoding]::new($false)

function Write-Text([string]$Path, [string]$Text) {
	if ($WhatIfOnly) { Write-Output "WOULD WRITE $Path ($($Text.Length) chars)"; return }
	$dir = Split-Path -Parent $Path
	if (-not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir | Out-Null }
	# 统一 LF（rustfmt.toml: newline_style = "Unix"）+ 保证文件以单个换行结尾
	# （PowerShell here-string 不包含收尾换行，rustfmt 会要求补上）。
	$Text = $Text -replace "`r`n", "`n"
	if (-not $Text.EndsWith("`n")) { $Text += "`n" }
	[System.IO.File]::WriteAllText($Path, $Text, $utf8)
	Write-Output "WROTE $Path"
}

function Move-ModuleFile([string]$Name, [string]$HeaderText, [string]$ExtraMods) {
	$old = Join-Path $srcDir "$Name.rs"
	$new = Join-Path $srcDir "$Name/mod.rs"
	if (-not (Test-Path -LiteralPath $old)) {
		Write-Output "SKIP $Name.rs（已拆分）"
		return
	}
	$body = [System.IO.File]::ReadAllText($old) -replace "`r`n", "`n"
	if ($body -notmatch "`n$") { $body += "`n" }
	$text = $HeaderText
	if ($ExtraMods -ne '') { $text += "`n" + $ExtraMods + "`n" }
	$text += "`n" + $body
	Write-Text $new $text
	if (-not $WhatIfOnly) { Remove-Item -LiteralPath $old; Write-Output "REMOVED $old" }
}

# ---------------------------------------------------------------------------
# util/：L0 叶子能力
# ---------------------------------------------------------------------------
Move-ModuleFile 'util' @'
// cb_core/src/util/mod.rs
//
// L0 叶子能力（§4.3.1 / §4.3.2）：**零内部依赖**，所有层无条件可用。
// 新增纯计算能力一律落在这里，不要在各层复制一份（§4.3.4 决策表、§4.11.1）。
// t14 只建骨架；t15 把 `now_ms` / `sha256_hex` 等迁入对应子模块。
'@ @'
pub mod hash;
pub mod id;
pub mod path;
pub mod size;
pub mod time;
'@

$utilMods = [ordered]@{
	'hash' = '//! 哈希能力（L0）：唯一实现入口，禁止在各层自建哈希逻辑。'
	'path' = '//! 路径/文件名能力（L0）：禁止下划线/斜杠混用等平台差异散落在业务层。'
	'time' = '//! 时间能力（L0）：墙上时钟 ms / 单调时钟，统一从本模块取。'
	'id'   = '//! 标识能力（L0）：item_id / transfer_id / uuid 的唯一生成入口。'
	'size' = '//! 尺寸能力（L0）：字节数、文本长度、人类可读格式的唯一实现。'
}
foreach ($kv in $utilMods.GetEnumerator()) {
	$p = Join-Path $srcDir "util/$($kv.Key).rs"
	if (Test-Path -LiteralPath $p) { Write-Output "SKIP $p（已存在）"; continue }
	Write-Text $p ("// cb_core/src/util/$($kv.Key).rs`n$($kv.Value)`n`n// t14 骨架占位：实现由 t15（L0 能力层）填入。`n")
}

# ---------------------------------------------------------------------------
# model/：L0 DTO + Sha256Hex newtype
# ---------------------------------------------------------------------------
Move-ModuleFile 'model' @'
// cb_core/src/model/mod.rs
//
// L0 数据模型（§4.6）：DTO 与领域类型的唯一定义处，不含 IO / 执行体。
// `hash.rs` 放 `Sha256Hex` newtype（§4.3.1），实现由 t15 填入。
'@ @'
pub mod hash;
'@

$p = Join-Path $srcDir 'model/hash.rs'
if (-not (Test-Path -LiteralPath $p)) {
	Write-Text $p @'
// cb_core/src/model/hash.rs
//! 内容哈希的领域类型（`Sha256Hex` newtype）：让“已校验的 sha256 hex”与普通
//! `String` 在类型上不可互换（§4.3.1 / §4.11.2）。

// t14 骨架占位：实现由 t15（L0 能力层）填入。
'@
}

# ---------------------------------------------------------------------------
# runtime/：执行体所有权与生命周期（原来是 1 字节空文件）
# ---------------------------------------------------------------------------
$runtimeRs = Join-Path $srcDir 'runtime.rs'
$runtimeMod = Join-Path $srcDir 'runtime/mod.rs'
if ((Test-Path -LiteralPath $runtimeRs) -and -not (Test-Path -LiteralPath $runtimeMod)) {
	Write-Text $runtimeMod @'
// cb_core/src/runtime/mod.rs
//
// L3 执行体所有权与生命周期（§4.3.1 / §4.4）：CoreRuntime 的唯一住处。
// 目标结构：mod.rs(CoreRuntime) lifecycle.rs shutdown.rs budget.rs health.rs。
// t14 只把 1 字节的 `runtime.rs` 换成目录模块；执行体由 t23（生命周期与六阶段关闭）落地。
'@
	if (-not $WhatIfOnly) { Remove-Item -LiteralPath $runtimeRs; Write-Output "REMOVED $runtimeRs" }
}

# ---------------------------------------------------------------------------
# planes/：L2 四个执行体宿主（每个目录 = 一个执行体 = 唯一资源所有者）
# ---------------------------------------------------------------------------
$planes = [ordered]@{
	'net'   = '网络执行体宿主（§4.4.2）：唯一拥有 NetManager 线程/runtime 与 QUIC 端点；只认命令面。'
	'store' = '存储执行体宿主（§4.4.2 / §4.9.8）：唯一拥有 SQLite 写连接（单写者）；读走只读池。'
	'event' = '事件执行体宿主（§4.4.2 / §4.5.6）：唯一拥有 Core→壳 事件通道与背压策略。'
	'log'   = '日志执行体宿主（§4.4.2）：唯一拥有 logs.db 写者与日志队列。'
}
foreach ($kv in $planes.GetEnumerator()) {
	$p = Join-Path $srcDir "planes/$($kv.Key)/mod.rs"
	if (Test-Path -LiteralPath $p) { Write-Output "SKIP $p（已存在）"; continue }
	Write-Text $p "// cb_core/src/planes/$($kv.Key)/mod.rs`n//`n// $($kv.Value)`n// 目标结构：mod.rs cmd.rs host.rs（§4.3.1）。`n`n// t14 只建骨架；宿主由对应里程碑任务落地。`n"
}
$p = Join-Path $srcDir 'planes/mod.rs'
if (-not (Test-Path -LiteralPath $p)) {
	Write-Text $p @'
// cb_core/src/planes/mod.rs
//
// L2 执行体宿主（§4.3.1 / §4.4.2）：一个目录 = 一个执行体 = 独占一种资源。
// 执行体之间只通过 `Cmd` + 结果通道通信，禁止横向 `use` 对方实现（§4.3.2 禁止项 1）。
// t14 只建骨架，宿主化由各里程碑任务落地。

pub mod event;
pub mod log;
pub mod net;
pub mod store;
'@
}

# ---------------------------------------------------------------------------
# content/：L1 CAS 能力（被调用，不是执行体）
# ---------------------------------------------------------------------------
$p = Join-Path $srcDir 'content/mod.rs'
if (-not (Test-Path -LiteralPath $p)) {
	Write-Text $p @'
// cb_core/src/content/mod.rs
//
// L1 CAS 能力（§4.3.1 / §4.3.2）：被调用，不是执行体；并发由信号量 + 键序列化控制。
// 目标结构：mod.rs blob.rs fsync.rs sweep.rs safety.rs（由 G2 从 `cas.rs` 拆入）。
// t14 只建骨架；`cas` 在迁移期继续可用（见 `lib.rs` 的过渡说明）。

// t14 骨架占位：G2（content 拆分）把 `cas.rs` 搬进本目录后在此声明子模块。
'@
}

# ---------------------------------------------------------------------------
# session/transfer/：L2 传输收口（session.rs 暂时不声明它，等 G? 任务接管）
# ---------------------------------------------------------------------------
$p = Join-Path $srcDir 'session/transfer/mod.rs'
if (-not (Test-Path -LiteralPath $p)) {
	Write-Text $p @'
// cb_core/src/session/transfer/mod.rs
//
// L2 传输收口（§4.3.1 / §4.4.10）：目标结构 mod.rs state.rs plan.rs recv.rs send.rs registry.rs，
// 且 `finish_transfer` 为唯一出口（§4.4.10）。
// t14 只建骨架：`session.rs` 暂未声明 `mod transfer;`（t20 接管时加一行），
// 因此本文件当前不参与编译，不影响任何行为。
'@
}

# ---------------------------------------------------------------------------
# store/：仅目录（store.rs 由 store-owner 的物理拆分任务搬进来）
# ---------------------------------------------------------------------------
$storeDir = Join-Path $srcDir 'store'
if (-not (Test-Path -LiteralPath $storeDir)) {
	if ($WhatIfOnly) { Write-Output "WOULD CREATE $storeDir" }
	else { New-Item -ItemType Directory -Path $storeDir | Out-Null; Write-Output "CREATED $storeDir" }
}

# ---------------------------------------------------------------------------
# 收尾：把所有本脚本产出的文件统一成 LF + 单个收尾换行（幂等，便于重复执行）。
# ---------------------------------------------------------------------------
$produced = @(
	'util/mod.rs', 'util/hash.rs', 'util/path.rs', 'util/time.rs', 'util/id.rs', 'util/size.rs',
	'model/mod.rs', 'model/hash.rs',
	'runtime/mod.rs',
	'planes/mod.rs', 'planes/net/mod.rs', 'planes/store/mod.rs', 'planes/event/mod.rs', 'planes/log/mod.rs',
	'content/mod.rs',
	'session/transfer/mod.rs'
)
foreach ($rel in $produced) {
	$p = Join-Path $srcDir $rel
	if (-not (Test-Path -LiteralPath $p)) { continue }
	if ($WhatIfOnly) { Write-Output "WOULD NORMALIZE $p"; continue }
	$t = [System.IO.File]::ReadAllText($p) -replace "`r`n", "`n"
	$t = $t.TrimEnd("`n") + "`n"
	[System.IO.File]::WriteAllText($p, $t, $utf8)
}

Write-Output 'make_skeleton.ps1 完成。'
